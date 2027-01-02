//! A legacy marker denies access. Only a scoped, durable user instruction authorizes removal.
use super::*;
use crate::capture::{opt_out_fallback, opt_out_path, session_opt_out_status};
use crate::config::{self, sha256_hex, vault_state_dir};
type Res<T> = Result<T, String>;

// Concurrent local publishers may read a grant. Changes to permission and the
// transport handoff are exclusive on exactly the same OS lock.
pub(super) fn policy_reader() -> Res<config::FileGuard> {
    config::shared_lock("capture-policy").map_err(|e| e.to_string())
}
pub(crate) fn policy_lock() -> Res<config::FileGuard> {
    acquire_named_lock("capture-policy").map_err(|e| e.to_string())
}

pub(crate) fn may_read(v: &Path, agent: &str, sid: &str, cwd: &str) -> bool {
    !sid.is_empty()
        && !capture_disabled_by_env()
        && !is_eval_or_temp_cwd(cwd)
        && read_import_state().is_ok_and(|s| {
            s.consent
                && s.applies_to(v)
                && s.includes(agent)
                && !matches_exclusion(cwd, &s.exclude_roots)
        })
        && session_opt_out_status(agent, sid) == Ok(false)
}

pub(super) fn known_source(agent: &str, path: &Path) -> Option<String> {
    let sid = match agent {
        "codex" => short_sid_tag(
            agent,
            path.file_name()?
                .to_str()?
                .trim_end_matches(".zst")
                .trim_end_matches(".jsonl"),
        ),
        "antigravity" => path.ancestors().nth(3)?.file_name()?.to_str()?.to_owned(),
        "claude-code" | "cursor" => path.file_stem()?.to_str()?.to_owned(),
        _ => return None,
    };
    (!sid.is_empty()).then_some(sid)
}
pub(super) fn blocked_source(agent: &str, path: &Path) -> Res<bool> {
    if let Some(sid) = known_source(agent, path) {
        session_opt_out_status(agent, &sid)
    } else {
        Ok(false)
    }
}

/// Keep manually authored pages intact. Managed rules retain their source link
/// after removal and are invisible while that evidence is unavailable.
pub(crate) fn hidden_page(v: &Path, meta: &BTreeMap<String, String>, raw: &str) -> bool {
    hidden_page_reason(v, meta, raw).is_some()
}

fn norm_abs_root(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let p = expand_tilde(s);
    if !p.is_absolute() {
        return None;
    }
    if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return fs::canonicalize(&p).ok();
    }
    let p: PathBuf = p.components().collect();
    if let Ok(canon) = fs::canonicalize(&p) {
        return Some(canon);
    }
    let mut cur = p.as_path();
    let mut tail = Vec::new();
    while !cur.exists() {
        match fs::symlink_metadata(cur) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
        let name = cur.file_name()?;
        tail.push(name.to_os_string());
        cur = cur.parent()?;
    }
    let mut base = fs::canonicalize(cur).ok()?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Some(base)
}

fn roots_overlap(rule_root: &str, cand_root: &str) -> Option<bool> {
    let ra = norm_abs_root(rule_root)?;
    let ca = norm_abs_root(cand_root)?;
    if ra.starts_with(&ca) || ca.starts_with(&ra) {
        return Some(true);
    }
    let rp = norm_abs_root(&project_root(rule_root))?;
    let cp = norm_abs_root(&project_root(cand_root))?;
    if rp.starts_with(&cp) || cp.starts_with(&rp) {
        return Some(true);
    }
    let r_dec = crate::ops::decode_percent_lossless(rule_root);
    let c_dec = crate::ops::decode_percent_lossless(cand_root);
    if r_dec != rule_root || c_dec != cand_root {
        let rd = norm_abs_root(&r_dec)?;
        let cd = norm_abs_root(&c_dec)?;
        if rd.starts_with(&cd) || cd.starts_with(&rd) {
            return Some(true);
        }
    }
    Some(false)
}

fn correction_candidate_blocked(v: &Path, rule_meta: &BTreeMap<String, String>, source_body: &str) -> bool {
    let import_st = match state_dir().join("import.json").try_exists() {
        Ok(false) => None,
        Ok(true) => match read_import_state() {
            Ok(s) if s.applies_to(v) => Some(s),
            Ok(_) => None,
            Err(_) => return true,
        },
        Err(_) => return true,
    };
    let rule_root = rule_meta.get("project_root").map(|s| s.trim()).unwrap_or("");
    if !rule_root.is_empty() && norm_abs_root(rule_root).is_none() {
        return true;
    }
    if let Some(ref s) = import_st {
        if (!s.is_exclusion_only() && !s.consent)
            || (!rule_root.is_empty() && matches_exclusion(rule_root, &s.exclude_roots))
        {
            return true;
        }
    }
    for line in source_body.lines() {
        let Some(js) = line.trim().strip_prefix("- lmemory-candidate ") else { continue; };
        let Some(Ok(obj)) = serde_json::Deserializer::from_str(js).into_iter::<Value>().next() else { return true; };
        if !obj.is_object() { return true; }
        let cand_root = obj.get("project_root").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let agent_raw = obj.get("agent").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let sid = obj.get("session").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if agent_raw.is_empty() || sid.is_empty() || norm_abs_root(cand_root).is_none() {
            return true;
        }
        let same_proj = if rule_root.is_empty() {
            true
        } else {
            match roots_overlap(rule_root, cand_root) {
                Some(b) => b,
                None => return true,
            }
        };
        if !same_proj { continue; }
        let agent = canonical_agent(agent_raw);
        if let Some(ref s) = import_st {
            if (!s.is_exclusion_only() && !s.includes(agent))
                || matches_exclusion(cand_root, &s.exclude_roots)
            {
                return true;
            }
        }
        if session_opt_out_status(agent, sid) != Ok(false)
            || (agent != agent_raw && session_opt_out_status(agent_raw, sid) != Ok(false))
        {
            return true;
        }
    }
    false
}

pub(crate) fn hidden_page_reason(v: &Path, meta: &BTreeMap<String, String>, raw: &str) -> Option<&'static str> {
    if hidden(v, meta) {
        return Some("opted_out_or_secret");
    }
    let get = |k: &str| meta.get(k).map_or("", String::as_str);
    if get("type") != "guardrail"
        || !matches!(
            get("source"),
            "lmemory-session-reflect" | "lmemory-distill" | "lmemory-guardrails-extract"
        )
    {
        return None;
    }
    let target = meta.get("source_ref").map(String::as_str).unwrap_or(raw);
    let mut cited = false;
    let today = crate::ops::effective_today().to_string();
    for name in crate::markdown::extract_wikilinks(target) {
        let rel = if name.ends_with(".md") {
            name
        } else {
            format!("{name}.md")
        };
        if !zones::canon(v, &rel).starts_with("05 时间日志/会话摘录/") {
            continue;
        }
        cited = true;
        let Ok((path, _, _)) = crate::mcp::resolve_safe_vault_md(v, &rel) else {
            return Some("missing_or_unreadable");
        };
        let Ok(bytes) = crate::mcp::read_regular_md_bounded(&path) else {
            return Some("missing_or_unreadable");
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Some("missing_or_unreadable");
        };
        let (source, sbody) = split_frontmatter(text);
        let stype = source.get("type").map(String::as_str).unwrap_or("");
        let sstatus = source.get("status").map(String::as_str).unwrap_or("");
        if crate::redact::is_outbound_secret_page(&rel, &source) || hidden(v, &source) {
            return Some("opted_out_or_secret");
        }
        if !crate::markdown::in_force(&source, &today) {
            return Some("inactive_source");
        }
        if stype == "correction-candidates" {
            if get("source") == "lmemory-guardrails-extract"
                && source.get("source").map(String::as_str) == Some("lmemory-hook")
                && !source.contains_key("coverage_pending")
                && matches!(sstatus, "provisional" | "active" | "imported")
            {
                if correction_candidate_blocked(v, meta, sbody) {
                    return Some("opted_out_or_secret");
                }
                continue;
            }
            return Some("invalid_source_type");
        }
        if stype != "session-excerpt" || sstatus != "imported" {
            return Some("invalid_source_type");
        }
        if let Ok(n) = get("evidence_turn").parse::<usize>() {
            if let Some(proofs) = turn_evidence(&source) {
                if n.checked_sub(1)
                    .and_then(|i| proofs.get(i))
                    .is_none_or(|t| t.interrupted)
                {
                    return Some("restricted_excerpt");
                }
            } else if source.contains_key("turn_evidence") {
                return Some("restricted_excerpt");
            }
        } else if crate::markdown::restricted_excerpt(&source) {
            return Some("restricted_excerpt");
        }
    }
    if !cited
        && meta.contains_key("evidence_turn")
        && matches!(get("source"), "lmemory-session-reflect" | "lmemory-distill")
    {
        Some("missing_or_unreadable")
    } else {
        None
    }
}

pub(crate) fn hidden(v: &Path, meta: &BTreeMap<String, String>) -> bool {
    let get = |k: &str| meta.get(k).map_or("", String::as_str);
    let (agent, sid) = (get("agent"), get("session"));
    if sid.is_empty() {
        return false;
    }
    if session_opt_out_status(agent, sid) != Ok(false) {
        return true;
    }
    if get("type") != "session-excerpt" {
        return false;
    }
    // Old standalone Markdown folders may never have had an import configuration.
    match state_dir().join("import.json").try_exists() {
        Ok(false) => false,
        Ok(true) => read_import_state().map_or(true, |s| {
            if s.is_exclusion_only() {
                matches_exclusion(get("project_root"), &s.exclude_roots)
            } else {
                s.applies_to(v)
                    && (!s.consent
                        || !s.includes(agent)
                        || matches_exclusion(get("project_root"), &s.exclude_roots))
            }
        }),
        Err(_) => true,
    }
}

#[derive(Serialize, Deserialize)]
struct Purge {
    purge_version: u8,
    vault: String,
    agent: String,
    sid: String,
    project: String,
    source: String,
    before_ns: i64,
    complete: bool,
    targets: Option<BTreeMap<String, String>>,
}
fn marker(p: &Path) -> Res<Option<Purge>> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() && m.len() == 0 => Ok(None),
        Ok(m) if m.is_file() && m.len() <= 4 * 1024 * 1024 => {
            let bytes = fs::read(p).map_err(|e| e.to_string())?;
            if !bytes.starts_with(b"{\"purge_version\":") {
                return Ok(None);
            }
            let job: Purge =
                serde_json::from_slice(&bytes).map_err(|_| "invalid pending removal")?;
            if job.purge_version != 1 {
                return Err("unsupported removal receipt".into());
            }
            let primary = opt_out_path(&job.agent, &job.sid)?;
            if p != primary && p != opt_out_fallback(&primary) {
                return Err("removal marker identity mismatch".into());
            }
            Ok(Some(job))
        }
        Ok(_) => Err("invalid opt-out path".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
fn scope(v: &Path) -> String {
    sha256_hex(
        v.canonicalize()
            .unwrap_or_else(|_| v.to_owned())
            .as_os_str()
            .as_encoded_bytes(),
    )
}

pub(crate) fn request(v: &Path, agent: &str, sid: &str, cwd: &str, why: &str) -> Res<PathBuf> {
    request_before(
        v,
        agent,
        sid,
        cwd,
        why,
        Utc::now()
            .timestamp_nanos_opt()
            .ok_or("clock unavailable")?,
    )
}

fn request_before(
    v: &Path,
    agent: &str,
    sid: &str,
    cwd: &str,
    why: &str,
    before_ns: i64,
) -> Res<PathBuf> {
    let _policy = policy_lock()?;
    let agent = canonical_agent(agent);
    let path = opt_out_path(agent, sid)?;
    let alt = opt_out_fallback(&path);
    for p in [&path, &alt] {
        if let Some(job) = marker(p)? {
            if job.vault != scope(v) || job.agent != agent || job.sid != sid {
                return Err("opt-out identity conflict".into());
            }
            return Ok(p.to_owned());
        }
    }
    let job = Purge {
        purge_version: 1,
        vault: scope(v),
        agent: agent.into(),
        sid: sid.into(),
        project: if cwd.is_empty() {
            String::new()
        } else {
            sha256_hex(project_root(cwd).as_bytes())
        },
        source: why.into(),
        before_ns,
        complete: false,
        targets: None,
    };
    let body = serde_json::to_vec(&job).map_err(|e| e.to_string())?;
    match write_verified(&path, &body) {
        Ok(()) => Ok(path),
        Err(e) if !path.try_exists().map_err(|err| err.to_string())? => {
            write_verified(&alt, &body).map_err(|e2| format!("opt-out not durable: {e}; {e2}"))?;
            Ok(alt)
        }
        Err(e) => Err(e),
    }
}

fn matching(v: &Path, job: &Purge) -> Res<Vec<(PathBuf, String, String)>> {
    let dir = zones::path(v, FOLDER_DEFAULT);
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(vec![]);
    }
    let canon = |p: &Path| p.canonicalize().map_err(|e| e.to_string());
    if dir.is_symlink() || !canon(&dir)?.starts_with(canon(v)?) {
        return Err("unsafe excerpt folder".into());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        if !p.extension().is_some_and(|s| s == "md")
            || !entry.file_type().map_err(|e| e.to_string())?.is_file()
        {
            continue;
        }
        let raw = match fs::read_to_string(&p) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        if !raw.contains(&job.sid) {
            continue;
        }
        let (meta, _) = split_frontmatter(&raw);
        let field = |key: &str| meta.get(key).map_or("", String::as_str);
        if !matches!(field("source"), MARK_SOURCE | "krouter-import")
            || field("type") != "session-excerpt"
            || canonical_agent(field("agent")) != job.agent
            || field("session") != job.sid
        {
            continue;
        }
        let date = field("date");
        let root = field("project_root");
        if NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err()
            || !root.is_empty()
                && !job.project.is_empty()
                && sha256_hex(project_root(root).as_bytes()) != job.project
        {
            return Err("managed excerpt scope changed; kept blocked".into());
        }
        let ns = entry
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        if ns > job.before_ns as u128 {
            return Err("newer excerpt found after opt-out; kept blocked".into());
        }
        let id = sha256_hex(format!("{}\0{}\0{}", p.to_string_lossy(), date, root).as_bytes());
        found.push((p, id, sha256_hex(raw.as_bytes())));
    }
    Ok(found)
}

pub(super) fn resume(v: &Path, path: &Path) -> Res<usize> {
    let id = sha256_hex(path.as_os_str().as_encoded_bytes());
    let Some(_guard) =
        config::try_acquire_named_lock(&format!("purge-{id}")).map_err(|e| e.to_string())?
    else {
        return Ok(0);
    };
    let Some(mut job) = marker(path)? else {
        return Ok(0);
    };
    if job.complete || job.vault != scope(v) {
        return Ok(0);
    }
    let rows = matching(v, &job)?;
    let save = |value: &Purge| {
        write_verified(path, &serde_json::to_vec(value).map_err(|e| e.to_string())?)
    };
    if job.targets.is_none() {
        job.targets = Some(
            rows.iter()
                .map(|(_, key, digest)| (key.clone(), digest.clone()))
                .collect(),
        );
        save(&job)?;
    }
    // Only a recorded path identity and content digest can authorize cleanup.
    // Finish interrupted renames before enumerating the remaining original pages.
    let stage =
        |key: &str| zones::path(v, FOLDER_DEFAULT).join(format!(".lmemory-purge-{id}-{key}"));
    let targets = job.targets.as_ref().ok_or("missing purge list")?;
    for (key, digest) in targets {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid purge identity".into());
        }
        let tomb = stage(key);
        match fs::symlink_metadata(&tomb) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m)
                if m.is_file()
                    && sha256_hex(&fs::read(&tomb).map_err(|e| e.to_string())?) == *digest =>
            {
                fs::remove_file(&tomb).map_err(|e| e.to_string())?;
            }
            _ => return Err("staged excerpt changed; removal remains pending".into()),
        }
    }
    for (p, key, digest) in &rows {
        if targets.get(key) != Some(digest) {
            return Err("excerpt changed during removal".into());
        }
        match config::remove_to_stage(p, digest, &stage(key)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !p.exists() => {}
            Err(e) => return Err(e.to_string()),
            Ok(()) => {}
        }
    }
    let live = vault_state_dir(v).join("live");
    let key = sha256_hex(format!("{}/{}", job.agent, job.sid).as_bytes());
    {
        let _events = acquire_named_lock("live-events").map_err(|e| e.to_string())?;
        for ext in [
            "source",
            "json",
            "reflect",
            "candidate",
            "review",
            "receipt",
            "reflected",
        ] {
            let p = live.join(format!("{key}.{ext}"));
            if p.is_symlink() {
                return Err("linked live entry".into());
            }
            if p.try_exists().map_err(|e| e.to_string())? {
                if ext == "reflected" || ext == "receipt" {
                    let value: Value =
                        serde_json::from_slice(&fs::read(&p).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())?;
                    if matches!(
                        value["status"].as_str(),
                        Some("received" | "unknown" | "running")
                    ) {
                        continue;
                    }
                }
                fs::remove_file(p).map_err(|e| e.to_string())?;
            }
        }
    }
    if targets.keys().any(|k|!matches!(fs::symlink_metadata(stage(k)),Err(e) if e.kind()==std::io::ErrorKind::NotFound))
        || !matching(v, &job)?.is_empty() {
        return Err("remaining objects after removal".into());
    }
    let db = crate::index::cache_path(v);
    if db.try_exists().map_err(|e| e.to_string())? {
        let mut con = crate::index::connect(&db).map_err(|e| e.to_string())?;
        crate::index::refresh_with_embed(v, &mut con, false, false).map_err(|e| e.to_string())?;
        let left: bool = con
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM docs_meta WHERE session_id=?1)",
                [&job.sid],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if left {
            return Err("opt-out not fully indexed".into());
        }
    }
    crate::ops::retract_guardrails(v)?;
    job.complete = true;
    save(&job)?;
    Ok(rows.len())
}

// Old exclude_roots and boolean markers have no deletion authority. Only an
// explicitly recorded new request may enumerate managed pages without raw logs.
pub(super) fn mark_projects(v: &Path, st: &mut ImportState, roots: &[String]) -> Res<()> {
    let at = Utc::now()
        .timestamp_nanos_opt()
        .ok_or("clock unavailable")?;
    let requests = st
        .extra
        .entry("vault_removals_v1".into())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("invalid vault removal map")?
        .entry(scope(v))
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("invalid removal record")?;
    for root in roots {
        requests.insert(sha256_hex(root.as_bytes()), Value::from(at));
    }
    Ok(())
}

pub(super) fn register_projects(v: &Path, st: &ImportState) -> Res<usize> {
    // An earlier, unscoped exclusion carries no authority to delete in any vault.
    let Some(values) = st
        .extra
        .get("vault_removals_v1")
        .and_then(|scopes| scopes.get(scope(v)))
    else {
        return Ok(0);
    };
    if !st.applies_to(v) {
        return Ok(0);
    }
    let requests = values.as_object().ok_or("invalid removal record")?;
    let roots = st
        .exclude_roots
        .iter()
        .filter_map(|root| {
            requests
                .get(&sha256_hex(root.as_bytes()))?
                .as_i64()
                .map(|ns| (root, ns))
        })
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return Ok(0);
    }
    let ack = vault_state_dir(v).join("project-removals");
    let signature = sha256_hex(&serde_json::to_vec(&roots).map_err(|e| e.to_string())?);
    if ack.is_symlink() {
        return Err("unsafe removal checkpoint".into());
    }
    if fs::read(&ack).is_ok_and(|b| b == signature.as_bytes()) {
        return Ok(0);
    }
    let folder = zones::path(v, FOLDER_DEFAULT);
    let mut pending = BTreeMap::new();
    if folder.try_exists().map_err(|e| e.to_string())? {
        if folder.is_symlink()
            || !folder
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(v.canonicalize().map_err(|e| e.to_string())?)
        {
            return Err("unsafe excerpt directory".into());
        }
        for entry in fs::read_dir(&folder).map_err(|e| e.to_string())? {
            let file = entry.map_err(|e| e.to_string())?;
            if file.path().extension().is_none_or(|e| e != "md")
                || !file.file_type().map_err(|e| e.to_string())?.is_file()
            {
                continue;
            }
            let text = fs::read_to_string(file.path()).map_err(|e| e.to_string())?;
            let (meta, _) = split_frontmatter(&text);
            let field = |key: &str| meta.get(key).map_or("", String::as_str);
            if !matches!(field("source"), MARK_SOURCE | "krouter-import")
                || field("type") != "session-excerpt"
            {
                continue;
            }
            let (agent, sid, cwd) = (
                canonical_agent(field("agent")),
                field("session"),
                field("project_root"),
            );
            if sid.is_empty() || agent.is_empty() || !Path::new(cwd).is_absolute() {
                continue;
            }
            let Some(cutoff) = roots
                .iter()
                .filter(|(root, _)| matches_exclusion(cwd, std::slice::from_ref(*root)))
                .map(|(_, ns)| *ns)
                .max()
            else {
                continue;
            };
            pending
                .entry((agent.to_owned(), sid.to_owned()))
                .or_insert((cwd.to_owned(), cutoff));
        }
    }
    for ((agent, sid), (cwd, cutoff)) in &pending {
        request_before(v, agent, sid, cwd, "exclude_root", *cutoff)?;
    }
    write_verified(&ack, signature.as_bytes())?;
    Ok(pending.len())
}

pub(super) fn recover(v: &Path) -> Res<(usize, usize)> {
    let (mut failures, mut removed) = (0, 0);
    if let Ok(state) = read_import_state() {
        if let Err(e) = register_projects(v, &state) {
            failures += 1;
            eprintln!("lmemory: pending project removal: {e}");
        }
    }
    for dir in [state_dir().join("recalled"), state_dir()] {
        let files = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        for entry in files {
            let path = entry.map_err(|e| e.to_string())?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.ends_with(".last.nocapture") || name.starts_with("nocapture-") {
                if let Err(e) = marker(&path).and_then(|pending| {
                    if pending.is_some_and(|p| !p.complete && p.vault == scope(v)) {
                        removed += resume(v, &path)?;
                    }
                    Ok(())
                }) {
                    failures += 1;
                    eprintln!("lmemory: session still blocked, removal pending: {e}");
                }
            }
        }
    }
    Ok((failures, removed))
}

// Older programs cannot enforce an unfinished deletion or a reserved call.
pub(crate) fn check_rollback(v: &Path) -> Res<()> {
    let local = vault_state_dir(v);
    let unsafe_state =
        "incompatible pending state; keep the verified engine and reconcile before downgrading";
    for dir in [
        state_dir().join("recalled"),
        state_dir(),
        local.join("history-receipts"),
        local.join("live"),
    ] {
        if !dir.try_exists().map_err(|e| e.to_string())? {
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.ends_with(".last.nocapture") || name.starts_with("nocapture-") {
                if marker(&path)?.is_some_and(|m| m.vault == scope(v)) {
                    return Err(unsafe_state.into());
                }
            } else if dir.starts_with(&local)
                && matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("ack" | "json" | "receipt" | "reflected" | "reflect")
                )
            {
                let row: Value =
                    serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                if name.ends_with(".ack")
                    || matches!(
                        row["status"].as_str(),
                        Some("received" | "unknown" | "running" | "needs_review")
                    )
                    || row.get("indexing").is_some()
                    || row.get("catchup").is_some()
                {
                    return Err(unsafe_state.into());
                }
            }
        }
    }
    admission::check_rollback()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_page_allows_valid_correction_candidates_and_fails_closed() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-priv-cc-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(9)));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let state = base.join("state");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(&state).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_NO_CAPTURE", "1");

        // 1) Valid correction-candidates/provisional cited by lmemory-guardrails-extract -> visible.
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-13｜纠正候选.md"),
            "---\ntitle: 纠正候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-13\nsource: lmemory-hook\n---\n\n- 候选\n",
        ).unwrap();
        let g_raw = "---\ntitle: 测试规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-13｜纠正候选]]\n";
        let g_meta = split_frontmatter(g_raw).0;
        assert!(!hidden_page(&vault, &g_meta, g_raw));

        // 2) Archived or secret correction-candidates -> fail-closed hidden with exact reason.
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-14｜纠正候选.md"),
            "---\ntitle: 纠正候选\ntype: correction-candidates\nstatus: archived\ndate: 2026-12-14\nsource: lmemory-hook\n---\n",
        ).unwrap();
        let g_arch = "---\ntitle: 归档来源\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-14｜纠正候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_arch).0, g_arch), Some("inactive_source"));

        // 2b) Active/imported correction-candidates ok; secret: true or non-hook source or opted-out candidate line -> fail-closed hidden.
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-14b｜纠正候选.md"),
            "---\ntitle: 纠正候选\ntype: correction-candidates\nstatus: active\ndate: 2026-12-14\nsource: lmemory-hook\n---\n",
        ).unwrap();
        let g_act = "---\ntitle: 活跃来源\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-14b｜纠正候选]]\n";
        assert!(!hidden_page(&vault, &split_frontmatter(g_act).0, g_act));
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-14c｜机密候选.md"),
            "---\ntitle: 机密候选\ntype: correction-candidates\nstatus: provisional\nsecret: true\ndate: 2026-12-14\nsource: lmemory-hook\n---\n",
        ).unwrap();
        let g_sec = "---\ntitle: 机密规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-14c｜机密候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_sec).0, g_sec), Some("opted_out_or_secret"));

        // 6b) Opted-out session inside a correction-candidates `- lmemory-candidate` line -> fail-closed hidden.
        let cc_opt_sid = "optout-cc-1";
        fs::create_dir_all(state.join("recalled")).unwrap();
        fs::write(crate::capture::opt_out_path("codex", cc_opt_sid).unwrap(), b"").unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-16｜含退订候选.md"),
            format!("---\ntitle: 含退订候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-16\nsource: lmemory-hook\n---\n\n- lmemory-candidate {{\"agent\":\"codex\",\"session\":\"{cc_opt_sid}\",\"project_root\":\"/work/a\"}}\n"),
        ).unwrap();
        let g_cc_opt = "---\ntitle: 退订候选规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: /work/a\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-16｜含退订候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_cc_opt).0, g_cc_opt), Some("opted_out_or_secret"));

        // 6c) Valid candidate JSON with trailing verdict annotation -> allowed; malformed JSON -> fail-closed.
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17｜带判决候选.md"),
            "---\ntitle: 带判决候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate {\"agent\":\"codex\",\"session\":\"clean-cc-1\",\"project_root\":\"/work/b\"} verdict: promoted [[x]]\n",
        ).unwrap();
        let g_cc_ok = "---\ntitle: 带判决规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: /work/b\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17｜带判决候选]]\n";
        assert!(!hidden_page(&vault, &split_frontmatter(g_cc_ok).0, g_cc_ok));
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17b｜损坏候选.md"),
            "---\ntitle: 损坏候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate {not-json\n",
        ).unwrap();
        let g_cc_bad = "---\ntitle: 损坏规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17b｜损坏候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_cc_bad).0, g_cc_bad), Some("opted_out_or_secret"));

        // 6d) Non-object JSON candidate, global rule hitting exclude_roots, and consent: false -> fail-closed hidden.
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17c｜非对象候选.md"),
            "---\ntitle: 非对象候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate 123\n",
        ).unwrap();
        let g_cc_num = "---\ntitle: 非对象规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17c｜非对象候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_cc_num).0, g_cc_num), Some("opted_out_or_secret"));

        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": true, "agents": ["codex"], "exclude_roots": ["/work/excluded"]}).to_string(),
        ).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17d｜排除目录候选.md"),
            "---\ntitle: 排除目录候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate {\"agent\":\"codex\",\"session\":\"s-ex-1\",\"project_root\":\"/work/excluded\"}\n",
        ).unwrap();
        let g_cc_glob_ex = "---\ntitle: 全局排除规则\ntype: guardrail\nstatus: active\nscope: global\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17d｜排除目录候选]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_cc_glob_ex).0, g_cc_glob_ex), Some("opted_out_or_secret"));
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": false, "agents": ["codex"]}).to_string(),
        ).unwrap();
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_cc_ok).0, g_cc_ok), Some("opted_out_or_secret"));

        // 3) Missing link -> fail-closed hidden.
        let g_miss = "---\ntitle: 缺失来源\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/不存在]]\n";
        assert!(hidden_page(&vault, &split_frontmatter(g_miss).0, g_miss));

        // 4) Non-extract source referencing correction-candidates -> fail-closed hidden.
        let g_distill = "---\ntitle: 蒸馏来源\ntype: guardrail\nstatus: active\nsource: lmemory-distill\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-13｜纠正候选]]\n";
        assert!(hidden_page(&vault, &split_frontmatter(g_distill).0, g_distill));

        // 5) Legacy coverage_pending session-excerpt without evidence_turn -> still hidden (strict gate preserved).
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-24｜受限.md"),
            "---\ntitle: 受限\ntype: session-excerpt\nstatus: imported\ncoverage_pending: true\nturn_evidence: [{\"interrupted\":true}]\n---\n",
        ).unwrap();
        let g_pend = "---\ntitle: 受限规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-11-24｜受限]]\n";
        assert!(hidden_page(&vault, &split_frontmatter(g_pend).0, g_pend));

        // 6) Opted-out session excerpt -> fail-closed hidden.
        let sid = "optout-session-1";
        fs::create_dir_all(state.join("recalled")).unwrap();
        let marker = crate::capture::opt_out_path("codex", sid).unwrap();
        fs::write(&marker, b"").unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-15｜退订.md"),
            format!("---\ntitle: 退订\ntype: session-excerpt\nstatus: imported\nagent: codex\nsession: {sid}\n---\n"),
        ).unwrap();
        let g_opt = "---\ntitle: 退订规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-15｜退订]]\n";
        assert!(hidden_page(&vault, &split_frontmatter(g_opt).0, g_opt));

        // 7a) Path normalization prevents bypassing opt-out via trailing slash, subdir, percent-encoding, or symlink; unrelated /work/ab stays visible.
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": true, "agents": ["codex", "antigravity"]}).to_string(),
        ).unwrap();
        for (label, rule_root, expected) in [
            ("尾斜杠", "/work/a/", Some("opted_out_or_secret")),
            ("子目录", "/work/a/sub", Some("opted_out_or_secret")),
            ("URL编码", "/work/%61", Some("opted_out_or_secret")),
            ("无关前缀", "/work/ab", None),
        ] {
            let g_norm = format!("---\ntitle: {label}\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: {rule_root}\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-16｜含退订候选]]\n");
            assert_eq!(hidden_page_reason(&vault, &split_frontmatter(&g_norm).0, &g_norm), expected, "case={label}");
        }
        #[cfg(unix)]
        {
            let real_proj = base.join("real_proj");
            let link_proj = base.join("link_proj");
            fs::create_dir_all(&real_proj).unwrap();
            std::os::unix::fs::symlink(&real_proj, &link_proj).unwrap();
            fs::write(crate::capture::opt_out_path("codex", "optout-cc-link").unwrap(), b"").unwrap();
            let real_s = real_proj.to_string_lossy();
            let link_s = link_proj.to_string_lossy();
            fs::write(
                vault.join("05 时间日志/会话摘录/2026-12-18｜软链退订候选.md"),
                format!("---\ntitle: 软链退订候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-18\nsource: lmemory-hook\n---\n\n- lmemory-candidate {{\"agent\":\"codex\",\"session\":\"optout-cc-link\",\"project_root\":\"{real_s}\"}}\n"),
            ).unwrap();
            let g_link = format!("---\ntitle: 软链规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: {link_s}\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-18｜软链退订候选]]\n");
            assert_eq!(hidden_page_reason(&vault, &split_frontmatter(&g_link).0, &g_link), Some("opted_out_or_secret"));

            let missing_target = base.join("missing_real_proj");
            let dangling_proj = base.join("dangling_proj");
            std::os::unix::fs::symlink(&missing_target, &dangling_proj).unwrap();
            let missing_s = missing_target.to_string_lossy();
            let dangling_s = dangling_proj.to_string_lossy();
            fs::write(
                vault.join("05 时间日志/会话摘录/2026-12-18e｜悬空软链候选.md"),
                format!("---\ntitle: 悬空软链候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-18\nsource: lmemory-hook\n---\n\n- lmemory-candidate {{\"agent\":\"codex\",\"session\":\"optout-cc-link\",\"project_root\":\"{missing_s}\"}}\n"),
            ).unwrap();
            let g_dangling = format!("---\ntitle: 悬空软链规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: {dangling_s}/\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-18e｜悬空软链候选]]\n");
            assert_eq!(hidden_page_reason(&vault, &split_frontmatter(&g_dangling).0, &g_dangling), Some("opted_out_or_secret"));
        }

        // 7b) Missing/empty agent, session, or relative project_root fail-closed under agents: []; alias opt-out checked.
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": true, "agents": []}).to_string(),
        ).unwrap();
        for (fname, line, rule_root) in [
            ("2026-12-18a｜缺agent.md", format!("- lmemory-candidate {{\"session\":\"{cc_opt_sid}\",\"project_root\":\"/work/a\"}}\n"), "/work/a"),
            ("2026-12-18b｜缺session.md", "- lmemory-candidate {\"agent\":\"codex\",\"project_root\":\"/work/a\"}\n".to_string(), "/work/a"),
            ("2026-12-18c｜相对路径.md", "- lmemory-candidate {\"agent\":\"codex\",\"session\":\"clean-cc-rel\",\"project_root\":\"work/a\"}\n".to_string(), "/work/a"),
        ] {
            let stem = fname.strip_suffix(".md").unwrap();
            fs::write(
                vault.join(format!("05 时间日志/会话摘录/{fname}")),
                format!("---\ntitle: {stem}\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-18\nsource: lmemory-hook\n---\n\n{line}"),
            ).unwrap();
            let g_fc = format!("---\ntitle: {stem}\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: {rule_root}\n---\n\n- 出处：[[05 时间日志/会话摘录/{stem}]]\n");
            assert_eq!(hidden_page_reason(&vault, &split_frontmatter(&g_fc).0, &g_fc), Some("opted_out_or_secret"), "fname={fname}");
        }
        fs::write(crate::capture::opt_out_path("antigravity", "optout-agy-1").unwrap(), b"").unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-18d｜别名退订.md"),
            "---\ntitle: 别名退订\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-18\nsource: lmemory-hook\n---\n\n- lmemory-candidate {\"agent\":\"agy\",\"session\":\"optout-agy-1\",\"project_root\":\"/work/c\"}\n",
        ).unwrap();
        let g_alias = "---\ntitle: 别名规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: /work/c\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-18d｜别名退订]]\n";
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_alias).0, g_alias), Some("opted_out_or_secret"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn exclusion_only_import_state_only_blocks_excluded_roots() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-priv-excl-only-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(17)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let state = base.join("state");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(&state).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_NO_CAPTURE", "1");

        let ex_b = "---\ntitle: B摘录\ntype: session-excerpt\nstatus: imported\ndate: 2026-12-17\nagent: codex\nsession: s-b\nproject_root: /work/b\n---\n";
        let ex_excl = "---\ntitle: 排除摘录\ntype: session-excerpt\nstatus: imported\ndate: 2026-12-17\nagent: codex\nsession: s-ex\nproject_root: /work/excluded\n---\n";
        let (ex_b_meta, _) = split_frontmatter(ex_b);
        let (ex_excl_meta, _) = split_frontmatter(ex_excl);

        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17｜B候选.md"),
            "---\ntitle: B候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate {\"agent\":\"codex\",\"session\":\"s-b\",\"project_root\":\"/work/b\"}\n",
        ).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-17｜排除候选.md"),
            "---\ntitle: 排除候选\ntype: correction-candidates\nstatus: provisional\ndate: 2026-12-17\nsource: lmemory-hook\n---\n\n- lmemory-candidate {\"agent\":\"codex\",\"session\":\"s-ex\",\"project_root\":\"/work/excluded\"}\n",
        ).unwrap();
        let g_b = "---\ntitle: B规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: /work/b\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17｜B候选]]\n";
        let g_excl = "---\ntitle: 排除规则\ntype: guardrail\nstatus: active\nsource: lmemory-guardrails-extract\nproject_root: /work/excluded\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17｜排除候选]]\n";
        let g_glob_excl = "---\ntitle: 全局排除规则\ntype: guardrail\nstatus: active\nscope: global\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-12-17｜排除候选]]\n";

        // 1) Exclusion-only state: allows /work/b, blocks /work/excluded.
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": false, "exclude_roots": ["/work/excluded"]}).to_string(),
        ).unwrap();
        assert!(!hidden(&vault, &ex_b_meta));
        assert!(hidden(&vault, &ex_excl_meta));
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_b).0, g_b), None);
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_excl).0, g_excl), Some("opted_out_or_secret"));
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_glob_excl).0, g_glob_excl), Some("opted_out_or_secret"));

        // 2) consent: false with agents still blocks everything.
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": false, "agents": ["codex"]}).to_string(),
        ).unwrap();
        assert!(hidden(&vault, &ex_b_meta));
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_b).0, g_b), Some("opted_out_or_secret"));

        // 3) Real revoke (with `at`) still blocks everything.
        fs::write(
            state.join("import.json"),
            serde_json::json!({"consent": false, "at": "2026-12-31T07:55:10+00:00"}).to_string(),
        ).unwrap();
        assert!(hidden(&vault, &ex_b_meta));
        assert_eq!(hidden_page_reason(&vault, &split_frontmatter(g_b).0, g_b), Some("opted_out_or_secret"));

        let _ = fs::remove_dir_all(&base);
    }
}
