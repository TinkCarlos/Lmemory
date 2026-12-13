use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const VERSION: &str = "2.3.3";
pub const ROUTES: &[&str] = &[
    "search",
    "evidence",
    "preference",
    "correction",
    "memory",
    "project",
    "suggest",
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
    for name in [".lmemory-keys.env", ".dsh-lmemory-keys.env", ".dsh-krouter-keys.env"] {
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

fn norm_root_string(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('\\', "/");
    if s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

pub fn project_root(cwd: &str) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved = fs::canonicalize(expand_tilde(trimmed))
        .unwrap_or_else(|_| expand_tilde(trimmed));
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

pub fn no_query_log() -> bool {
    matches!(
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

pub fn acquire_named_lock(lock_name: &str) -> std::io::Result<FileGuard> {
    let dir = state_dir().join("locks");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{lock_name}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock_exclusive()?;
    Ok(FileGuard { _file: file })
}

pub fn try_acquire_named_lock(lock_name: &str) -> std::io::Result<Option<FileGuard>> {
    let dir = state_dir().join("locks");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{lock_name}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(FileGuard { _file: file })),
        Err(e) if e.kind() == fs2::lock_contended_error().kind() => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn acquire_vault_lock(vault: &Path) -> std::io::Result<FileGuard> {
    let canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let hash = &sha256_hex(canon.to_string_lossy().as_bytes())[..16];
    acquire_named_lock(hash)
}

pub fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "tmp".to_string());
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        fname,
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(content)?;
        f.flush()?;
    }
    fs::rename(&tmp, path)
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
}
