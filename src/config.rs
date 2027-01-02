use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const VERSION: &str = "2.6.0";
pub const ROUTES: &[&str] = &[
    "search",
    "evidence",
    "preference",
    "correction",
    "memory",
    "project",
    "suggest",
    "raw",
];

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

pub fn vault_file() -> PathBuf {
    if let Ok(v) = env::var("LMEMORY_VAULT_FILE") {
        if !v.trim().is_empty() {
            return expand_tilde(&v);
        }
    }
    let cfg_base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".config"));
    cfg_base.join("lmemory").join("vault")
}

pub fn vault_path(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(exp) = explicit {
        if !exp.trim().is_empty() {
            return Some(expand_tilde(exp));
        }
    }
    for key in ["LMEMORY_VAULT", "OBSIDIAN_VAULT"] {
        if let Ok(v) = env::var(key) {
            if !v.trim().is_empty() {
                return Some(expand_tilde(&v));
            }
        }
    }
    let vf = vault_file();
    if let Ok(content) = fs::read_to_string(&vf) {
        if let Some(first) = content.lines().map(str::trim).find(|l| !l.is_empty()) {
            return Some(expand_tilde(first));
        }
    }
    None
}

pub fn remember_vault(vault: &Path) -> std::io::Result<()> {
    let vf = vault_file();
    if let Some(parent) = vf.parent() {
        fs::create_dir_all(parent)?;
    }
    let canonical = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    fs::write(&vf, format!("{}\n", canonical.display()))
}

pub fn state_dir() -> PathBuf {
    env::var("LMEMORY_STATE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".local/state/lmemory"))
}

/// Never infer a vault for legacy unscoped logs. Symlinks to the same root share state.
pub fn vault_state_dir(vault: &Path) -> PathBuf {
    let root = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    state_dir().join("vaults").join(sha256_hex(root.as_os_str().as_encoded_bytes()))
}

pub(crate) fn append_event(vault: &Path, file: &str, event: &serde_json::Value) -> std::io::Result<()> {
    let dir = vault_state_dir(vault);
    fs::create_dir_all(&dir)?;
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.create(true).append(true).open(dir.join(file))?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    f.lock_exclusive()?;
    f.write_all(&line)
}

pub fn cache_dir() -> PathBuf {
    env::var("LMEMORY_CACHE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".cache/lmemory"))
}

pub fn keys_file() -> PathBuf {
    if let Ok(v) = env::var("LMEMORY_KEYS_ENV") {
        if !v.trim().is_empty() {
            return expand_tilde(&v);
        }
    }
    let h = home_dir();
    for name in [".lmemory-keys.env", ".dsh-lmemory-keys.env"] {
        let cand = h.join(name);
        if cand.is_file() {
            return cand;
        }
    }
    h.join(".dsh-lmemory-keys.env")
}

pub fn load_keys_env() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let kf = keys_file();
    if let Ok(raw) = fs::read_to_string(&kf) {
        for line in raw.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            let s = s.strip_prefix("export ").map(str::trim).unwrap_or(s);
            if let Some((k, v)) = s.split_once('=') {
                let key = k.trim();
                let mut val = v.trim();
                if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                    || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
                {
                    val = &val[1..val.len() - 1];
                }
                if !key.is_empty() && !val.is_empty() {
                    map.insert(key.to_string(), val.to_string());
                }
            }
        }
    }
    for (k, v) in env::vars() {
        if !v.trim().is_empty() {
            map.insert(k, v);
        }
    }
    map
}

pub fn is_container_dir_name(name: &str) -> bool {
    matches!(
        name.trim().to_lowercase().as_str(),
        "projects" | "repos" | "workspace" | "workspaces" | "code" | "dev"
    )
}

pub fn is_container_parent_dir(path: &Path) -> bool {
    let leaf = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !is_container_dir_name(leaf) {
        return false;
    }
    if !path.join(".git").exists() {
        return true;
    }
    const MANIFESTS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "Makefile",
        "CMakeLists.txt",
    ];
    if MANIFESTS.iter().any(|m| path.join(m).exists()) {
        return false;
    }
    fs::read_dir(path)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir())
        .take(2)
        .count()
        >= 2
}

pub(crate) fn norm_root_str(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    if s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

fn norm_root_string(p: &Path) -> String {
    norm_root_str(&p.to_string_lossy())
}

pub fn project_root(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let decoded = if trimmed.contains('%') && !Path::new(trimmed).exists() {
        crate::ops::decode_percent_lossless(trimmed)
    } else {
        String::new()
    };
    let effective = if !decoded.is_empty() && !decoded.contains('\0') { decoded.as_str() } else { trimmed };
    let resolved = fs::canonicalize(expand_tilde(effective))
        .unwrap_or_else(|_| expand_tilde(effective));
    let start_dir = if resolved.is_file() {
        resolved.parent().unwrap_or(&resolved).to_path_buf()
    } else {
        resolved.clone()
    };
    let mut cur: &Path = &start_dir;
    let mut prev_child: Option<&Path> = None;
    let mut found_git: Option<PathBuf> = None;
    loop {
        if cur.join(".git").exists() {
            // Do not climb into an outer multi-project container meta-.git (e.g. ~/projects/.git).
            if let Some(child) = prev_child.filter(|_| is_container_parent_dir(cur)) {
                found_git = Some(child.to_path_buf());
            } else {
                found_git = Some(cur.to_path_buf());
            }
            break;
        }
        prev_child = Some(cur);
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    norm_root_string(&found_git.unwrap_or(start_dir))
}

/// Infer a single dominant child project `(name, project_root)` from weighted path mentions inside container dirs.
pub fn infer_project_from_paths(
    container_hint: &str,
    texts: &[(&str, usize)],
) -> Option<(String, String)> {
    let mut hint_pairs: Vec<(String, PathBuf)> = Vec::new();
    let mut hint_canon_keys: Vec<String> = Vec::new();
    if !container_hint.trim().is_empty() {
        let exp = expand_tilde(container_hint);
        let can = fs::canonicalize(&exp).unwrap_or_else(|_| exp.clone());
        if is_container_parent_dir(&can) || is_container_parent_dir(&exp) {
            let p_can = norm_root_string(&can);
            let p_exp = norm_root_string(&exp);
            hint_canon_keys.push(p_can.to_lowercase());
            hint_pairs.push((p_can.clone(), can.clone()));
            if p_exp != p_can {
                hint_pairs.push((p_exp, can));
            }
        }
    }

    let mut children_cache: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let child_dirs_for = |cdir: &Path, cache: &mut BTreeMap<String, Vec<String>>| -> Vec<String> {
        let key = norm_root_string(cdir);
        if let Some(cached) = cache.get(&key) {
            return cached.clone();
        }
        let mut names: Vec<String> = if cdir.is_dir() {
            fs::read_dir(cdir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        } else {
            Vec::new()
        };
        names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        cache.insert(key, names.clone());
        names
    };

    let is_seg_end = |ch: char| {
        matches!(
            ch,
            '/' | '\\'
                | '"'
                | '\''
                | '`'
                | ','
                | ';'
                | ':'
                | ')'
                | ']'
                | '}'
                | '，'
                | '；'
                | '：'
                | '）'
                | '」'
                | '》'
                | '。'
                | '?'
                | '#'
        ) || ch.is_whitespace()
    };

    let mut scores: BTreeMap<String, (String, String, usize)> = BTreeMap::new();
    let mut add_hit = |name: &str, root: PathBuf, w: usize| {
        let clean_n = name.trim();
        if clean_n.is_empty()
            || clean_n.starts_with('.')
            || is_container_dir_name(clean_n)
            || matches!(clean_n, "unknown" | "未知" | "general" | "未归类" | "unscoped")
        {
            return;
        }
        let r_can = fs::canonicalize(&root).unwrap_or(root);
        let r_str = norm_root_string(&r_can);
        let key = r_str.to_lowercase();
        let entry = scores
            .entry(key)
            .or_insert_with(|| (clean_n.to_string(), r_str, 0));
        entry.2 += w;
    };

    let match_container_rest = |cdir: &Path, rest: &str, cache: &mut BTreeMap<String, Vec<String>>| -> Option<(String, PathBuf)> {
        let kids = child_dirs_for(cdir, cache);
        for kid in &kids {
            if let Some(after) = rest.strip_prefix(kid.as_str()) {
                if after.is_empty() || after.chars().next().is_some_and(is_seg_end) {
                    return Some((kid.clone(), cdir.join(kid)));
                }
            }
        }
        let seg: String = rest.chars().take_while(|c| !is_seg_end(*c)).collect();
        if !seg.is_empty() && !seg.starts_with('.') && !is_container_dir_name(&seg) {
            return Some((seg.clone(), cdir.join(&seg)));
        }
        None
    };

    let is_single_user_home_prefix = |pfx: &str| -> bool {
        let mut rest = "";
        if let Some(r) = pfx.strip_prefix("/Users/") {
            rest = r;
        } else if let Some(r) = pfx.strip_prefix("/home/") {
            rest = r;
        }
        !rest.is_empty() && !rest.contains('/')
    };

    const CONTAINERS: &[&str] = &["projects", "repos", "workspace", "workspaces", "code", "dev"];
    for &(raw_text, weight) in texts {
        if raw_text.is_empty() || weight == 0 {
            continue;
        }
        let norm_txt = raw_text.replace('\\', "/");
        let norm_low = if cfg!(windows) { norm_txt.to_lowercase() } else { String::new() };
        let mut matched_spans: Vec<(usize, usize)> = Vec::new();
        for (hint_prefix, hint_dir) in &hint_pairs {
            let pfx_slash = format!("{hint_prefix}/");
            let hay: &str = if cfg!(windows) { &norm_low } else { &norm_txt };
            let mut from = 0usize;
            while let Some(pos) = hay[from..].find(&pfx_slash) {
                let s = from + pos;
                let left_ok = s == 0 || is_seg_end(norm_txt[..s].chars().next_back().unwrap_or(' '));
                if left_ok && !matched_spans.iter().any(|&(a, b)| s >= a && s < b) {
                    if let Some((n, p)) = match_container_rest(hint_dir, &norm_txt[s + pfx_slash.len()..], &mut children_cache) {
                        add_hit(&n, p, weight);
                        let mut end_pos = (s + pfx_slash.len() + n.len()).min(norm_txt.len());
                        while let Some(ch) = norm_txt[end_pos..].chars().next() {
                            if is_seg_end(ch) && ch != '/' { break; }
                            end_pos += ch.len_utf8();
                        }
                        matched_spans.push((s, end_pos));
                    }
                }
                from = s + pfx_slash.len();
            }
        }
        for cname in CONTAINERS {
            let needle = format!("/{cname}/");
            let mut from = 0usize;
            while let Some(pos) = norm_txt[from..].find(&needle) {
                let abs_slash = from + pos;
                if matched_spans.iter().any(|&(a, b)| abs_slash >= a && abs_slash < b) {
                    from = abs_slash + needle.len();
                    continue;
                }
                let before = &norm_txt[..abs_slash];
                let container_start = before
                    .rmatch_indices(|c: char| is_seg_end(c) && c != '/' && c != ':')
                    .next()
                    .map(|(i, m)| i + m.len())
                    .unwrap_or(0);
                let prefix = &norm_txt[container_start..abs_slash];
                let raw_cdir = format!("{prefix}/{cname}");
                let exp_cdir = expand_tilde(&raw_cdir);
                let cdir = fs::canonicalize(&exp_cdir).unwrap_or(exp_cdir);
                let cdir_key = norm_root_string(&cdir).to_lowercase();
                if hint_canon_keys.contains(&cdir_key) {
                    from = abs_slash + needle.len();
                    continue;
                }
                let is_win_drive = prefix.len() >= 2 && prefix.as_bytes()[0].is_ascii_alphabetic() && prefix.as_bytes()[1] == b':';
                let is_trusted_virtual = prefix == "~" || is_single_user_home_prefix(prefix) || is_win_drive;
                let is_valid_container = if cdir.is_dir() {
                    is_container_parent_dir(&cdir) && (prefix.starts_with('/') || prefix == "~" || is_win_drive)
                } else {
                    is_trusted_virtual
                };
                if is_valid_container {
                    if let Some((n, p)) = match_container_rest(&cdir, &norm_txt[abs_slash + needle.len()..], &mut children_cache) {
                        add_hit(&n, p, weight);
                        let mut end_pos = (abs_slash + needle.len() + n.len()).min(norm_txt.len());
                        while let Some(ch) = norm_txt[end_pos..].chars().next() {
                            if is_seg_end(ch) && ch != '/' { break; }
                            end_pos += ch.len_utf8();
                        }
                        matched_spans.push((container_start, end_pos));
                    }
                }
                from = abs_slash + needle.len();
            }
        }
    }

    let mut ranked: Vec<(String, String, usize)> = scores.into_values().collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    match ranked.as_slice() {
        [(n, r, _)] => Some((n.clone(), r.clone())),
        [(n, r, top), (_, _, second), ..] if *top >= second.saturating_mul(2) => {
            Some((n.clone(), r.clone()))
        }
        _ => None,
    }
}

pub fn env_lang() -> &'static str {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = env::var(var) {
            let low = val.trim().to_lowercase();
            let head = low.split('.').next().unwrap_or("");
            if !low.is_empty() && head != "c" && head != "posix" {
                return if low.starts_with("zh") { "zh" } else { "en" };
            }
        }
    }
    "en"
}

pub fn vault_settings(vault: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let p = vault.join("lmemory-settings.psv");
    if let Ok(text) = fs::read_to_string(p) {
        for line in text.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = s.split_once('|') {
                out.insert(k.trim().to_lowercase(), v.trim().to_string());
            }
        }
    }
    out
}

pub fn strict_mode(vault: &Path) -> bool {
    if let Ok(v) = env::var("LMEMORY_STRICT") {
        let low = v.trim().to_lowercase();
        if matches!(low.as_str(), "1" | "on" | "true" | "yes") {
            return true;
        }
        if matches!(low.as_str(), "0" | "off" | "false" | "no") {
            return false;
        }
    }
    let settings = vault_settings(vault);
    matches!(
        settings.get("strict").map(|s| s.to_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

pub fn raw_history_enabled(vault: &Path) -> bool {
    if RAW_HISTORY_DISABLED.get() {
        return false;
    }
    if let Ok(v) = env::var("LMEMORY_RAW_HISTORY") {
        let low = v.trim().to_lowercase();
        if matches!(low.as_str(), "0" | "off" | "false" | "no") {
            return false;
        }
        if matches!(low.as_str(), "1" | "on" | "true" | "yes") {
            return true;
        }
    }
    match vault_settings(vault)
        .get("raw_history")
        .map(|s| s.to_lowercase())
        .as_deref()
    {
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes") => true,
        _ => true,
    }
}

pub fn env_flag_on(name: &str, default_on: bool) -> bool {
    match env::var(name) {
        Ok(v) => {
            let low = v.trim().to_lowercase();
            if low.is_empty() {
                default_on
            } else if matches!(low.as_str(), "0" | "off" | "false" | "no") {
                false
            } else {
                true
            }
        }
        Err(_) => default_on,
    }
}

thread_local! {
    static NO_REQUEST_LOG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RAW_HISTORY_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn without_query_log<T>(f: impl FnOnce() -> T) -> T {
    NO_REQUEST_LOG.with(|flag| {
        let previous = flag.replace(true);
        let result = f();
        flag.set(previous);
        result
    })
}

pub(crate) fn without_raw_history<T>(f: impl FnOnce() -> T) -> T {
    RAW_HISTORY_DISABLED.with(|flag| {
        let previous = flag.replace(true);
        let result = f();
        flag.set(previous);
        result
    })
}

pub fn no_query_log() -> bool {
    NO_REQUEST_LOG.get() || env_flag_on("LMEMORY_NO_CAPTURE", false) || env_flag_on("ZEROGROK_CHILD_RUN", false) || matches!(
        env::var("LMEMORY_NO_QUERY_LOG")
            .ok()
            .map(|s| s.trim().to_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub struct FileGuard {
    _file: File,
}

fn lock_file(name:&str)->std::io::Result<File>{
    let dir=state_dir().join("locks");
    fs::create_dir_all(&dir)?;
    OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(format!("{name}.lock")))
}

pub fn acquire_named_lock(lock_name: &str) -> std::io::Result<FileGuard> {
    let file=lock_file(lock_name)?;
    FileExt::lock_exclusive(&file)?;
    Ok(FileGuard{_file:file})
}

pub(crate) fn shared_lock(name:&str)->std::io::Result<FileGuard>{
    let file=lock_file(name)?;
    FileExt::lock_shared(&file)?;
    Ok(FileGuard{_file:file})
}

pub fn try_acquire_named_lock(lock_name: &str) -> std::io::Result<Option<FileGuard>> {
    let file=lock_file(lock_name)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(FileGuard { _file: file })),
        Err(e) if e.kind() == fs2::lock_contended_error().kind() => Ok(None),
        Err(e) => Err(e),
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn vault_lock_key(vault: &Path) -> String {
    let canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    sha256_hex(canon.to_string_lossy().as_bytes())[..16].to_string()
}

pub fn acquire_vault_lock(vault: &Path) -> std::io::Result<FileGuard> {
    acquire_named_lock(&vault_lock_key(vault))
}

fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn unique_sibling_path(path: &Path, tag: &str) -> PathBuf {
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "tmp".to_string());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    path.with_file_name(format!(".{fname}.{tag}-{}-{seq}-{nanos}", std::process::id()))
}

fn create_synced_temp(path: &Path, tag: &str, content: &[u8], mode: Option<u32>) -> std::io::Result<PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_sibling_path(path, tag);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

pub fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let tmp = create_synced_temp(path, "tmp", content, None)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_parent_dir(path);
    Ok(())
}

#[derive(Debug)]
pub enum CasWriteError {
    AlreadyExists,
    Conflict { expected: String, actual: String },
    ConcurrentExternalEdit { recovery: PathBuf, restored: bool },
    Io(std::io::Error),
}

impl fmt::Display for CasWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists => write!(f, "target already exists (CAS ADD rejected)"),
            Self::Conflict { expected, actual } => {
                write!(f, "CAS mismatch: expected {expected}, found {actual}")
            }
            Self::ConcurrentExternalEdit { recovery, restored } => {
                if *restored {
                    write!(f, "concurrent external edit detected; original preserved, recovery at {}", recovery.display())
                } else {
                    write!(f, "concurrent external edit detected; swap-back failed, recovery at {}", recovery.display())
                }
            }
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CasWriteError {}

impl From<std::io::Error> for CasWriteError {
    fn from(e: std::io::Error) -> Self { Self::Io(e) }
}

/// Atomically swap two regular files when the kernel supports it.
/// Returns `Ok(true)` if swapped, `Ok(false)` when unsupported by OS/filesystem.
fn atomic_exchange_files(from: &Path, to: &Path) -> std::io::Result<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::raw::{c_char, c_int, c_uint};
        use std::os::unix::ffi::OsStrExt;
        extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
        }
        const RENAME_SWAP: c_uint = 0x0000_0002;
        let c_from = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in path"))?;
        let c_to = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in path"))?;
        let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_SWAP) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(45 | 78 | 22)) {
            // ENOTSUP / ENOSYS / EINVAL on non-supporting filesystems
            return Ok(false);
        }
        Err(err)
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::ffi::CString;
        use std::os::raw::{c_char, c_int, c_uint};
        use std::os::unix::ffi::OsStrExt;
        extern "C" {
            fn renameat2(
                olddirfd: c_int, oldpath: *const c_char,
                newdirfd: c_int, newpath: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        const AT_FDCWD: c_int = -100;
        const RENAME_EXCHANGE: c_uint = 2;
        let c_from = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in path"))?;
        let c_to = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "nul in path"))?;
        let rc = unsafe { renameat2(AT_FDCWD, c_from.as_ptr(), AT_FDCWD, c_to.as_ptr(), RENAME_EXCHANGE) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(38 | 95 | 22)) {
            // ENOSYS / ENOTSUP / EINVAL
            return Ok(false);
        }
        return Err(err);
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        let _ = (from, to);
        Ok(false)
    }
}

fn cas_write_file_inner<F: FnOnce()>(
    path: &Path,
    expected_sha256: Option<&str>,
    content: &[u8],
    mode: Option<u32>,
    before_swap: F,
) -> Result<(), CasWriteError> {
    if let Ok(smeta) = fs::symlink_metadata(path) {
        if smeta.file_type().is_symlink() {
            return Err(CasWriteError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing CAS write to symlink",
            )));
        }
    }
    let Some(exp) = expected_sha256 else {
        let tmp = create_synced_temp(path, "cas", content, mode)?;
        match fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                sync_parent_dir(path);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp);
                return Err(CasWriteError::AlreadyExists);
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(CasWriteError::Io(e));
            }
        }
    };

    let cur = fs::read(path)?;
    let actual = sha256_hex(&cur);
    if actual != exp {
        return Err(CasWriteError::Conflict { expected: exp.to_string(), actual });
    }
    let proposal_sha = sha256_hex(content);
    let tmp = create_synced_temp(path, "cas", content, mode)?;
    before_swap();
    match atomic_exchange_files(&tmp, path) {
        Ok(true) => {
            let displaced = fs::read(&tmp)?;
            if sha256_hex(&displaced) == exp {
                let _ = fs::remove_file(&tmp);
                sync_parent_dir(path);
                return Ok(());
            }
            // External concurrent edit happened between pre-check and kernel swap: preserve displaced bytes and swap back.
            let recovery = create_synced_temp(path, "recovery", &displaced, Some(0o600))?;
            let restored = match atomic_exchange_files(&tmp, path) {
                Ok(true) => {
                    // Only remove `tmp` if it holds our own proposal bytes; if a second external edit landed between swaps, preserve it cleanly.
                    let second = fs::read(&tmp);
                    match second {
                        Ok(b) if sha256_hex(&b) == proposal_sha => {
                            let _ = fs::remove_file(&tmp);
                            sync_parent_dir(path);
                            true
                        }
                        Ok(second_bytes) => {
                            match create_synced_temp(path, "recovery2", &second_bytes, Some(0o600)) {
                                Ok(r2) => {
                                    let _ = fs::remove_file(&tmp);
                                    eprintln!("lmemory: second concurrent edit preserved at {}", r2.display());
                                }
                                Err(e) => {
                                    // Keep `tmp` intact so the second external edit is never lost.
                                    eprintln!("lmemory: failed to write recovery2 ({e}); second concurrent edit preserved at {}", tmp.display());
                                }
                            }
                            sync_parent_dir(path);
                            false
                        }
                        Err(e) => {
                            eprintln!("lmemory: unable to verify swap-back temp file ({e}); leaving {}", tmp.display());
                            sync_parent_dir(path);
                            false
                        }
                    }
                }
                _ => {
                    // Displaced bytes are already durable in `recovery`; clean duplicate temp file.
                    let _ = fs::remove_file(&tmp);
                    false
                }
            };
            Err(CasWriteError::ConcurrentExternalEdit { recovery, restored })
        }
        Ok(false) => {
            // Platform/FS fallback without RENAME_EXCHANGE: re-check hash before rename.
            let recheck = match fs::read(path) {
                Ok(b) => b,
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(CasWriteError::Io(e));
                }
            };
            let actual2 = sha256_hex(&recheck);
            if actual2 != exp {
                let _ = fs::remove_file(&tmp);
                return Err(CasWriteError::Conflict { expected: exp.to_string(), actual: actual2 });
            }
            if let Err(e) = fs::rename(&tmp, path) {
                let _ = fs::remove_file(&tmp);
                return Err(CasWriteError::Io(e));
            }
            sync_parent_dir(path);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(CasWriteError::Io(e))
        }
    }
}

pub fn cas_write_file(path: &Path, expected_sha256: Option<&str>, content: &[u8]) -> Result<(), CasWriteError> {
    cas_write_file_inner(path, expected_sha256, content, None, || {})
}

pub(crate) fn install_file(path: &Path, old: Option<&str>, bytes: &[u8], mode:u32) -> Result<(), CasWriteError> {
    cas_write_file_inner(path, old, bytes, Some(mode), || {})
}

/// Remove only the version checked by the caller, retaining any competing edit.
pub(crate) fn remove_verified(path: &Path, expected: &str) -> std::io::Result<()> {
    remove_to_stage(path, expected, &unique_sibling_path(path,"removing"))
}

/// A caller with a durable removal intent uses a stable sibling so recovery can find it.
pub(crate) fn remove_to_stage(path:&Path, expected:&str, saved:&Path)->std::io::Result<()> {
    if path.parent()!=saved.parent() || saved==path || saved.try_exists()? || saved.is_symlink()
        || !fs::symlink_metadata(path)?.is_file() || sha256_hex(&fs::read(path)?) != expected {
        return Err(std::io::Error::other("managed file changed"));
    }
    fs::rename(path, saved)?;
    if !fs::symlink_metadata(saved)?.is_file() || !fs::read(saved).is_ok_and(|b|sha256_hex(&b)==expected) {
        if fs::hard_link(saved,path).is_ok() {fs::remove_file(saved)?;}
        else { return Err(std::io::Error::other(format!("concurrent edit retained at {}",saved.display()))); }
        return Err(std::io::Error::other("concurrent edit preserved"));
    }
    fs::remove_file(saved)?;
    sync_parent_dir(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_acquire_named_lock_is_nonblocking_and_releases_on_drop() {
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_state = env::temp_dir().join(format!("lmemory-config-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_state);
        _env.set("LMEMORY_STATE_DIR", &tmp_state);

        let g1 = try_acquire_named_lock("unit-lock").unwrap();
        assert!(g1.is_some());
        let g2 = try_acquire_named_lock("unit-lock").unwrap();
        assert!(g2.is_none());
        drop(g1);
        let g3 = try_acquire_named_lock("unit-lock").unwrap();
        assert!(g3.is_some());
        drop(g3);

        let _ = fs::remove_dir_all(&tmp_state);
    }

    #[test]
    fn container_meta_git_does_not_swallow_child_projects_and_path_inference_handles_spaces() {
        let base = env::temp_dir().join(format!(
            "lmemory-proj-infer-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(9)
        ));
        let _ = fs::remove_dir_all(&base);
        let container = base.join("projects");
        let sub_a = container.join("案例库 - 网站行业");
        let sub_b = container.join("项目管理");
        fs::create_dir_all(container.join(".git")).unwrap();
        fs::create_dir_all(sub_a.join("scripts")).unwrap();
        fs::create_dir_all(&sub_b).unwrap();

        assert!(is_container_parent_dir(&container));
        let sub_a_scripts = sub_a.join("scripts");
        let resolved = project_root(sub_a_scripts.to_str().unwrap());
        let expected_a = norm_root_string(&fs::canonicalize(&sub_a).unwrap_or(sub_a.clone()));
        assert_eq!(resolved, expected_a, "resolved={resolved}");

        let txt = format!("请核对 {}/scripts/init-run.ts 的逻辑", sub_a.display());
        let inferred = infer_project_from_paths(container.to_str().unwrap(), &[(&txt, 3)]).unwrap();
        assert_eq!(inferred.0, "案例库 - 网站行业");
        assert_eq!(inferred.1, expected_a);

        // Non-dominant tie across two projects returns None
        let tie_a = format!("{}/a.rs", sub_a.display());
        let tie_b = format!("{}/b.rs", sub_b.display());
        assert!(infer_project_from_paths(container.to_str().unwrap(), &[(&tie_a, 2), (&tie_b, 2)]).is_none());

        // Multibyte CJK punctuation adjacent to container path must not panic, inner /src/code/ must not self-tie,
        // and non-home virtual URLs like /api/projects/create must be ignored.
        let cjk_punct = format!(
            "报错：{}/src/code/parser.rs 与测试 /api/projects/create",
            sub_a.display()
        );
        let inferred_cjk = infer_project_from_paths(container.to_str().unwrap(), &[(&cjk_punct, 2)]).unwrap();
        assert_eq!(inferred_cjk.0, "案例库 - 网站行业");

        // Windows drive-root container path support
        let win_inf = infer_project_from_paths("", &[("D:\\projects\\WinSvc\\main.rs", 2)]).unwrap();
        assert_eq!(win_inf.0, "WinSvc");
        assert_eq!(win_inf.1.to_lowercase(), "d:/projects/winsvc");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cas_write_file_protects_add_update_and_concurrent_external_edit() {
        let base = env::temp_dir().join(format!(
            "lmemory-cas-write-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(11)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let target = base.join("note.md");

        // 1) Strict ADD succeeds once, rejects second ADD.
        cas_write_file(&target, None, b"v1\n").unwrap();
        assert!(matches!(cas_write_file(&target, None, b"v2\n"), Err(CasWriteError::AlreadyExists)));
        assert_eq!(fs::read(&target).unwrap(), b"v1\n");

        // 2) Stale expected_sha256 fails closed without modifying target.
        let sha_v1 = sha256_hex(b"v1\n");
        let sha_bad = sha256_hex(b"other\n");
        assert!(matches!(cas_write_file(&target, Some(&sha_bad), b"v2\n"), Err(CasWriteError::Conflict { .. })));
        assert_eq!(fs::read(&target).unwrap(), b"v1\n");

        // 3) Matching expected_sha256 updates cleanly.
        cas_write_file(&target, Some(&sha_v1), b"v2\n").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2\n");

        // 4) Simulate external concurrent edit between pre-check and kernel swap.
        let sha_v2 = sha256_hex(b"v2\n");
        let target_clone = target.clone();
        let err = cas_write_file_inner(&target, Some(&sha_v2), b"agent-v3\n", None, move || {
            fs::write(&target_clone, b"obsidian-external-edit\n").unwrap();
        })
        .unwrap_err();
        #[cfg(target_os = "macos")]
        match err {
            CasWriteError::ConcurrentExternalEdit { recovery, restored } => {
                assert!(restored);
                assert!(recovery.is_file(), "recovery sidecar must exist: {}", recovery.display());
                assert_eq!(fs::read(&recovery).unwrap(), b"obsidian-external-edit\n");
                assert_eq!(fs::read(&target).unwrap(), b"obsidian-external-edit\n");
            }
            other => panic!("expected ConcurrentExternalEdit on macOS, got {other:?}"),
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = err;
            assert_eq!(fs::read(&target).unwrap(), b"obsidian-external-edit\n");
        }

        // 5) Refuses symlink target cleanly.
        #[cfg(unix)]
        {
            let sym = base.join("sym.md");
            std::os::unix::fs::symlink(&target, &sym).unwrap();
            let sha_t = sha256_hex(&fs::read(&target).unwrap());
            assert!(matches!(cas_write_file(&sym, Some(&sha_t), b"overwrite\n"), Err(CasWriteError::Io(_))));
            assert!(fs::symlink_metadata(&sym).unwrap().file_type().is_symlink());
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn raw_history_enabled_respects_settings_env_and_one_way_disable() {
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut env_guard = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-raw-history-cfg-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(13)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        env_guard.remove("LMEMORY_RAW_HISTORY");

        assert!(ROUTES.contains(&"raw"));
        assert_eq!(ROUTES.len(), 8);
        assert!(raw_history_enabled(&base));

        fs::write(base.join("lmemory-settings.psv"), "raw_history|off\n").unwrap();
        assert!(!raw_history_enabled(&base));

        env_guard.set("LMEMORY_RAW_HISTORY", "1");
        assert!(raw_history_enabled(&base));
        assert!(!without_raw_history(|| raw_history_enabled(&base)));
        assert!(raw_history_enabled(&base));

        env_guard.set("LMEMORY_RAW_HISTORY", "off");
        fs::write(base.join("lmemory-settings.psv"), "raw_history|on\n").unwrap();
        assert!(!raw_history_enabled(&base));

        let _ = fs::remove_dir_all(&base);
    }
}
