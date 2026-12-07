use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const VERSION: &str = "2.3.2";
pub const ROUTES: &[&str] = &[
    "search",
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
    let mut found_git: Option<PathBuf> = None;
    loop {
        if cur.join(".git").exists() {
            found_git = Some(cur.to_path_buf());
            break;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    let root = found_git.unwrap_or(start_dir);
    let mut s = root.to_string_lossy().replace('\\', "/");
    if s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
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
}
