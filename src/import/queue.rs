//! A manifest never contains conversation text, paths or provider credentials.
//! Bind each job to the current vault, permission generation and exact input revision.
use super::*;
use crate::config::{sha256_hex, try_acquire_named_lock, vault_state_dir};
use serde_json::json;

#[derive(Serialize, Deserialize)]
pub(super) struct Job {
    id: String,
    agent: String,
    day: String,
    database_session: Option<String>,
    sources: Vec<String>,
    turns: Vec<String>,
    revision: String,
    priority: bool,
    #[serde(default)]
    reprocess: bool,
}

#[derive(Serialize, Deserialize)]
struct Plan {
    #[serde(default)]
    revision_version: u8,
    generation: String,
    batch: usize,
    jobs: Vec<Job>,
}

pub(super) fn key(sess: &RawSession, day: NaiveDate) -> String {
    session_key(&sess.agent,&sess.session_id,day)
}
pub(super) fn session_key(agent:&str,sid:&str,day:NaiveDate)->String {
    sha256_hex(format!("{agent}\0{sid}\0{day}").as_bytes())
}

pub(super) fn source_id(path: &Path) -> String {
    sha256_hex(path.as_os_str().as_encoded_bytes())
}

fn queue_sources(st: &ImportState) -> HashMap<String, PathBuf> {
    let mut paths = HashMap::new();
    for (agent, path) in discover_all_transcript_files() {
        if !st.includes(agent) { continue; }
        // Codex may compress a session in place after enqueue. A path match
        // only locates the file. process() still verifies the full revision.
        if agent == "codex" && path.extension().is_some_and(|s| s == "zst") {
            let plain = path.with_extension("");
            if fs::symlink_metadata(&plain).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                paths.entry(source_id(&plain)).or_insert_with(|| path.clone());
            }
        }
        paths.insert(source_id(&path), path);
    }
    paths
}

pub(super) fn revision(sess: &RawSession, turns: &[RawTurn]) -> String {
    let mut hash = sha2::Sha256::new();
    hash.update(sess.cwd.as_bytes());
    for turn in turns {
        for s in [&turn.ts, &turn.ask, &turn.answer].into_iter().chain(turn.actions.iter()) {
            hash.update((s.len() as u64).to_le_bytes());
            hash.update(s.as_bytes());
        }
    }
    hex::encode(hash.finalize())
}

impl Job {
    pub(super) fn new(sess: &RawSession, day: NaiveDate, turns: &[RawTurn], sources: Vec<String>, reprocess: bool) -> Self {
        Self {
            id: key(sess, day),
            agent: sess.agent.clone(),
            day: day.to_string(),
            database_session: (sess.agent == "opencode").then(|| sess.session_id.clone()),
            sources,
            turns: turns.iter().map(turn_fingerprint).collect(),
            revision: revision(sess, turns),
            priority: turns.iter().any(|t| crate::extract::has_durable_evidence(&t.ask)),
            reprocess,
        }
    }
}

fn manifest(v: &Path, generation: &str) -> PathBuf {
    // A failed permission write leaves the last authorized manifest intact.
    vault_state_dir(v).join(format!("history-queue-{}.json", sha256_hex(generation.as_bytes())))
}
fn finished(v: &Path) -> PathBuf {
    vault_state_dir(v).join("history-finished")
}
pub(super) fn needs_work(v: &Path, st: &ImportState) -> bool {
    fs::read_to_string(finished(v)).as_deref().ok() != Some(st.queue_id.as_str())
}
fn receipt(v: &Path, id: &str) -> PathBuf {
    vault_state_dir(v).join("history-receipts").join(format!("{id}.json"))
}

pub(super) fn publish(v: &Path, st: &ImportState, batch: usize, mut jobs: Vec<Job>) -> Result<(), String> {
    // Recent evidence first within each class. Give each channel a turn before its next item.
    let mut ranks = HashMap::new();
    jobs.sort_by_cached_key(|j| {
        let n = ranks.entry((j.priority, j.agent.clone())).or_insert(0usize);
        *n += 1;
        (!j.priority, *n)
    });
    let plan = Plan { revision_version: 2, generation: st.queue_id.clone(), batch, jobs };
    write_verified(&manifest(v, &st.queue_id), &serde_json::to_vec(&plan).map_err(|e| e.to_string())?)
}

pub(super) fn owns_request(v:&Path,id:&str,token:&str)->Result<bool,String>{
    Ok(sha256_hex(&fs::read(receipt(v,id)).map_err(|e|e.to_string())?)==token)
}

fn read_receipt(v: &Path, id: &str) -> Result<Value, String> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid job ID".into());
    }
    match fs::read(receipt(v, id)) {
        Ok(raw) => {
            let r: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            if !matches!(
                r["status"].as_str(),
                Some("running" | "received" | "unknown" | "complete" | "empty" | "covered" | "excluded" | "failed" | "deferred" | "changed" | "needs_review")
            ) || !r["generation"].is_string()
            {
                return Err("invalid history receipt".into());
            }
            if r["status"] == "running" {
                if let Some(ack) = pending_ack(v, id, &raw, &r)? {
                    return Ok(ack);
                }
            }
            Ok(r)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e.to_string()),
    }
}

// Only the exact pre-call receipt can be completed by a fallback acknowledgment.
// Keep no prompt, model output or authorization data in the live queue.
fn ack_path(v: &Path, id: &str) -> PathBuf {
    vault_state_dir(v).join("live").join(format!("{id}.ack"))
}

fn pending_ack(v: &Path, id: &str, raw: &[u8], running: &Value) -> Result<Option<Value>, String> {
    let bytes = match fs::read(ack_path(v, id)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let ack: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if running["status"] != "running" || ack["token"] != sha256_hex(raw) {
        return Ok(None);
    }
    if !ack["at"].is_string() || !ack["revision"].as_str().is_some_and(|r|
        r.len() == 64 && r.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err("invalid pending acknowledgement".into());
    }
    let mut row = running.clone();
    row["status"] = json!("received");
    row["model_received"] = json!(true);
    row["input_revision"] = ack["revision"].clone();
    row["at"] = ack["at"].clone();
    row["new_items"] = json!(0);
    if row["review_state"] == "running" { row["review_state"] = json!("received"); }
    Ok(Some(row))
}

pub(super) fn restore_ack(v: &Path, id: &str) -> Result<(), String> {
    let Some(_import) = try_acquire_named_lock("import").map_err(|e| e.to_string())? else { return Ok(()) };
    let Some(_job) = try_acquire_named_lock(&format!("history-{id}")).map_err(|e| e.to_string())? else { return Ok(()) };
    let path = receipt(v, id);
    let bytes = fs::read(&path).map_err(|e| e.to_string())?;
    let row = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(ack) = pending_ack(v, id, &bytes, &row)? {
        write_verified(&path, ack.to_string().as_bytes())?;
    }
    fs::remove_file(ack_path(v,id)).map_err(|e| e.to_string())
}

pub(super) fn acknowledge(v: &Path, id: &str, generation: &str, token: &str, stats: &ImportProgress) -> Result<(), String> {
    if let Err(error) = record(v, id, generation, "received", stats) {
        let ack = json!({"token":token,"revision":stats.received_revision,"at":Utc::now().to_rfc3339()});
        write_verified(&ack_path(v,id), ack.to_string().as_bytes())?;
        return Err(error);
    }
    Ok(())
}

fn unheld_unbilled_cli(row: &Value, id: &str, caller_owns_lock: bool) -> Result<bool, String> {
    let status = row["status"].as_str();
    if !matches!(status, Some("running" | "unknown" | "received")) {
        return Ok(false);
    }
    let req_opt = row["request_id"].as_str().filter(|s| !s.is_empty());
    let proven_cli = if matches!(status, Some("unknown" | "received")) {
        // Unknown or unpublished received receipts always require positive request-level CLI proof.
        match req_opt {
            Some(req) => admission::cli_only_request(req) == Ok(true),
            None => false,
        }
    } else if row["channel"] == "cli" {
        match req_opt {
            Some(req) => admission::paid_api_touched(req) == Ok(false),
            None => row["requests"].as_u64().unwrap_or(0) == 0,
        }
    } else if let Some(req) = req_opt {
        admission::cli_only_request(req) == Ok(true)
    } else {
        false
    };
    let held = if caller_owns_lock { false } else { active(id)? };
    Ok(proven_cli && !held)
}

#[cfg(test)]
pub(super) fn uncertain(v: &Path, id: &str) -> Result<bool, String> {
    uncertain_with_lock(v, id, false)
}

pub(super) fn uncertain_with_lock(v: &Path, id: &str, caller_owns_lock: bool) -> Result<bool, String> {
    let row = read_receipt(v, id)?;
    if unheld_unbilled_cli(&row, id, caller_owns_lock)? {
        return Ok(false);
    }
    Ok(matches!(row["status"].as_str(), Some("running" | "unknown")))
}

// Capture, nightly imports and history share a single receipt per session day.
// Only a newly authorized review may revisit a previously settled generation.
pub(super) fn blocks_submission(v: &Path, id: &str, revision: &str, start: usize, review: bool, generation: &str) -> Result<bool, String> {
    blocks_submission_with_lock(v, id, revision, start, review, generation, false)
}

pub(super) fn blocks_submission_with_lock(
    v: &Path,
    id: &str,
    revision: &str,
    start: usize,
    review: bool,
    generation: &str,
    caller_owns_lock: bool,
) -> Result<bool, String> {
    let row = read_receipt(v, id)?;
    if unheld_unbilled_cli(&row, id, caller_owns_lock)? {
        return Ok(false);
    }
    Ok(match row["status"].as_str() {
        Some("running" | "unknown" | "needs_review" | "changed") => true,
        Some("failed") => row["not_submitted"] != true && row["not_submitted_to_paid_api"] != true,
        Some("complete" | "empty" | "covered") if !review || row["generation"] == generation => {
            start == 0 || row["input_revision"] == revision
                || row["review_offset"].as_u64().is_some_and(|offset| offset > start as u64)
        }
        _ => false,
    })
}

pub(super) fn received(v: &Path, id: &str) -> Result<Option<String>, String> {
    received_with_lock(v, id, false)
}

pub(super) fn received_with_lock(v: &Path, id: &str, caller_owns_lock: bool) -> Result<Option<String>, String> {
    let row = read_receipt(v, id)?;
    if row["status"] != "received" { return Ok(None); }
    if unheld_unbilled_cli(&row, id, caller_owns_lock)? { return Ok(None); }
    row["input_revision"].as_str().map(|r| Some(r.to_owned()))
        .ok_or_else(|| "unpublished model response without an input revision".into())
}

// A process killed during a model call leaves a running receipt. Only a live
// request holds its OS lock. An abandoned request must never be sent again.
fn active(id: &str) -> Result<bool, String> {
    let path = state_dir().join("locks").join(format!("history-{id}.lock"));
    let f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    match fs2::FileExt::try_lock_shared(&f) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == fs2::lock_contended_error().kind() => Ok(true),
        Err(e) => Err(e.to_string()),
    }
}

fn status(v: &Path, job: &Job, plan: &Plan) -> Result<String, String> {
    status_with_lock(v, job, plan, false)
}

fn status_with_lock(v: &Path, job: &Job, plan: &Plan, caller_owns_lock: bool) -> Result<String, String> {
    let row = read_receipt(v, &job.id)?;
    if matches!(row["status"].as_str(), Some("running" | "received")) && !caller_owns_lock && active(&job.id)? {
        return Ok("running".into());
    }
    if unheld_unbilled_cli(&row, &job.id, caller_owns_lock)? {
        return Ok("pending".into());
    }
    if matches!(row["status"].as_str(), Some("running" | "unknown")) {
        return Ok("unknown".into());
    }
    if row["status"] == "received" {
        return Ok("received".into());
    }
    // A legacy failure may have been a paid but unparsable reply.
    if (plan.revision_version == 0 && !row.is_null() && row["generation"] != plan.generation)
        || (row["status"] == "failed" && row["not_submitted"] != true && row["not_submitted_to_paid_api"] != true)
        || row["needs_review"] == true {
        return Ok("needs_review".into());
    }
    if row["generation"] != plan.generation {
        return Ok("pending".into());
    }
    if job.reprocess && matches!(row["status"].as_str(), Some("complete" | "empty"))
        && !matches!(row["review_state"].as_str(), Some("complete" | "empty" | "covered")) {
        return Ok(if row["model_received"] == true && row["input_revision"] == job.revision {
            "covered"
        } else { "needs_review" }.into());
    }
    if job.reprocess {
        return Ok(row["review_state"].as_str().unwrap_or("pending").into());
    }
    Ok(row["status"].as_str().unwrap_or("pending").into())
}

pub(super) fn record(v: &Path, id: &str, generation: &str, state: &str, stats: &ImportProgress) -> Result<String, String> {
    let mut row = json!({"generation":generation,"status":state,"at":Utc::now().to_rfc3339(),
        "review_offset":stats.review_offset,"new_items":stats.new_items,"review_candidates":stats.candidates,
        "conflicts":stats.conflicts,"rejected_items":stats.rejected_items,"rejected_actions":stats.rejected_actions});
    if let Some(request)=&stats.request_id {
        row["request_id"]=json!(request);
        row["requests"]=json!(stats.requests);
        row["request_ms"]=json!(stats.request_ms);
    }
    if let Some(revision) = &stats.received_revision {
        row["model_received"] = json!(true);
        row["input_revision"] = json!(revision);
    }
    if stats.cli_only {
        row["channel"] = json!("cli");
    }
    if state == "received" {
        // Candidates are not committed items.
        row["new_items"] = json!(0);
    }
    if state == "failed" && ((stats.sessions == 0 && stats.received_revision.is_none()) || stats.cli_only) {
        row["not_submitted"] = json!(true);
        if stats.cli_only {
            row["not_submitted_to_paid_api"] = json!(true);
        }
    }
    if stats.review_offset.is_some() {
        row["review_state"] = json!(state);
    } else {
        // A live capture may advance the ordinary cursor during a historical review.
        let prev = read_receipt(v, id)?;
        if prev["generation"] == generation && prev["review_state"].is_string() {
            row["review_state"] = prev["review_state"].clone();
            row["review_offset"] = prev["review_offset"].clone();
        }
    }
    if state == "needs_review" {
        // Older readers already treat changed inputs as non-retryable.
        row["status"] = json!("changed");
        row["review_state"] = json!("changed");
        row["needs_review"] = json!(true);
    }
    let bytes = row.to_string();
    write_verified(&receipt(v, id), bytes.as_bytes())?;
    Ok(sha256_hex(bytes.as_bytes()))
}

fn load_day(
    v:&Path, job: &Job, day: NaiveDate, paths: &HashMap<String, PathBuf>, _existing: &ExistingPages,
    progress: &mut ImportProgress, format: ActionFormat, offline: bool,
) -> Result<Option<(RawSession, Vec<RawTurn>)>, String> {
    let format=if offline && progress.legacy_queue && job.agent=="codex"{
        if format.legacy(){ActionFormat::ReceiptLegacy}else{ActionFormat::ReceiptV1}
    }else{format};
    let mut origin: Option<RawSession> = None;
    let mut turns = Vec::new();
    for source in &job.sources {
        let path = paths.get(source).ok_or("source missing")?;
        if job.agent == "codex" && path.extension().is_some_and(|s| s == "zst") {
            let actual = source_id(path);
            if actual != *source && (job.sources.contains(&actual)
                || !fs::symlink_metadata(path.with_extension("")).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)) {
                return Err("ambiguous Codex archive source".into());
            }
        }
        if privacy::blocked_source(&job.agent,path)? {return Ok(None);}
        if !offline {progress.sources.push(admission::Source::capture(path)?);}
        let sessions = if job.agent == "opencode" {
            sources::read_opencode(path, Some(job.database_session.as_deref().ok_or("missing database session")?))?
        } else {
            read_source(&job.agent, path, format)?
        };
        for mut s in sessions {
            if key(&s, day) != job.id {
                continue;
            }
            if s.marker==CaptureMark::Skip{return Ok(None);}
            if s.marker==CaptureMark::User {
                if offline { return Ok(None); }
                let marker=privacy::request(v,&s.agent,&s.session_id,&s.cwd,"user_marker")?;
                privacy::resume(v,&marker)?;
                return Ok(None);
            }
            if is_excluded_eval_session(&s) || skip_session(v, &s, s.marker, progress, true)? {
                return Ok(None);
            }
            turns.extend(std::mem::take(&mut s.turns).into_iter().filter(|t| t.day == day));
            if origin.as_ref().is_none_or(|o| o.cwd.is_empty()) {
                origin = Some(s);
            }
        }
    }
    let s = origin.ok_or("source session unavailable")?;
    let mut turns = normalize_turns(&s.agent, turns);
    let expected: HashSet<_> = job.turns.iter().collect();
    turns.retain(|t| expected.contains(&turn_fingerprint(t)));
    Ok(Some((s, turns)))
}

// A count alone cannot establish which answers were reviewed. Legacy jobs
// only resume over an intact, single-page excerpt with the same Q/A sequence.
fn verified_excerpt(v: &Path, existing: &ExistingPages, s: &RawSession, day: NaiveDate, turns: &[RawTurn], progress: &mut ImportProgress) -> Result<Option<usize>, String> {
    let id = (s.agent.clone(), s.session_id.clone(), day.to_string());
    let Some([path]) = existing.get(&id).map(Vec::as_slice) else { return Ok(None) };
    if path.is_symlink() { return Ok(None); }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    progress.checked_excerpt = Some((path.clone(), sha256_hex(raw.as_bytes())));
    let (meta, _) = split_frontmatter(&raw);
    let field = |key: &str| meta.get(key).map_or("", String::as_str);
    let (digest, covered, _, superseded, secret) = extract_existing_digest_and_supplements(&raw);
    if !matches!(field("source"), MARK_SOURCE | "krouter-import") || field("type") != "session-excerpt"
        || field("agent") != s.agent || field("session") != s.session_id || field("date") != id.2
        || field("status") != "imported" || !superseded.is_empty() || secret
        || !crate::markdown::in_force(&meta, &crate::ops::effective_today().to_string())
        || field("first_turn") != turn_fingerprint(&turns[0])
        || field("turns").parse().ok() != Some(turns.len()) || covered > turns.len()
        || meta.contains_key("digest_turns") && field("digest_turns").parse().ok() != Some(covered)
        || !digest.is_empty() && (covered == 0 || digest.lines().any(review::unverified)) {
        return Ok(None);
    }
    let en = zones::lang(v) == "en";
    let heading = if en { "\n## Excerpt (" } else { "\n## 摘录（" };
    let Some((prefix, _)) = raw.split_once(heading) else { return Ok(None) };
    if prefix.lines().filter(|line| line.starts_with("# ")).count() != 1
        || !extract_existing_digest_and_supplements(prefix).2.is_empty()
        || turns.len() > 1 && turns.iter().map(excerpt_chars).sum::<usize>() > PAGE_MAX_CHARS {
        return Ok(None);
    }
    let evidence = |text: &str| {
        let (_, block) = text.split_once(heading)?.1.split_once('\n')?;
        let body = block.split_once("\n## ").map_or(block, |(body, _)| body);
        Some(body.lines().filter(|line| !line.starts_with("- **Tool**: ")).collect::<Vec<_>>().join("\n"))
    };
    if !evidence_intact(&raw, Some(turns), false) { return Ok(None); }
    let first = meta.contains_key("turn_evidence").then_some(1);
    let rendered = render_excerpt_page(en, Some(turns.len()), &s.agent, &s.session_id, day, "", "", "", turns, "", "", 0, "", 1, 1, first);
    Ok(match (evidence(&raw), evidence(&rendered)) {
        (Some(actual), Some(expected)) if actual.trim_end() == expected.trim_end() => Some(covered),
        _ => None,
    })
}

fn effective_cli<'a>(st: &'a ImportState, cli_ov: Option<&'a str>) -> Option<&'a str> {
    let saved = st.cli.trim();
    if !saved.is_empty() && saved != "auto" {
        Some(saved)
    } else {
        cli_ov.map(str::trim).filter(|s| !s.is_empty()).or((!saved.is_empty()).then_some(saved))
    }
}

fn process(
    v: &Path, st: &ImportState, job: &Job, paths: &HashMap<String, PathBuf>,
    existing: &ExistingPages, progress: &mut ImportProgress, cli_ov: Option<&str>, offline: bool,
) -> Result<&'static str, String> {
    if st.local_only(&job.agent) {return Ok("excluded");}
    let day = NaiveDate::parse_from_str(&job.day, "%Y-%m-%d").map_err(|e| e.to_string())?;
    let Some((s, turns)) = load_day(v,job, day, paths, existing, progress, ActionFormat::Current, offline)?
        else { return Ok("excluded") };
    if turns.is_empty() || !turns.iter().map(turn_fingerprint).eq(job.turns.iter().cloned()) {
        return Ok("changed");
    }
    if revision(&s, &turns) != job.revision {
        if !progress.legacy_queue || !matches!(job.agent.as_str(), "codex" | "pi" | "antigravity" | "claude-code") {
            return Ok("changed");
        }
        let Some((original, old)) = load_day(v,job, day, paths, existing, progress, ActionFormat::Legacy, offline)?
            else { return Ok("excluded") };
        if revision(&original, &old) != job.revision || original.cwd != s.cwd || old.len() != turns.len()
            || old.iter().zip(&turns).any(|(a,b)| a.ts != b.ts || a.hm != b.hm || a.ask != b.ask || a.answer != b.answer) {
            return Ok("changed");
        }
        progress.authorized_turns = Some(old);
    }
    if progress.legacy_queue {
        if live::restricted(v, &s) {return Ok("excluded");}
        let _publish = if offline { None } else { Some(acquire_named_lock(&format!("publish-{}",job.id)).map_err(|e|e.to_string())?) };
        let Some(covered) = verified_excerpt(v, existing, &s, day, &turns, progress)? else { return Ok("needs_review") };
        if covered == turns.len() {return Ok("covered");}
        if progress.review_offset.is_some_and(|off| off > covered) {return Ok("needs_review");}
        progress.review_offset = Some(progress.review_offset.unwrap_or_default().max(covered));
    }
    if offline {return Ok("deferred");}
    if turns.iter().any(|t| !t.eligible()) {return Ok("needs_review");}
    let folder = zones::path(v, FOLDER_DEFAULT);
    if !slice_needs_distill(&s, day, &turns, existing, job.reprocess) {
        return Ok("covered");
    }
    let cli = effective_cli(st, cli_ov);
    let (_, produced, failed, _, _) = write_session_day_pages(
        v,
        &folder,
        zones::lang(v) == "en",
        &s,
        day,
        &turns,
        existing,
        DistillMode::LlmOnly,
        cli,
        None,
        false,
        progress,
    )?;
    Ok(if progress.unknown {
        "unknown"
    } else if progress.received_revision.is_some() && failed {
        "received"
    } else if progress.deferred {
        "deferred"
    } else if failed || progress.preserved > 0 {
        "failed"
    } else if progress.completed == 0 {
        "excluded"
    } else if produced {
        "complete"
    } else {
        "empty"
    })
}

fn unresolved(v: &Path, id: &str) -> Result<Value, String> {
    let row = read_receipt(v, id)?;
    Ok(json!({"job":id,"at":row["at"],"revision":sha256_hex(row.to_string().as_bytes())}))
}

// Only pre-send mismatches and legacy excerpt checkpoints need reconciliation.
// This path never invokes the model or publishes an excerpt.
fn reconcile(v: &Path, st: &ImportState, plan: &Plan, paths: &HashMap<String, PathBuf>, dry: bool) -> Result<Value, String> {
    let _worker = if dry { None } else {
        Some(try_acquire_named_lock("history-worker").map_err(|e|e.to_string())?.ok_or("history worker busy")?)
    };
    let mut counts = BTreeMap::<&str, usize>::new();
    if plan.revision_version != 0 {
        return Ok(json!({"import":"current_format","reconciled":counts}));
    }
    let existing = index_existing_imported_pages(&zones::path(v, FOLDER_DEFAULT));
    let mut checkpoints = HashMap::new();
    for ((agent,sid,day), files) in &existing {
        for p in files {
            if p.is_symlink() { continue; }
            let text = fs::read_to_string(p).map_err(|e|e.to_string())?;
            if split_frontmatter(&text).0.contains_key("digest_turns") {
                checkpoints.insert(sha256_hex(format!("{agent}\0{sid}\0{day}").as_bytes()), p);
                break;
            }
        }
    }
    for j in &plan.jobs {
        let row = read_receipt(v, &j.id)?;
        let changed = row["generation"] == plan.generation && row["status"] == "changed" && row["needs_review"] != true
            && row["model_received"].is_null() && row["review_offset"] == 0 && row["review_state"] == "changed";
        if !changed && !(row.is_null() && checkpoints.contains_key(&j.id)) { continue; }
        if !st.includes(&j.agent) || j.sources.iter().any(|p| !paths.contains_key(p)) { continue; }
        let mut progress = ImportProgress {
            legacy_queue:true, queued_run:true, review_offset:Some(0),
            exclusions:st.exclude_roots.clone(), ..Default::default()
        };
        // An already flagged summary cannot authorize another charge. Avoid
        // reading the entire transcript just to leave the same review on hold.
        if let Some(path) = checkpoints.get(&j.id) {
            let raw = fs::read_to_string(path).map_err(|e|e.to_string())?;
            if extract_existing_digest_and_supplements(&raw).0.lines().any(review::unverified) {
                progress.checked_excerpt = Some((path.to_path_buf(), sha256_hex(raw.as_bytes())));
            }
        }
        let state = if progress.checked_excerpt.is_some() { "needs_review" }
            else { process(v, st, j, paths, &existing, &mut progress, None, true)? };
        if state == "needs_review" && progress.checked_excerpt.is_none() {
            *counts.entry("unverified").or_default() += 1;
            continue;
        }
        *counts.entry(state).or_default() += 1;
        if dry || !matches!(state, "covered" | "deferred" | "needs_review") { continue; }
        let _lock = acquire_named_lock("import").map_err(|e|e.to_string())?;
        let current = read_import_state()?;
        if !current.allows_model() || !current.applies_to(v) || current.queue_id != plan.generation
            || !current.includes(&j.agent) || current.exclude_roots != st.exclude_roots {
            return Err("history authorization changed".into());
        }
        let _owner=try_acquire_named_lock(&format!("history-{}",j.id)).map_err(|e|e.to_string())?.ok_or("session day busy")?;
        let _publish = acquire_named_lock(&format!("publish-{}",j.id)).map_err(|e|e.to_string())?;
        let Some((path, digest)) = &progress.checked_excerpt else { continue; };
        if path.is_symlink() || sha256_hex(&fs::read(path).map_err(|e|e.to_string())?) != *digest {
            return Err("history excerpt changed".into());
        }
        if read_receipt(v, &j.id)? != row { return Err("history receipt changed".into()); }
        record(v, &j.id, &plan.generation, state, &progress)?;
    }
    Ok(json!({"import":if dry {"dry-run"} else {"reconciled"}, "reconciled":counts}))
}

// This operation only records a human-confirmed non-execution. It cannot call a provider,
// act on a stale receipt, or race an in-flight import.
pub(super) fn confirm_unexecuted(v: &Path, id: &str, revision: &str, dry: bool) -> Result<(), String> {
    let _lock = if dry { None } else { Some(acquire_named_lock("import").map_err(|e| e.to_string())?) };
    let _owner=if dry{None}else{
        if id.len()!=64 || !id.bytes().all(|b|b.is_ascii_hexdigit()){return Err("invalid request id".into());}
        Some(try_acquire_named_lock(&format!("history-{id}")).map_err(|e|e.to_string())?.ok_or("session day busy")?)
    };
    if !uncertain_with_lock(v, id, !dry)? || unresolved(v, id)?["revision"] != revision {
        return Err("no matching unresolved request".into());
    }
    if !dry {
        let mut r = read_receipt(v, id)?;
        r["status"] = json!("deferred");
        if matches!(r["review_state"].as_str(),Some("running"|"unknown")) {
            r["review_state"] = json!("deferred");
        }
        if let Some(request)=r["request_id"].as_str(){admission::release_unexecuted(request)?;}
        r["verified_unexecuted_at"] = json!(Utc::now().to_rfc3339());
        write_verified(&receipt(v, id), r.to_string().as_bytes())?;
    }
    Ok(())
}

fn run(v: &Path, op: &str, dry: bool, cli_ov: Option<&str>) -> Result<Value, String> {
    let st = read_import_state()?;
    let mut unresolved_rows = Vec::new();
    let mut unpublished = Vec::new();
    if op == "--queue-status" {
        // Live captures and prior queue generations share the same uncertainty barrier.
        let folder = vault_state_dir(v).join("history-receipts");
        if folder.try_exists().map_err(|e| e.to_string())? {
            for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if let Some(id) = path.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_suffix(".json")) {
                    let row = read_receipt(v, id)?;
                    if row["status"] == "received" && !active(id)? && !unheld_unbilled_cli(&row, id, false)? {
                        unpublished.push(json!({"job":id,"at":row["at"]}));
                    } else if matches!(row["status"].as_str(), Some("running" | "unknown")) && !active(id)? && !unheld_unbilled_cli(&row, id, false)? {
                        unresolved_rows.push(unresolved(v, id)?);
                    }
                }
            }
        }
    }
    if !st.allows_model() || !st.applies_to(v) || st.queue_id.is_empty() {
        return Ok(json!({"import":"off","pending":0,"unknown":unresolved_rows.len(),"unresolved":unresolved_rows,"unpublished":unpublished}));
    }
    let plan: Plan = serde_json::from_slice(&fs::read(manifest(v, &st.queue_id)).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    if !matches!(plan.revision_version, 0 | 2) {
        return Err("unsupported history revision version".into());
    }
    if plan.batch == 0 || plan.generation != st.queue_id {
        return Err("history authorization changed".into());
    }
    let paths = queue_sources(&st);
    if op == "--reconcile-queue" {
        return reconcile(v, &st, &plan, &paths, dry);
    }
    // Recheck on every pass. A missing source is neither a model attempt nor a completed job.
    let missing = |job: &Job| job.sources.iter().any(|id| !paths.contains_key(id));
    let mut processed = 0usize;
    if !dry && op != "--queue-status" && !plan.jobs.is_empty() {
        let Some(_worker) = try_acquire_named_lock("history-worker").map_err(|e| e.to_string())? else {
            return Ok(json!({"import":"busy"}));
        };
        let mut attempted = 0;
        // Don't monopolize the import lock. Recheck revocation before every session day.
        let mut due = Vec::new();
        for j in &plan.jobs {
            let state = status(v, j, &plan)?;
            if matches!(state.as_str(), "pending" | "failed" | "deferred") && !missing(j) {
                due.push((state != "pending", j));
            }
        }
        due.sort_by_key(|(retry, _)| *retry);
        let mut existing = ExistingPages::new();
        for (_, j) in due {
            if attempted >= plan.batch {
                if op == "--resume" {
                    break;
                }
                // Yield between batches, allowing foreground imports and revocation to run.
                std::thread::sleep(std::time::Duration::from_secs(1));
                attempted = 0;
            }
            let current = read_import_state()?;
            if !current.allows_model()
                || !current.applies_to(v)
                || current.queue_id != plan.generation
                || !current.includes(&j.agent)
            {
                return Ok(json!({"import":"off","reason":"authorization_changed"}));
            }
            if !matches!(status(v, j, &plan)?.as_str(), "pending" | "failed" | "deferred") {
                continue;
            }
            if attempted == 0 {
                existing = index_existing_imported_pages(&zones::path(v, FOLDER_DEFAULT));
            }
            let mut stats = ImportProgress {
                limit: 1,
                exclusions: current.exclude_roots.clone(),
                queued_run: true,
                grant:Some(current.clone()),
                legacy_queue: plan.revision_version == 0,
                ..Default::default()
            };
            if j.reprocess {
                let row = read_receipt(v, &j.id)?;
                let offset = if row["generation"] == current.queue_id && row["review_state"].is_string() {
                    row["review_offset"].as_u64().ok_or("missing review checkpoint")?
                } else { 0 };
                if offset >= j.turns.len() as u64 { return Err("invalid review checkpoint".into()); }
                stats.review_offset = Some(offset as usize);
            }
            let result = match process(v, &current, j, &paths, &existing, &mut stats, cli_ov, false) {
                Ok(s) => s,
                Err(e) if e.starts_with("deferred:") => {break;}
                Err(e) => {
                    eprintln!("history {} {}: {}", j.agent, &j.id[..12], redact_secrets_always(&e));
                    if stats.received_revision.is_some() {
                        "received"
                    } else if stats.request_id.is_some() {
                        "unknown"
                    } else {
                        "failed"
                    }
                }
            };
            if stats.prior_unknown > 0 || stats.prior_received > 0 {
                continue;
            }
            let _unclaimed=if stats.model_lease.is_none(){
                let Some(guard)=try_acquire_named_lock(&format!("history-{}",j.id)).map_err(|e|e.to_string())? else{continue};
                if !matches!(status_with_lock(v,j,&plan,true)?.as_str(),"pending"|"deferred"|"failed"){continue;}
                Some(guard)
            }else{None};
            record(v, &j.id, &plan.generation, result, &stats)?;
            attempted += 1;
            processed += 1;
            if matches!(result, "deferred" | "unknown") {
                break;
            }
        }
    }
    let mut counts = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let (mut pending, mut failed, mut running) = (0, 0, 0);
    let (mut waiting_source, mut queue_unknown) = (0, 0);
    for j in &plan.jobs {
        let state = status(v, j, &plan)?;
        if state == "running" { running += 1; }
        if matches!(state.as_str(), "pending" | "deferred" | "failed") {
            pending += 1;
            waiting_source += usize::from(missing(j));
        }
        queue_unknown += usize::from(state == "unknown");
        if state == "unknown" && !unresolved_rows.iter().any(|r| r["job"] == j.id) {
            unresolved_rows.push(unresolved(v, &j.id)?);
        }
        if matches!(state.as_str(), "failed" | "changed" | "received" | "needs_review") {
            failed += 1;
        }
        *counts.entry(j.agent.clone()).or_default().entry(state).or_default() += 1;
    }
    let unknown = unresolved_rows.len();
    if !dry && op != "--queue-status" && pending + failed + unknown + running == 0 && needs_work(v, &st) {
        write_verified(&finished(v), st.queue_id.as_bytes())?;
    }
    Ok(
        json!({"import":if dry {"dry-run"} else if unknown+failed+waiting_source>0 || !unpublished.is_empty() {"partial"} else if running>0 {"running"} else if pending>0 {"queued"} else {"done"},
        "batch":plan.batch,"processed":processed,"through":plan.jobs.iter().map(|j| &j.day).max(),
        "waiting_source":waiting_source,"ready":pending-waiting_source,"queue_unknown":queue_unknown,
        "total":plan.jobs.len(),"pending":pending,"running":running,"unknown":unknown,"unresolved":unresolved_rows,"unpublished":unpublished,"failed":failed,"channels":counts}),
    )
}

pub(super) fn command(v: &Path, op: &str, dry: bool, cli_ov: Option<&str>, summary: &mut Value) -> i32 {
    match run(v, op, dry, cli_ov) {
        Ok(row) => {
            *summary = row;
            i32::from(summary["import"] == "partial" && op != "--queue-status")
        }
        Err(e) => {
            eprintln!("history queue: {e}");
            1
        }
    }
}

#[cfg(test)]
#[test]
fn acknowledged_input_is_not_an_ambiguous_send() {
    let _lock = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = crate::tests::TestEnvGuard::new();
    let root = std::env::temp_dir().join(format!("lmemory-receipt-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    env.set("LMEMORY_STATE_DIR", &root);
    let id = sha256_hex(root.as_os_str().as_encoded_bytes());
    let mut stats = ImportProgress::default();
    let token = record(&root, &id, "", "running", &stats).unwrap();
    assert!(uncertain(&root, &id).unwrap());
    let revision = sha256_hex(token.as_bytes());
    assert!(blocks_submission(&root, &id, &revision, 0, false, "").unwrap());
    stats.received_revision = Some(revision.clone());
    acknowledge(&root, &id, "", &token, &stats).unwrap();
    assert_eq!(received(&root, &id).unwrap().as_deref(),Some(revision.as_str()));
    assert!(!uncertain(&root, &id).unwrap());
    assert!(confirm_unexecuted(&root, &id, unresolved(&root, &id).unwrap()["revision"].as_str().unwrap(), true).is_err());
    record(&root, &id, "", "empty", &stats).unwrap();
    assert_eq!(received(&root, &id).unwrap(),None);
    assert!(blocks_submission(&root, &id, &revision, 0, false, "").unwrap());
    assert!(blocks_submission(&root, &id, &revision, 0, true, "").unwrap());
    assert!(!blocks_submission(&root, &id, &revision, 0, true, "next").unwrap());
    assert!(blocks_submission(&root, &id, &token, 0, false, "").unwrap());
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(test)]
#[test]
fn stage_b_unheld_cli_running_unlocks_while_held_or_paid_blocks() {
    use crate::import::admission::{Attempt, Outcome, Permit};
    let _lock = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut env = crate::tests::TestEnvGuard::new();
    let root = std::env::temp_dir().join(format!("lmemory-stage-b-q-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(2)));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    env.set("LMEMORY_STATE_DIR", &root);
    env.set("LMEMORY_API_MAX", "20");

    // 1) Unheld CLI running receipt does NOT block or report unknown, EXCEPT while OS lock is held.
    let cli_id = sha256_hex(b"cli-session-day");
    let mut cli_stats = ImportProgress { cli_only: true, request_id: Some("req-cli-1".into()), ..Default::default() };
    record(&root, &cli_id, "g1", "running", &cli_stats).unwrap();
    assert!(!uncertain(&root, &cli_id).unwrap());
    assert!(!blocks_submission(&root, &cli_id, "rev1", 0, false, "g1").unwrap());
    {
        let _held = crate::config::acquire_named_lock(&format!("history-{cli_id}")).unwrap();
        // Another process sees it as held, while the lock owner itself passes caller_owns_lock=true without self-flock conflict!
        assert!(uncertain(&root, &cli_id).unwrap());
        assert!(blocks_submission(&root, &cli_id, "rev1", 0, false, "g1").unwrap());
        assert!(!uncertain_with_lock(&root, &cli_id, true).unwrap());
        assert!(!blocks_submission_with_lock(&root, &cli_id, "rev1", 0, false, "g1", true).unwrap());
    }
    let qst = run(&root, "--queue-status", false, None).unwrap();
    assert_eq!(qst["unknown"], 0);

    // Failed CLI receipt marks not_submitted_to_paid_api and allows retry.
    cli_stats.sessions = 1;
    record(&root, &cli_id, "g1", "failed", &cli_stats).unwrap();
    assert!(!blocks_submission(&root, &cli_id, "rev1", 0, false, "g1").unwrap());

    // 2) Paid HTTP API running receipt remains fail-closed even if mislabeled cli_only before key migration; page key is detected up front.
    let key_page = root.join("90 系统文件/自动化/自进化钥匙.md");
    fs::create_dir_all(key_page.parent().unwrap()).unwrap();
    fs::write(&key_page, "OPENAI_API_KEY=sk-proj-testkey1234567890abcdef\n").unwrap();
    assert!(!crate::llm::cli_only_configured(Some(&root), None));
    let api_id = sha256_hex(b"api-session-day");
    let ok = || Ok(());
    let p_api = Permit::Maintenance { request: "req-api-1", verify: &ok };
    let (att, pol) = Attempt::reserve("OPENAI_API_KEY", Some(&p_api)).unwrap();
    drop(pol);
    att.finish(Outcome::Unknown).unwrap();
    let api_stats = ImportProgress { cli_only: true, request_id: Some("req-api-1".into()), ..Default::default() };
    record(&root, &api_id, "g1", "running", &api_stats).unwrap();
    assert!(uncertain(&root, &api_id).unwrap());
    assert!(blocks_submission(&root, &api_id, "rev1", 0, false, "g1").unwrap());
    assert!(blocks_submission_with_lock(&root, &api_id, "rev1", 0, false, "g1", true).unwrap());

    // 3) Stage C: unheld CLI-only received/unknown (with CLI reservation and zero paid API reservations) unlock cleanly,
    //    whereas receipts lacking CLI proof or touching a paid API stay fail-closed.
    let cli_recv_id = sha256_hex(b"cli-received-session");
    let p_cli_r = Permit::Maintenance { request: "req-cli-recv", verify: &ok };
    let (att_r, pol_r) = Attempt::reserve("cli", Some(&p_cli_r)).unwrap();
    drop(pol_r);
    att_r.finish(Outcome::Received).unwrap();
    let mut cli_recv_stats = ImportProgress { request_id: Some("req-cli-recv".into()), received_revision: Some("rev-cr".into()), ..Default::default() };
    record(&root, &cli_recv_id, "g1", "received", &cli_recv_stats).unwrap();
    assert_eq!(received(&root, &cli_recv_id).unwrap(), None);
    assert_eq!(received_with_lock(&root, &cli_recv_id, true).unwrap(), None);
    assert!(!uncertain(&root, &cli_recv_id).unwrap());
    assert!(!blocks_submission(&root, &cli_recv_id, "rev-cr", 0, false, "g1").unwrap());
    let qst2 = run(&root, "--queue-status", false, None).unwrap();
    assert_eq!(qst2["unpublished"].as_array().unwrap().len(), 0);
    // channel=cli WITHOUT request-level ledger proof on unknown/received stays fail-closed!
    let unprov_id = sha256_hex(b"unproven-cli-unknown");
    let unprov_stats = ImportProgress { cli_only: true, request_id: Some("req-missing-ledger".into()), ..Default::default() };
    record(&root, &unprov_id, "g1", "unknown", &unprov_stats).unwrap();
    assert!(uncertain(&root, &unprov_id).unwrap());
    assert!(blocks_submission(&root, &unprov_id, "rev-u", 0, false, "g1").unwrap());
    let no_req_id = sha256_hex(b"cli-no-req-received");
    let no_req_stats = ImportProgress { cli_only: true, received_revision: Some("rev-nr".into()), ..Default::default() };
    record(&root, &no_req_id, "g1", "received", &no_req_stats).unwrap();
    assert_eq!(received(&root, &no_req_id).unwrap().as_deref(), Some("rev-nr"));
    // Corrupt/unproven unknown (no channel, no request_id) stays fail-closed.
    let orphan_id = sha256_hex(b"orphan-unknown");
    cli_recv_stats.request_id = None;
    cli_recv_stats.received_revision = None;
    record(&root, &orphan_id, "g1", "unknown", &cli_recv_stats).unwrap();
    assert!(uncertain(&root, &orphan_id).unwrap());
    assert!(blocks_submission(&root, &orphan_id, "rev-o", 0, false, "g1").unwrap());
    // Mixed CLI + paid API reservation stays fail-closed.
    let mix_id = sha256_hex(b"mixed-cli-paid");
    let p_mix = Permit::Maintenance { request: "req-mixed", verify: &ok };
    let (am1, pm1) = Attempt::reserve("cli", Some(&p_mix)).unwrap();
    drop(pm1);
    am1.finish(Outcome::Rejected).unwrap();
    let (am2, pm2) = Attempt::reserve("OPENAI_API_KEY", Some(&p_mix)).unwrap();
    drop(pm2);
    am2.finish(Outcome::Unknown).unwrap();
    let mix_stats = ImportProgress { request_id: Some("req-mixed".into()), ..Default::default() };
    record(&root, &mix_id, "g1", "unknown", &mix_stats).unwrap();
    assert!(uncertain(&root, &mix_id).unwrap());
    assert!(blocks_submission(&root, &mix_id, "rev-m", 0, false, "g1").unwrap());
    // Corrupt receipt JSON fails closed (Err).
    let bad_id = sha256_hex(b"corrupt-receipt");
    fs::write(receipt(&root, &bad_id), b"{not json").unwrap();
    assert!(uncertain(&root, &bad_id).is_err());
    assert!(blocks_submission(&root, &bad_id, "rev-b", 0, false, "g1").is_err());
    // Lock order smoke: concurrent reserve & unheld_unbilled_cli do not deadlock.
    let r_cl = root.clone();
    let t1 = std::thread::spawn(move || {
        let _p = crate::import::privacy::policy_lock().unwrap();
        let _ = blocks_submission(&r_cl, &cli_recv_id, "rev-cr", 0, false, "g1");
    });
    let t2 = std::thread::spawn(move || {
        let p = Permit::Maintenance { request: "req-order", verify: &ok };
        if let Ok((a, pol)) = Attempt::reserve("cli", Some(&p)) {
            drop(pol);
            let _ = a.finish(Outcome::Rejected);
        }
    });
    t1.join().unwrap();
    t2.join().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[cfg(test)]
#[test]
fn effective_cli_preserves_saved_pin_and_allows_auto_override() {
    let mut st = ImportState::default();
    st.cli = "auto".into();
    assert_eq!(effective_cli(&st, Some("pi")), Some("pi"));
    assert_eq!(effective_cli(&st, None), Some("auto"));
    assert_eq!(effective_cli(&st, Some("  ")), Some("auto"));
    st.cli = String::new();
    assert_eq!(effective_cli(&st, Some("pi")), Some("pi"));
    st.cli = "claude".into();
    assert_eq!(effective_cli(&st, Some("pi")), Some("claude"));
}
