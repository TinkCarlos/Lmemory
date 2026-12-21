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
    generation: String,
    batch: usize,
    jobs: Vec<Job>,
}

pub(super) fn key(sess: &RawSession, day: NaiveDate) -> String {
    sha256_hex(format!("{}\0{}\0{day}", sess.agent, sess.session_id).as_bytes())
}

pub(super) fn source_id(path: &Path) -> String {
    sha256_hex(path.as_os_str().as_encoded_bytes())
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
    let plan = Plan { generation: st.queue_id.clone(), batch, jobs };
    write_verified(&manifest(v, &st.queue_id), &serde_json::to_vec(&plan).map_err(|e| e.to_string())?)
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
                Some("running" | "received" | "unknown" | "complete" | "empty" | "covered" | "excluded" | "failed" | "deferred" | "changed")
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

pub(super) fn uncertain(v: &Path, id: &str) -> Result<bool, String> {
    Ok(matches!(read_receipt(v, id)?["status"].as_str(), Some("running" | "unknown")))
}

pub(super) fn received(v: &Path, id: &str, revision: &str) -> Result<bool, String> {
    let row = read_receipt(v, id)?;
    Ok(row["status"] == "received" && row["input_revision"].as_str().is_none_or(|r| r == revision))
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

fn status(v: &Path, job: &Job, generation: &str) -> Result<String, String> {
    let row = read_receipt(v, &job.id)?;
    if matches!(row["status"].as_str(), Some("running" | "received")) && active(&job.id)? {
        return Ok("running".into());
    }
    if matches!(row["status"].as_str(), Some("running" | "unknown")) {
        return Ok("unknown".into());
    }
    if row["status"] == "received" && row["input_revision"].as_str().is_none_or(|r| r == job.revision) {
        return Ok("received".into());
    }
    if row["generation"] != generation {
        return Ok("pending".into());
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
    if let Some(revision) = &stats.received_revision {
        row["model_received"] = json!(true);
        row["input_revision"] = json!(revision);
    }
    if state == "received" {
        // Candidates are not committed items.
        row["new_items"] = json!(0);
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
    let bytes = row.to_string();
    write_verified(&receipt(v, id), bytes.as_bytes())?;
    Ok(sha256_hex(bytes.as_bytes()))
}

fn process(
    v: &Path,
    st: &ImportState,
    job: &Job,
    paths: &HashMap<String, PathBuf>,
    existing: &ExistingPages,
    progress: &mut ImportProgress,
) -> Result<&'static str, String> {
    if st.local_only(&job.agent) {return Ok("excluded");}
    let day = NaiveDate::parse_from_str(&job.day, "%Y-%m-%d").map_err(|e| e.to_string())?;
    let mut origin: Option<RawSession> = None;
    let mut turns = Vec::new();
    for source in &job.sources {
        let path = paths.get(source).ok_or("source missing")?;
        let sessions = if job.agent == "opencode" {
            sources::read_opencode(path, Some(job.database_session.as_deref().ok_or("missing database session")?))?
        } else {
            read_source(&job.agent, path)?
        };
        for mut s in sessions {
            if key(&s, day) != job.id {
                continue;
            }
            if s.nocapture {
                // A marker added after enqueue must also protect the previously imported excerpt.
                crate::capture::persist_session_opt_out(&s.agent, &s.session_id)?;
                if !crate::capture::session_opt_out_status(&s.agent, &s.session_id)? {
                    return Err("session opt-out was not persisted".into());
                }
                return Ok("excluded");
            }
            if is_excluded_eval_session(&s) || skip_session(existing, &s, s.nocapture, progress, None, true)? {
                return Ok("excluded");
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
    if revision(&s, &turns) != job.revision {
        return Ok("changed");
    }
    let folder = zones::path(v, FOLDER_DEFAULT);
    if !slice_needs_distill(&s, day, &turns, existing, job.reprocess) {
        return Ok("covered");
    }
    let cli = (!st.cli.trim().is_empty()).then_some(st.cli.as_str());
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

// This operation only records a human-confirmed non-execution. It cannot call a provider,
// act on a stale receipt, or race an in-flight import.
pub(super) fn confirm_unexecuted(v: &Path, id: &str, revision: &str, dry: bool) -> Result<(), String> {
    let _lock = if dry { None } else { Some(acquire_named_lock("import").map_err(|e| e.to_string())?) };
    if !uncertain(v, id)? || unresolved(v, id)?["revision"] != revision {
        return Err("no matching unresolved request".into());
    }
    if !dry {
        let mut r = read_receipt(v, id)?;
        r["status"] = json!("deferred");
        if matches!(r["review_state"].as_str(),Some("running"|"unknown")) {
            r["review_state"] = json!("deferred");
        }
        r["verified_unexecuted_at"] = json!(Utc::now().to_rfc3339());
        write_verified(&receipt(v, id), r.to_string().as_bytes())?;
    }
    Ok(())
}

fn run(v: &Path, op: &str, dry: bool) -> Result<Value, String> {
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
                    if row["status"] == "received" && !active(id)? {
                        unpublished.push(json!({"job":id,"at":row["at"]}));
                    } else if matches!(row["status"].as_str(), Some("running" | "unknown")) && !active(id)? {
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
    if plan.batch == 0 || plan.generation != st.queue_id {
        return Err("history authorization changed".into());
    }
    if !dry && op != "--queue-status" && !plan.jobs.is_empty() {
        let Some(_worker) = try_acquire_named_lock("history-worker").map_err(|e| e.to_string())? else {
            return Ok(json!({"import":"busy"}));
        };
        let mut attempted = 0;
        // Don't monopolize the import lock. Recheck revocation before every session day.
        let mut due = Vec::new();
        for j in &plan.jobs {
            let state = status(v, j, &plan.generation)?;
            if matches!(state.as_str(), "pending" | "failed" | "deferred") {
                due.push((state != "pending", j));
            }
        }
        due.sort_by_key(|(retry, _)| *retry);
        let paths: HashMap<_, _> = if due.is_empty() {
            HashMap::new()
        } else {
            discover_all_transcript_files()
                .into_iter()
                .filter(|(k, _)| st.includes(k))
                .map(|(_, p)| (source_id(&p), p))
                .collect()
        };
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
            let _lock = acquire_named_lock("import").map_err(|e| e.to_string())?;
            let current = read_import_state()?;
            if !current.allows_model()
                || !current.applies_to(v)
                || current.queue_id != plan.generation
                || !current.includes(&j.agent)
            {
                return Ok(json!({"import":"off","reason":"authorization_changed"}));
            }
            if !matches!(status(v, j, &plan.generation)?.as_str(), "pending" | "failed" | "deferred") {
                continue;
            }
            if attempted == 0 {
                existing = index_existing_imported_pages(&zones::path(v, FOLDER_DEFAULT));
            }
            let mut stats = ImportProgress {
                limit: 1,
                exclusions: current.exclude_roots.clone(),
                queued_run: true,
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
            let result = match process(v, &current, j, &paths, &existing, &mut stats) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("history {} {}: {}", j.agent, &j.id[..12], redact_secrets_always(&e));
                    if stats.received_revision.is_some() {
                        "received"
                    } else if stats.sessions > 0 {
                        "unknown"
                    } else {
                        "failed"
                    }
                }
            };
            record(v, &j.id, &plan.generation, result, &stats)?;
            attempted += 1;
            if matches!(result, "deferred" | "unknown") {
                break;
            }
        }
    }
    let mut counts = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let (mut pending, mut failed, mut running) = (0, 0, 0);
    for j in &plan.jobs {
        let state = status(v, j, &plan.generation)?;
        if state == "running" { running += 1; }
        if matches!(state.as_str(), "pending" | "deferred" | "failed") {
            pending += 1;
        }
        if state == "unknown" && !unresolved_rows.iter().any(|r| r["job"] == j.id) {
            unresolved_rows.push(unresolved(v, &j.id)?);
        }
        if matches!(state.as_str(), "failed" | "changed" | "received") {
            failed += 1;
        }
        *counts.entry(j.agent.clone()).or_default().entry(state).or_default() += 1;
    }
    let unknown = unresolved_rows.len();
    if !dry && op != "--queue-status" && pending + failed + unknown + running == 0 && needs_work(v, &st) {
        write_verified(&finished(v), st.queue_id.as_bytes())?;
    }
    Ok(
        json!({"import":if dry {"dry-run"} else if unknown+failed>0 || !unpublished.is_empty() {"partial"} else if running>0 {"running"} else if pending>0 {"queued"} else {"done"},
        "total":plan.jobs.len(),"pending":pending,"running":running,"unknown":unknown,"unresolved":unresolved_rows,"unpublished":unpublished,"failed":failed,"channels":counts}),
    )
}

pub(super) fn command(v: &Path, op: &str, dry: bool, summary: &mut Value) -> i32 {
    match run(v, op, dry) {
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
    stats.received_revision = Some(revision.clone());
    acknowledge(&root, &id, "", &token, &stats).unwrap();
    assert!(received(&root, &id, &revision).unwrap());
    assert!(!uncertain(&root, &id).unwrap());
    assert!(confirm_unexecuted(&root, &id, unresolved(&root, &id).unwrap()["revision"].as_str().unwrap(), true).is_err());
    record(&root, &id, "", "empty", &stats).unwrap();
    assert!(!received(&root, &id, &revision).unwrap());
    fs::remove_dir_all(&root).unwrap();
}
