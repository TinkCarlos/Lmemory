//! A coalescing local inbox. An event is acknowledged only after publishing the
//! excerpt. A newer event arriving during import always owns the next pass.
use super::*;
use crate::config::{sha256_hex, try_acquire_named_lock, vault_state_dir};
use serde_json::json;
type Res<T> = Result<T, String>;

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    agent: String,
    sid: String,
    file: PathBuf,
    cwd: String,
    event: String,
    generation: String,
    permission: String,
    attempt: u32,
    after: i64,
    #[serde(default)]
    observed: Option<(u64, u128)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting: Option<Waiting>,
    #[serde(default)]
    reflection: Reflection,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    prompt_hash: String,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Waiting {
    Source,
    Snapshot,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reflection {
    Off,
    // Legacy jobs have no per-source grant. Keep local processing without granting model access.
    #[default]
    Local,
    Model,
}
fn limit(st: &ImportState, agent: &str) -> Reflection {
    match session_reflect_mode(st.allows_model() && !st.local_only(agent)) {
        DistillMode::Off => Reflection::Off,
        DistillMode::LocalOnly => Reflection::Local,
        _ => Reflection::Model,
    }
}
// A later prompt in the same transcript still contains earlier turns. Persist
// explicit local restrictions independently of the short-lived job and source.
fn ceiling(v: &Path, agent: &str, sid: &str) -> Reflection {
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    match fs::read(dir(v).join(format!("{id}.limit"))) {
        Ok(raw) => serde_json::from_slice(&raw).unwrap_or(Reflection::Off),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Reflection::Model,
        Err(_) => Reflection::Off,
    }
}
pub(super) fn restricted(v: &Path, s: &RawSession) -> bool {
    ceiling(v, &s.agent, &s.session_id) != Reflection::Model
}
fn generation(st: &ImportState) -> String {
    sha256_hex(format!("{}|{}|{}", st.at, st.queue_id, st.history_scope).as_bytes())
}
fn dir(v: &Path) -> PathBuf {
    vault_state_dir(v).join("live")
}
fn save(p: &Path, j: &Job) -> Res<()> {
    write_verified(p, &serde_json::to_vec(j).map_err(|e| e.to_string())?)
}
fn permitted(st: &ImportState, v: &Path, agent: &str, cwd: &str) -> bool {
    st.consent
        && st.applies_to(v)
        && st.includes(agent)
        && !capture_disabled_by_env()
        && !is_eval_or_temp_cwd(cwd)
        && !matches_exclusion(cwd, &st.exclude_roots)
}

pub(crate) fn enqueue(
    v: &Path,
    agent: &str,
    sid: &str,
    file: &str,
    cwd: &str,
    event: &str,
    prompt: &str,
) -> Res<Option<String>> {
    let st = read_import_state()?;
    if !permitted(&st, v, agent, cwd)
        || sid.is_empty()
        || sid.len() > 128
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Ok(None);
    }
    let root = dir(v);
    let mut create = fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        create.mode(0o700);
    }
    create.create(&root).map_err(|e| e.to_string())?;
    if root.is_symlink() {
        return Err("unsafe live queue".into());
    }
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    let _guard = acquire_named_lock("live-events").map_err(|e| e.to_string())?;
    let path = root.join(format!("{id}.json"));
    let mut job = Job {
        prompt_hash: if prompt.is_empty() {
            String::new()
        } else {
            prompt_hash(prompt)
        },
        agent: agent.into(),
        sid: sid.into(),
        file: file.into(),
        cwd: cwd.into(),
        event: event.into(),
        generation: format!(
            "{}-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id()
        ),
        permission: generation(&st),
        attempt: 0,
        after: 0,
        observed: None,
        waiting: None,
        reflection: limit(&st, agent),
        revision: String::new(),
    };
    if path.exists() {
        let prev = read(&path)?;
        if prev.permission == job.permission {
            job.reflection = job.reflection.min(prev.reflection);
            if job.prompt_hash.is_empty() {
                job.prompt_hash = prev.prompt_hash;
            }
            if prev.event == "end" && event != "prompt" {
                job.event = prev.event;
            }
            if job.file.as_os_str().is_empty() {
                job.file = prev.file;
            }
        }
    }
    if path.with_extension("source").exists() {
        let src = read(&path.with_extension("source"))?;
        if src.permission == job.permission {
            job.reflection = job.reflection.min(src.reflection);
        }
    }
    let prior = ceiling(v, agent, sid);
    job.reflection = job.reflection.min(prior);
    if job.reflection < prior && st.allows_model() {
        write_verified(
            &path.with_extension("limit"),
            serde_json::to_string(&job.reflection)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
    }
    if event == "prompt" && !cwd.is_empty() && !crate::capture::session_opted_out(agent, sid) {
        save(&path.with_extension("source"), &job)?;
    }
    save(&path, &job)?;
    Ok(Some(id))
}
fn read(p: &Path) -> Res<Job> {
    if p.is_symlink() || fs::metadata(p).map_err(|e| e.to_string())?.len() > 32768 {
        return Err("unsafe event".into());
    }
    serde_json::from_slice(&fs::read(p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn agy_file(j: &Job) -> Res<Option<PathBuf>> {
    let roots = match env::var("LMEMORY_ANTIGRAVITY_BRAIN") {
        Ok(p) if !p.is_empty() => vec![expand_tilde(&p)],
        Ok(_) => vec![],
        Err(_) => vec![
            home_dir().join(".gemini/antigravity/brain"),
            home_dir().join(".gemini/antigravity-cli/brain"),
        ],
    };
    for r in roots {
        let logs = r.join(&j.sid).join(".system_generated/logs");
        for name in ["transcript_full.jsonl", "transcript.jsonl"] {
            let p = logs.join(name);
            if !p.try_exists().map_err(|e| e.to_string())? {
                continue;
            }
            let file = p.canonicalize().map_err(|e| e.to_string())?;
            if !file.is_file() || !file.starts_with(r.canonicalize().map_err(|e| e.to_string())?) {
                return Err("unsafe transcript".into());
            }
            return Ok(Some(p));
        }
    }
    Ok(None)
}
fn snapshot(j: &Job) -> Res<Option<(RawSession, bool, Option<Vec<RawTurn>>)>> {
    let mut s = match j.agent.as_str() {
        "codex" => {
            let root = project_root(&j.cwd);
            if !eligible_codex_file(&j.file, &j.sid, &root)? {
                return Ok(None);
            }
            let (s, settled, all) =
                read_codex_turns(&j.file, true).ok_or("transcript not settled")?;
            return Ok(Some((s, settled, Some(all))));
        }
        "antigravity" => {
            let file = agy_file(j)?.ok_or("waiting for transcript")?;
            let Some(s) = read_agy(&file, true, ActionFormat::Current) else {
                return Ok(None);
            };
            s
        }
        "opencode" => {
            let mut rows =
                sources::read_opencode_rows(&sources::opencode_path(), Some(&j.sid), true)?;
            let Some(s) = rows.pop() else { return Ok(None) };
            s
        }
        _ => return Ok(None),
    };
    if s.cwd.is_empty() {
        s.cwd = j.cwd.clone();
    }
    let settled = j.event != "interrupt" && s.turns.last().is_some_and(|t| !t.answer.is_empty());
    if !settled {
        s.turns.pop();
    }
    s.turns.retain(|t| !t.answer.trim().is_empty());
    Ok(Some((s, settled, None)))
}

fn prompt_hash(s: &str) -> String {
    sha256_hex(
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .as_bytes(),
    )
}
fn age(j: &Job) -> i64 {
    Utc::now().timestamp()
        - j.generation
            .split('-')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            / 1_000_000_000
}
fn stamp(j: &Job) -> Res<Option<(u64, u128)>> {
    if j.agent == "opencode" {
        return Ok(None);
    }
    let actual = if j.agent == "antigravity" {
        let Some(file) = agy_file(j)? else { return Ok(None) };
        file
    } else {
        j.file.clone()
    };
    // A full transcript may replace a short one with the same size and timestamp.
    let full = actual
        .file_name()
        .is_some_and(|n| n == "transcript_full.jsonl");
    let meta = match fs::metadata(actual) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    Ok(Some((
        meta.len().saturating_mul(2) + u64::from(full),
        meta.modified()
            .map_err(|e| e.to_string())?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos(),
    )))
}
fn process(v: &Path, j: &mut Job, receipt: &Path, reviewing: bool) -> Res<bool> {
    let st = read_import_state()?;
    if j.permission != generation(&st) || !permitted(&st, v, &j.agent, &j.cwd) {
        return Ok(true);
    }
    if j.observed.is_none() && matches!(j.agent.as_str(), "codex" | "antigravity") {
        j.waiting = Some(Waiting::Source);
        return Ok(false);
    }
    let Some((mut s, settled, recovery)) = snapshot(j)? else {
        return Ok(j.agent == "codex" || j.event == "interrupt" || age(j) > 120);
    };
    if s.session_id != j.sid
        || s.cwd.is_empty()
        || !Path::new(&s.cwd).is_absolute()
        || is_excluded_eval_session(&s)
        || !permitted(&st, v, &j.agent, &s.cwd)
        || (!j.cwd.is_empty() && project_root(&s.cwd) != project_root(&j.cwd))
    {
        return Ok(true);
    }
    if crate::capture::session_opted_out(&j.agent, &j.sid) {
        s.nocapture = true;
    }
    if let Some(at) = st.since_for(&s.agent)? {
        s.turns
            .retain(|t| DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt| dt >= at));
    }
    let settled = settled
        && (j.prompt_hash.is_empty()
            || s.turns
                .last()
                .is_some_and(|t| prompt_hash(&t.ask) == j.prompt_hash)
            || j.agent == "codex"
                && j.event != "prompt"
                && s.turns.iter().any(|t| prompt_hash(&t.ask) == j.prompt_hash));
    if s.turns.is_empty() && !s.nocapture {
        return Ok(settled || j.event == "interrupt");
    }
    let root = project_root(&s.cwd);
    let asks = s.turns.iter().map(|t| t.ask.clone()).collect::<Vec<_>>();
    let count = s.turns.iter().map(|t| t.actions.len()).sum();
    let result_path = receipt.with_extension("reflected");
    let throttle = if result_path.try_exists().map_err(|e| e.to_string())? {
        result_path.as_path()
    } else {
        receipt
    };
    let (due, turns, actions) = crate::capture::should_reflect_from_asks(throttle, &asks, count);
    let metadata = |p: &Path| -> Res<Value> {
        match fs::read(p) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
            Err(e) => Err(e.to_string()),
        }
    };
    let prev = metadata(throttle)?;
    let reviewed = prev["last_reflect_turns"].as_u64().unwrap_or_default() as usize;
    let important = s.turns.iter().skip(reviewed).any(|t| {
        let text = t.answer.to_lowercase();
        t.actions.len() >= 2
            && [
                "verified",
                "passed",
                "confirmed",
                "验证通过",
                "回读",
                "已连通",
                "已上线",
                "验收通过",
                "已完成",
            ]
            .iter()
            .any(|k| text.contains(k))
    });
    let mut progress = ImportProgress {
        recovery,
        exclusions: st.exclude_roots.clone(),
        limit: usize::MAX,
        ..Default::default()
    };
    let mut state = json!({"agent":j.agent,"at":Utc::now().to_rfc3339(),"event":j.event,
       "last_reflect_turns":reviewed,"last_reflect_actions":prev["last_reflect_actions"].as_u64().unwrap_or_default(),
       "last_reflect_epoch":prev["last_reflect_epoch"].as_i64().unwrap_or_default()});
    let check = || -> Res<bool> {
        let now = read_import_state()?;
        Ok(generation(&now) == j.permission
            && permitted(&now, v, &j.agent, &root)
            && now.local_only(&j.agent) == st.local_only(&j.agent)
            && now.distill == st.distill)
    };
    let review = receipt.with_extension("reflect");
    let mode = match j
        .reflection
        .min(limit(&st, &s.agent))
        .min(ceiling(v, &s.agent, &s.session_id))
    {
        Reflection::Off => DistillMode::Off,
        Reflection::Local => DistillMode::LocalOnly,
        Reflection::Model => DistillMode::LlmOrLocal,
    };
    let should_review =
        mode != DistillMode::Off && (due || important || j.event == "end" && turns > reviewed);
    if !reviewing {
        let last = metadata(receipt)?;
        // Local publication uses the per-day writer lock and can proceed during other sessions' inference.
        if !check()? {
            return Ok(true);
        }
        let (pages, _, _, _, _) = import_parsed_session(
            v,
            s.clone(),
            Some(&root),
            DistillMode::Off,
            None,
            None,
            false,
            false,
            &mut progress,
        )?;
        if progress.preserved != 0 {
            j.waiting = Some(Waiting::Snapshot);
            return Ok(false);
        }
        if pages > 0 || last["turns"] != turns {
            let mut con =
                crate::index::connect(&crate::index::cache_path(v)).map_err(|e| e.to_string())?;
            crate::index::refresh_with_embed(v, &mut con, false, false)
                .map_err(|e| e.to_string())?;
        }
        state["pages_written"] = json!(pages);
        state["turns"] = json!(turns);
        state["generation"] = json!(j.generation);
        state["indexed_at"] = json!(Utc::now().to_rfc3339());
        state["status"] = json!(if s.nocapture { "excluded" } else { "indexed" });
        // Preserve old checkpoints and ambiguous sends across upgrades.
        if !result_path.exists() && last["status"] == "unknown" {
            write_verified(&result_path, last.to_string().as_bytes())?;
        }
        if s.nocapture {
            let _event = acquire_named_lock("live-events").map_err(|e| e.to_string())?;
            for p in [receipt.with_extension("source"), review] {
                if p.exists() {
                    fs::remove_file(p).map_err(|e| e.to_string())?;
                }
            }
            write_verified(receipt, state.to_string().as_bytes())?;
            return Ok(true);
        }
        let ready = settled || j.event == "prompt";
        if ready && should_review {
            let _event = acquire_named_lock("live-events").map_err(|e| e.to_string())?;
            // A newer notification supersedes this snapshot, never vice versa.
            if read(&receipt.with_extension("json"))?.generation == j.generation {
                let mut next = j.clone();
                next.after = 0;
                next.attempt = 0;
                next.observed = None;
                next.reflection = next.reflection.min(limit(&st, &s.agent));
                next.revision = queue::revision(&s, &s.turns);
                save(&review, &next)?;
                state["reflection_queued_at"] = json!(Utc::now().to_rfc3339());
            }
        }
        write_verified(receipt, state.to_string().as_bytes())?;
        if ready {
            crate::ops::reflect::finish(v, &format!("{}:{}", s.agent, s.session_id))?;
        }
        return Ok(settled);
    }
    // A worker may not send content appended after its own capture permission.
    if s.nocapture || !should_review || j.revision != queue::revision(&s, &s.turns) {
        return Ok(true);
    }
    {
        let Some(_import) = try_acquire_named_lock("import").map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        if !check()?
            || crate::capture::session_opted_out(&j.agent, &j.sid)
            || read(&review)?.generation != j.generation
        {
            return Ok(true);
        }
        state["generation"] = json!(j.generation);
        state["started_at"] = json!(Utc::now().to_rfc3339());
        state["turns"] = json!(turns);
        let result = import_parsed_session(
            v,
            s,
            Some(&root),
            mode,
            (!st.cli.is_empty()).then_some(&st.cli),
            None,
            false,
            false,
            &mut progress,
        );
        if let (Err(error), Some(revision)) = (&result, &progress.received_revision) {
            state["status"] = json!("received");
            state["model_received"] = json!(true);
            state["input_revision"] = json!(revision);
            state["finished_at"] = json!(Utc::now().to_rfc3339());
            write_verified(&result_path, state.to_string().as_bytes())?;
            eprintln!("lmemory: response received without publication: {}", redact_secrets_always(error));
            // If publication stopped a multi-day pass, recheck consent and the input
            // snapshot on the next pass before attempting any of the remaining days.
            return Ok(!progress.retry_after_receipt);
        }
        let (_, _, fail, rules, skills) = result?;
        if progress.preserved != 0 && !fail && !progress.unknown {
            j.waiting = Some(Waiting::Snapshot);
            return Ok(false);
        }
        state["rules"] = json!(rules);
        state["skills"] = json!(skills);
        state["status"] = json!(if progress.unknown || progress.prior_unknown > 0 {
            "unknown"
        } else if fail {
            "retry"
        } else if mode == DistillMode::LocalOnly {
            "local"
        } else {
            "reviewed"
        });
        if !fail && !progress.unknown && (progress.eligible > 0 || progress.completed > 0) {
            state["last_reflect_turns"] = json!(turns);
            state["last_reflect_actions"] = json!(actions);
            state["last_reflect_epoch"] = json!(Utc::now().timestamp());
        }
        state["finished_at"] = json!(Utc::now().to_rfc3339());
        write_verified(&result_path, state.to_string().as_bytes())?;
        if progress.retryable_failure {
            return Err("reflection deferred".into());
        }
    }
    if j.event == "end" && mode == DistillMode::LlmOrLocal && settled && !progress.unknown {
        resume_after_capture(v);
    }
    Ok(true)
}
pub(crate) fn status(v: &Path) -> Value {
    let mut counts = BTreeMap::<String, usize>::new();
    let mut latest = BTreeMap::<String, String>::new();
    for e in fs::read_dir(dir(v)).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|e| e == "candidate") {
            *counts.entry("needs_evidence".into()).or_default() += 1;
        }
        if p.extension().is_some_and(|e| e == "review") {
            *counts.entry("skill_review".into()).or_default() += 1;
        }
        if p.extension().is_some_and(|ext| ext == "reflect" || ext == "json") {
            let kind = match read(&p) {
                Err(_) => "invalid",
                Ok(Job { waiting: Some(Waiting::Source), .. }) => "waiting_source",
                Ok(Job { waiting: Some(Waiting::Snapshot), .. }) => "waiting_snapshot",
                Ok(job) if job.attempt > 0 => "retry",
                _ if p.extension().is_some_and(|ext| ext == "reflect") => "reflection_pending",
                _ => "pending",
            };
            *counts.entry(kind.into()).or_default() += 1;
        } else if p.extension().is_some_and(|ext| ext == "reflected") {
            match fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                Some(r) if r["status"] == "received" => {
                    *counts.entry("received".into()).or_default() += 1
                }
                Some(r) if r["status"] == "unknown" => {
                    *counts.entry("unknown".into()).or_default() += 1
                }
                None => *counts.entry("invalid".into()).or_default() += 1,
                _ => (),
            }
        } else if p.extension().is_some_and(|ext| ext == "receipt") {
            if let Some(r) = fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                if r["status"] == "unknown" && !p.with_extension("reflected").exists() {
                    *counts.entry("unknown".into()).or_default() += 1;
                }
                if let (Some(a), Some(at)) = (
                    r["agent"].as_str(),
                    r["indexed_at"].as_str().or_else(|| r["at"].as_str()),
                ) {
                    let t = latest.entry(a.into()).or_default();
                    if at > t.as_str() {
                        *t = at.into()
                    }
                }
            }
        }
    }
    json!({"queue":counts,"last_capture":latest})
}
pub(crate) fn drain(v: &Path, only: Option<&str>) -> Res<()> {
    let local = drain_stage(v, only, false);
    let model = drain_stage(v, only, true);
    local.and(model)
}
pub(crate) fn drain_stage(v: &Path, only: Option<&str>, reviewing: bool) -> Res<()> {
    let extension = if reviewing { "reflect" } else { "json" };
    if capture_disabled_by_env() || !dir(v).exists() {
        return Ok(());
    }
    let mut errors = 0;
    let paths: Vec<_> = if let Some(id) = only {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid live job ID".into());
        }
        vec![dir(v).join(format!("{id}.{extension}"))]
    } else {
        fs::read_dir(dir(v))
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|it| it.path()))
            .collect::<std::io::Result<_>>()
            .map_err(|e| e.to_string())?
    };
    for p in paths {
        if reviewing && p.extension().is_some_and(|s| s == "ack") {
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
                if let Err(e) = queue::restore_ack(v, id) {
                    errors += 1;
                    eprintln!("lmemory: cannot restore receipt {}: {e}", &id[..12]);
                }
            }
            continue;
        }
        if p.extension().is_none_or(|s| s != extension) {
            continue;
        }
        let id = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("invalid queue file")?;
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(_guard) = try_acquire_named_lock(&if reviewing {
            format!("review-live-{id}")
        } else {
            format!("live-{id}")
        })
        .map_err(|e| e.to_string())?
        else {
            continue;
        };
        loop {
            let mut j = match read(&p) {
                Ok(j) => j,
                Err(_) if !p.exists() => break,
                Err(e) => {
                    errors += 1;
                    eprintln!("lmemory: invalid live event {}: {e}", &id[..12]);
                    break;
                }
            };
            let deferred = j.after > Utc::now().timestamp();
            let waiting = j.waiting.take().is_some();
            if deferred && !waiting {
                break;
            }
            let result = match stamp(&j) {
                Ok(observed) => {
                    if waiting {
                        if deferred && j.observed == observed {
                            break;
                        }
                    } else if !reviewing && j.event == "prompt" && observed.is_some()
                        && j.observed == observed && age(&j) < 86400
                    {
                        break;
                    }
                    j.observed = observed;
                    process(v, &mut j, &p.with_extension("receipt"), reviewing)
                }
                Err(err) => Err(err),
            };
            let _event = acquire_named_lock("live-events").map_err(|e| e.to_string())?;
            if !p.exists() {
                break;
            }
            if read(&p)?.generation != j.generation {
                continue;
            }
            match result {
                Ok(true) => fs::remove_file(&p).map_err(|e| e.to_string())?,
                Ok(false) if j.waiting.is_some() => {
                    // A changed source wakes immediately. Recheck unchanged stamps for edits to the excerpt.
                    j.attempt = 0;
                    j.after = Utc::now().timestamp() + 86400;
                    save(&p, &j)?;
                }
                Ok(false) => {
                    if !reviewing && (j.event == "interrupt" || age(&j) > 86400) {
                        fs::remove_file(&p).map_err(|e| e.to_string())?;
                        break;
                    }
                    j.after =
                        Utc::now().timestamp() + if age(&j) > 600 && !reviewing { 30 } else { 1 };
                    save(&p, &j)?;
                }
                Err(err) => {
                    j.observed = None;
                    j.attempt = j.attempt.saturating_add(1);
                    j.after = Utc::now().timestamp() + (1_i64 << j.attempt.min(10));
                    save(&p, &j)?;
                    errors += 1;
                    eprintln!(
                        "lmemory: {} live {}: {}",
                        j.agent,
                        &id[..12],
                        crate::redact::redact_secrets_always(&err)
                    );
                }
            }
            break;
        }
    }
    if errors > 0 {
        Err(format!("{errors} live capture failures"))
    } else {
        Ok(())
    }
}

pub(crate) fn enable_opencode(v: &Path) -> Res<()> {
    let _g = acquire_named_lock("import").map_err(|e| e.to_string())?;
    let mut st = read_import_state()?;
    if !st.consent || !st.applies_to(v) {
        return Err("existing local capture consent required".into());
    }
    if !st.includes("opencode") {
        if st.agents.is_empty() {
            st.agents = CHANNELS
                .iter()
                .filter(|a| st.includes(a))
                .map(|a| a.to_string())
                .collect();
        }
        st.extra.insert(
            "opencode_local_since".into(),
            json!(Utc::now().to_rfc3339()),
        );
        st.agents.push("opencode".into());
        save_import_state(&st)?;
    }
    println!(
        "{}",
        json!({"agent":"opencode","local_only":st.local_only("opencode"),"since":st.extra.get("opencode_local_since")})
    );
    Ok(())
}

pub(crate) fn authorize(
    v: &Path,
    root: &str,
    session: &str,
    bound: Option<&Value>,
) -> Res<(Vec<RawTurn>, Value)> {
    let (agent, sid) = session
        .split_once(':')
        .ok_or("use session from current hook")?;
    if !matches!(agent, "codex" | "opencode" | "antigravity")
        || sid.is_empty()
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("invalid source".into());
    }
    let st = read_import_state()?;
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    let source: Job = if let Some(record) = bound {
        serde_json::from_value(record.clone()).map_err(|_| "invalid source metadata")?
    } else {
        read(&dir(v).join(format!("{id}.source"))).map_err(|_| "no active source")?
    };
    let age = Utc::now().timestamp()
        - source
            .generation
            .split('-')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            / 1_000_000_000;
    if age > 86400
        || source.permission != generation(&st)
        || !permitted(&st, v, agent, root)
        || source.sid != sid
        || source.agent != agent
        || project_root(&source.cwd) != root
        || crate::capture::session_opted_out(agent, sid)
    {
        return Err("unauthorized session".into());
    }
    let Some((s, _, _)) = snapshot(&source)? else {
        return Err("no eligible source transcript".into());
    };
    if s.session_id != sid
        || project_root(&s.cwd) != root
        || s.nocapture
        || is_excluded_eval_session(&s)
    {
        return Err("source not available".into());
    }
    let since = st.since_for(agent)?;
    let mut actual: Vec<_> = s
        .turns
        .into_iter()
        .filter(|t| {
            prompt_hash(&t.ask) == source.prompt_hash
                && since
                    .is_none_or(|at| DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt| dt >= at))
        })
        .collect();
    // Repeated generic prompts are not a reliable identity. Require a unique source.
    if actual.len() != 1 {
        actual.clear();
    }
    Ok((
        actual,
        serde_json::to_value(source).map_err(|e| e.to_string())?,
    ))
}
