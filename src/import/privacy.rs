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
    if hidden(v, meta) {
        return true;
    }
    let get = |k: &str| meta.get(k).map_or("", String::as_str);
    if get("type") != "guardrail"
        || !matches!(
            get("source"),
            "lmemory-session-reflect" | "lmemory-distill" | "lmemory-guardrails-extract"
        )
    {
        return false;
    }
    let target = meta.get("source_ref").map(String::as_str).unwrap_or(raw);
    let mut cited = false;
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
            return true;
        };
        let Ok(bytes) = crate::mcp::read_regular_md_bounded(&path) else {
            return true;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return true;
        };
        let (source, _) = split_frontmatter(text);
        if source.get("type").is_none_or(|s| s != "session-excerpt")
            || source.get("status").is_none_or(|s| s != "imported")
            || !crate::markdown::in_force(&source, &crate::ops::effective_today().to_string())
            || crate::redact::is_outbound_secret_page(&rel, &source)
            || hidden(v, &source)
        {
            return true;
        }
        if let Ok(n) = get("evidence_turn").parse::<usize>() {
            if let Some(proofs) = turn_evidence(&source) {
                if n.checked_sub(1)
                    .and_then(|i| proofs.get(i))
                    .is_none_or(|t| t.interrupted)
                {
                    return true;
                }
            } else if source.contains_key("turn_evidence") {
                return true;
            }
        } else if crate::markdown::restricted_excerpt(&source) {
            return true;
        }
    }
    !cited
        && meta.contains_key("evidence_turn")
        && matches!(get("source"), "lmemory-session-reflect" | "lmemory-distill")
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
            s.applies_to(v)
                && (!s.consent
                    || !s.includes(agent)
                    || matches_exclusion(get("project_root"), &s.exclude_roots))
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
