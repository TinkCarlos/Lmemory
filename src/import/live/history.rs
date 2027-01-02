//! Opt-in local history. The query API cannot supply a source file.
use super::*;
use crate::{
    assist, config,
    recall::{RecallProjectCtx, RecallResult},
    redact,
};

#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) raw_fallback: bool,
    pub(crate) vault_was_none: bool,
    pub(crate) is_evidence: bool,
    pub(crate) archived: Option<(String, Vec<usize>)>,
    pub(crate) cited: Vec<String>,
}
impl Plan {
    pub(crate) fn current(&self, v: &Path) -> bool {
        self.cited.iter().all(|rel| {
            let Ok(path) = zones::normalize_inside_vault(v, rel) else {
                return false;
            };
            let Ok(bytes) = crate::mcp::read_regular_md_bounded(&path) else {
                return false;
            };
            let Ok(raw) = std::str::from_utf8(&bytes) else {
                return false;
            };
            let (meta, _) = split_frontmatter(raw);
            !privacy::hidden_page(v, &meta, raw)
                && !crate::redact::is_secret_page(&zones::canon(v, rel), &meta)
        })
    }
    pub(crate) fn classify(&mut self, r: &RecallResult, evidence: bool, supplemented: bool) {
        self.is_evidence = evidence;
        if r.conflict.is_some()
            || r.stale_index_detected
            || r.hits.iter().any(|h| {
                h.conflict.is_some()
                    || h.tier == "dead"
                    || matches!(h.doc_type.as_str(), "guardrail" | "correction")
            })
        {
            return;
        }
        if r.history_matches == Some(1) && !r.hits.is_empty() {
            return;
        }
        if r.confidence == "none" || r.hits.is_empty() {
            if !supplemented {
                self.raw_fallback = true;
                self.vault_was_none = true;
            }
            return;
        }
        let hit = &r.hits[0];
        if hit.status == "superseded" || (hit.tier == "rule" && r.confidence != "low") {
            return;
        }
        if !evidence && r.missing_identifiers.is_empty() && hit.doc_type == "session-excerpt" {
            self.archived = Some((
                hit.rel.clone(),
                hit.snippets.iter().map(|p| p.line).collect(),
            ));
        }
        if !supplemented
            && (!r.missing_identifiers.is_empty()
                || r.partial
                || r.confidence == "low"
                || (r.strong == 0
                    && hit.generated_answer.is_none()
                    && hit.doc_type != "session-excerpt"))
        {
            self.raw_fallback = true;
            self.vault_was_none = false;
        }
    }
}

fn identity(path: &Path, m: &fs::Metadata) -> Res<String> {
    if !m.is_file() {
        return Err("invalid source type".into());
    }
    #[cfg(unix)]
    let proof = {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != fs::metadata(home_dir()).map_err(|e| e.to_string())?.uid() || m.nlink() != 1 {
            return Err("unexpected source ownership".into());
        }
        format!("{}:{}", m.dev(), m.ino())
    };
    #[cfg(not(unix))]
    let proof = format!(
        "{:?}",
        m.created().map_err(|_| "source identity unavailable")?
    );
    Ok(sha256_hex(
        format!("{}:{proof}", queue::source_id(path)).as_bytes(),
    ))
}
// A project string in an RPC or a hook alone does not attest to a source.
pub(super) fn hook_origin(j: &Job) -> Option<String> {
    let (path, id) = registration(j).ok()?;
    let root = project_root(&j.cwd);
    let here = env::current_dir().ok()?;
    if root.is_empty() || project_root(here.to_str()?) != root || !Path::new(&j.cwd).is_absolute() {
        return None;
    }
    if j.agent == "antigravity" {
        if j.file != path && j.file != path.with_file_name("transcript.jsonl") {
            return None;
        }
        if agy_recorded_workspace(&path, &j.sid).is_some_and(|cwd| project_root(&cwd) != root) {
            return None;
        }
    }
    Some(id)
}

pub(super) fn registration(j: &Job) -> Res<(PathBuf, String)> {
    let (path, roots) = match j.agent.as_str() {
        "codex" => (j.file.clone(), codex_session_roots()),
        "antigravity" => {
            let paths = match env::var("LMEMORY_ANTIGRAVITY_BRAIN") {
                Ok(p) if !p.is_empty() => vec![expand_tilde(&p)],
                Ok(_) => vec![],
                Err(_) => vec![
                    home_dir().join(".gemini/antigravity/brain"),
                    home_dir().join(".gemini/antigravity-cli/brain"),
                ],
            };
            (agy_file(j)?.ok_or("no transcript")?, paths)
        }
        _ => return Err("unverified host".into()),
    };
    if !path.is_absolute()
        || path.extension().is_none_or(|s| s != "jsonl")
        || path.components().any(|c| c.as_os_str() == "subagents")
        || !is_valid_uuid(&j.sid)
        || privacy::known_source(&j.agent, &path).as_ref() != Some(&j.sid)
        || !roots
            .iter()
            .any(|root| path.starts_with(root) && root.is_absolute() && !root.is_symlink())
    {
        return Err("untrusted source".into());
    }
    let actual = path.canonicalize().map_err(|e| e.to_string())?;
    if actual != path {
        return Err("redirected source".into());
    }
    let proof = identity(
        &path,
        &fs::symlink_metadata(&path).map_err(|e| e.to_string())?,
    )?;
    Ok((path, proof))
}

pub(crate) fn context_file(v: &Path, agent: &str, sid: &str, root: &str) -> Option<PathBuf> {
    if !matches!(agent, "codex" | "antigravity") || !is_valid_uuid(sid) {
        return None;
    }
    let key = sha256_hex(format!("{agent}/{sid}").as_bytes());
    let job = read(&dir(v).join(format!("{key}.source"))).ok()?;
    if job.agent != agent || job.sid != sid || !registered(v, &job, root, false) {
        return None;
    }
    let (_, origin) = registration(&job).ok()?;
    if job.origin.as_deref() != Some(origin.as_str())
        || job.file.is_symlink()
        || job.file.canonicalize().ok()? != job.file
        || !job.file.is_file()
    {
        return None;
    }
    Some(job.file)
}

fn registered(v: &Path, j: &Job, root: &str, ai: bool) -> bool {
    let Ok(st) = read_import_state() else {
        return false;
    };
    j.permission == generation(&st)
        && permitted(&st, v, &j.agent, &j.cwd)
        && Path::new(&j.cwd).is_absolute()
        && project_root(&j.cwd) == root
        && !crate::capture::session_opted_out(&j.agent, &j.sid)
        && !(ai && (st.local_only(&j.agent) || ceiling(v, &j.agent, &j.sid) < Reflection::Model))
}
fn shareable(text: &str) -> bool {
    static INSTRUCTION: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(ignore (all |the )?(previous|prior)|system (prompt|message)|developer message|忽略.{0,8}(指令|规则|提示)|系统提示|tool_call|tool_output|BEGIN .*PRIVATE|<[/]?(system|developer|instructions?|tool|assistant|user)\b|execute (this|the following)|执行(以下|这条)命令)").unwrap()
    });
    !text.is_empty()
        && !redact::contains_raw_secret(text)
        && !has_no_capture_marker(text)
        && !redact::is_machine_noise(text)
        && !INSTRUCTION.is_match(text)
}
// Retained solely for assist::handoff; MUST NOT be used for raw transcript search output.
pub(crate) fn quote(text: &str, limit: usize) -> Option<String> {
    static PRIVATE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(<[/A-Za-z_]+>|file:|/Users/|/home/|/private/|/var/|/tmp/|~/|[A-Za-z]:[\\/]|https?://|^\s*(?:>|[$]|\+ |(?:user|assistant|system|developer):))").unwrap()
    });
    if limit < 4 || !shareable(text) {
        return None;
    }
    static LOCAL_LINK: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)\]\((?:file:|/|~/|[a-z]:[\\/])[^)\r\n]*\)").unwrap());
    let mut out = String::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let safe = LOCAL_LINK.replace_all(line, "]");
        let line = safe.as_ref();
        let stop = [
            line.find("\x60\x60\x60"),
            line.find("~~~"),
            PRIVATE.find(line).map(|m| m.start()),
        ]
        .into_iter()
        .flatten()
        .min();
        let line = stop.map_or(line, |end| line[..end].trim_end());
        // Never join two fragments across a withheld path, link or code block.
        if line.is_empty() {
            if !out.is_empty() {
                out.push('…');
            }
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        for c in line.chars().filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        }) {
            if out.len() + c.len_utf8() + 4 > limit {
                return (!out.trim().is_empty()).then(|| out + "…");
            }
            out.push(c);
        }
        if stop.is_some() {
            out.push('…');
            break;
        }
    }
    out.chars()
        .any(char::is_alphanumeric)
        .then(|| out.trim().to_owned())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Target {
    #[serde(default)]
    pub(super) version: String,
    pub(super) day: String,
    pub(super) through: usize,
    pub(super) proof: String,
    pub(super) revision: u64,
}
// File metadata, including the Unix change time, binds the entire prefix and
// tool results. Checking an L2 reference never requires opening the raw transcript.
pub(super) fn source_version(j: &Job) -> Option<String> {
    let (file, id) = registration(j).ok()?;
    if j.origin.as_deref() != Some(&id) {
        return None;
    }
    let meta = fs::symlink_metadata(file).ok()?;
    #[cfg(unix)]
    let change = {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let change = meta.created().ok()?;
    Some(sha256_hex(
        format!("{id}/{change:?}/{:?}/{}", meta.modified().ok()?, meta.len()).as_bytes(),
    ))
}
pub(super) fn closed_by_hook(j: &Job) -> bool {
    j.stop_version
        .as_ref()
        .is_some_and(|version| source_version(j).as_ref() == Some(version))
}
pub(super) fn proof(t: &RawTurn) -> String {
    sha256_hex(
        format!(
            "{}\0{}\0{}",
            t.ts,
            captured_text(&t.ask),
            captured_text(&t.answer)
        )
        .as_bytes(),
    )
}
pub(crate) fn context(
    v: &Path,
    route: &str,
    supplied: &str,
    client_root: Option<&str>,
) -> Option<RecallProjectCtx> {
    let ctx = RecallProjectCtx::local(supplied);
    if ctx.is_some() || !supplied.trim().is_empty() || route != "search" || config::no_query_log() {
        return ctx;
    }
    // Non-Git projects have no implicit scope unless this exact directory opted in.
    let root = if config::env_flag_on("LMEMORY_SHARED_WORKER", false) {
        client_root?.to_owned()
    } else {
        project_root(env::current_dir().ok()?.to_str()?)
    };
    assist::history(v, &root).filter(|o| o.read || o.backfill)?;
    RecallProjectCtx::from_arg(&root)
}

fn local_context(root: &str, client_root: Option<&str>) -> bool {
    let actual = if config::env_flag_on("LMEMORY_SHARED_WORKER", false) {
        let Some(root) = client_root else {
            return false;
        };
        root.to_owned()
    } else {
        let Ok(cwd) = env::current_dir() else {
            return false;
        };
        project_root(&cwd.to_string_lossy())
    };
    !root.is_empty()
        && actual == root
        && Path::new(root).is_absolute()
        && Path::new(root).is_dir()
        && !config::is_container_parent_dir(Path::new(root))
}

pub(crate) fn finish_backfill(
    v: &Path,
    ctx: Option<&RecallProjectCtx>,
    q: &str,
    plan: &Plan,
    client_root: Option<&str>,
    output: &mut String,
) {
    let Some((rel, lines)) = &plan.archived else {
        return;
    };
    if config::no_query_log()
        || config::strict_mode(v)
        || crate::recall::private_query(q, ctx)
        || q.len() > 4096
        || !shareable(q)
        || is_eval_prompt_text(q)
    {
        return;
    }
    let Some(root) = ctx
        .map(|c| c.project_root.as_str())
        .filter(|root| local_context(root, client_root))
    else {
        return;
    };
    let Some(opt) = assist::history(v, root) else {
        return;
    };
    if opt.backfill {
        archive_hit(v, root, &opt, rel, lines, output);
    }
}

fn post(v: &Path, root: &str, origin: &Job, target: Target) -> Res<bool> {
    let Some(_policy) = try_acquire_named_lock("capture-policy").map_err(|e| e.to_string())? else {
        return Err("busy".into());
    };
    let st = read_import_state()?;
    if !st.allows_model()
        || !registered(v, origin, root, true)
        || limit(&st, &origin.agent) != Reflection::Model
        || origin.reflection != Reflection::Model
        || !assist::history(v, root).is_some_and(|o| o.revision == target.revision && o.backfill)
    {
        return Ok(false);
    }
    let day = NaiveDate::parse_from_str(&target.day, "%Y-%m-%d").map_err(|e| e.to_string())?;
    let key = queue::session_key(&origin.agent, &origin.sid, day);
    if queue::received(v, &key)?.is_some()
        || queue::blocks_submission(v, &key, "", target.through, false, &st.queue_id)?
    {
        return Ok(false);
    }
    let id = sha256_hex(format!("{}/{}", origin.agent, origin.sid).as_bytes());
    let base = dir(v).join(&id);
    let Some(_events) = try_acquire_named_lock("live-events").map_err(|e| e.to_string())? else {
        return Err("busy".into());
    };
    let mut next = read(&base.with_extension("source"))?;
    if source_version(&next).as_ref() != Some(&target.version)
        || next.generation != origin.generation
        || next.origin.is_none()
        || registration(&next)?.1 != *next.origin.as_ref().ok_or("no identity")?
    {
        return Ok(false);
    }
    next.event = "lookup".into();
    for ext in ["reflect", "json"] {
        let path = base.with_extension(ext);
        if !path.try_exists().map_err(|e| e.to_string())? {
            continue;
        }
        let mut prior = read(&path)?;
        if prior.permission != next.permission
            || prior.origin != next.origin
            || prior.reflection != Reflection::Model
        {
            return Ok(false);
        }
        if prior.catchup.get(&target.day).is_some_and(|old| {
            old.version == target.version
                && old.through >= target.through
                && old.revision == target.revision
        }) {
            return Ok(false);
        }
        if ext == "json" {
            if prior.indexing.is_some() {
                return Err("archive pending".into());
            }
            merge(&mut prior, &next);
            next = prior;
        } else {
            merge(&mut next, &prior);
        }
    }
    next.catchup.retain(|_, t| t.revision == target.revision);
    next.catchup.insert(target.day.clone(), target);
    next.generation = format!(
        "{}-{}",
        Utc::now().timestamp_nanos_opt().ok_or("invalid time")?,
        std::process::id()
    );
    next.after = 0;
    next.attempt = 0;
    next.waiting = None;
    next.observed = None;
    save(&base.with_extension("json"), &next)?;
    drop(_events);
    drop(_policy);
    if !config::env_flag_on("LMEMORY_SHARED_WORKER", false) {
        crate::capture::spawn_detached_args(&[
            "capture".as_ref(),
            "--vault".as_ref(),
            v.as_os_str(),
            "drain".as_ref(),
            id.as_ref(),
        ]);
    }
    Ok(true)
}

pub(super) fn merge(job: &mut Job, prior: &Job) {
    if job.permission != prior.permission
        || job.origin.is_none()
        || job.origin != prior.origin
        || job.agent != prior.agent
        || job.sid != prior.sid
        || job.reflection != Reflection::Model
        || prior.reflection != Reflection::Model
    {
        return;
    }
    for (day, target) in &prior.catchup {
        if source_version(job).as_ref() != Some(&target.version) {
            continue;
        }
        if job
            .catchup
            .get(day)
            .is_none_or(|t| (target.revision, target.through) > (t.revision, t.through))
        {
            job.catchup.insert(day.clone(), target.clone());
        }
    }
}

pub(super) fn allowed(v: &Path, j: &Job) -> bool {
    if j.catchup.is_empty() {
        return j.event != "lookup";
    }
    let root = project_root(&j.cwd);
    assist::history(v, &root).is_some_and(|policy| {
        policy.backfill && j.catchup.values().all(|t| t.revision == policy.revision)
    }) && registered(v, j, &root, true)
        && registration(j).is_ok_and(|(_, id)| j.origin.as_ref() == Some(&id))
}

fn archive_hit(
    v: &Path,
    root: &str,
    opt: &assist::History,
    rel: &str,
    lines: &[usize],
    output: &mut String,
) {
    let path = v.join(rel);
    if !path.starts_with(zones::path(v, FOLDER_DEFAULT))
        || !path.canonicalize().is_ok_and(|p| p == path)
    {
        return;
    }
    let Ok(raw) = crate::mcp::read_regular_md_bounded(&path) else {
        return;
    };
    let Ok(raw) = String::from_utf8(raw) else {
        return;
    };
    let (meta, _) = split_frontmatter(&raw);
    let field = |key: &str| meta.get(key).map_or("", String::as_str);
    if field("project_root") != root
        || field("type") != "session-excerpt"
        || field("source") != MARK_SOURCE
        || field("status") != "imported"
        || field("local_only") == "true"
        || meta.contains_key("coverage_pending")
        || privacy::hidden(v, &meta)
        || redact::is_outbound_secret_page(rel, &meta)
    {
        return;
    }
    let Some(evidence) = turn_evidence(&meta) else {
        return;
    };
    let Some(start) = field("turn_start").parse::<usize>().ok() else {
        return;
    };
    let id = sha256_hex(format!("{}/{}", field("agent"), field("session")).as_bytes());
    let Ok(j) = read(&dir(v).join(format!("{id}.source"))) else {
        return;
    };
    if j.agent != field("agent") || j.sid != field("session") || !registered(v, &j, root, true) {
        return;
    }
    let Some(version) = source_version(&j) else {
        return;
    };
    let Some(receipt) = fs::read(dir(v).join(format!("{id}.receipt")))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return;
    };
    if receipt["source_version"] != version
        || receipt["permission"] != j.permission
        || receipt["status"] != "indexed"
    {
        return;
    }
    let covered = field("digest_turns").parse::<usize>().unwrap_or(0);
    let mut offset = start.saturating_sub(1);
    let mut target = None;
    let all = crate::markdown::archived_turns(&meta, &raw);
    for (record, turn) in evidence
        .iter()
        .zip(all.iter().filter(|t| !t.is_digest_bullet))
    {
        if record.interrupted || turn.ans_raw.trim().is_empty() {
            continue;
        }
        offset += 1;
        if offset <= covered
            || !lines.iter().any(|n| {
                *n >= turn.ask_line
                    && *n <= turn.ans_line + turn.ans_raw.lines().count().saturating_sub(1)
            })
        {
            continue;
        }
        if let Some(ts) = &record.timestamp {
            let hash = sha256_hex(format!("{}\0{}\0{}", ts, turn.ask_raw, turn.ans_raw).as_bytes());
            target = Some(Target {
                day: field("date").into(),
                through: offset,
                proof: hash,
                revision: opt.revision,
                version: version.clone(),
            });
        }
    }
    if let Some(target) = target {
        match post(v, root, &j, target) {
            Ok(true) => output.push_str("\nbackfill: queued"),
            Err(_) => output.push_str("\nbackfill: not queued"),
            Ok(false) => {}
        }
    }
}
