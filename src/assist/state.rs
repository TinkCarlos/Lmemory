//! Per-project, local-only state. Nothing under this directory is a memory source.
use super::{Result, View};
use crate::config::{self, sha256_hex};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    pub project_key: String,
    #[serde(default)]
    pub enabled: bool,
    pub revision: u64,
    pub active_version: String,
    pub previous_version: String,
    pub dismissed: BTreeSet<String>,
    pub stopped: BTreeSet<String>,
    pub last_op: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub project_key: String,
    pub version: String,
    pub parent: String,
    pub change: String,
    pub evaluation: String,
    pub protocol: String,
    pub scorer: String,
}

pub(super) struct Scope<'a> {
    pub vault: &'a Path,
    pub root: &'a str,
    pub key: String,
    pub dir: PathBuf,
}
const INVALID: &str = "assist state unavailable";
const CONFLICT: &str = "assist revision conflict; read status first";

pub(super) fn id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_path(base: &Path, path: &Path, create: bool) -> Result<()> {
    let mut p = base.to_path_buf();
    if !base.is_absolute() {
        return Err(INVALID.into());
    }
    for part in path.strip_prefix(base).map_err(|_| INVALID)?.components() {
        let Component::Normal(part) = part else {
            return Err(INVALID.into());
        };
        p.push(part);
        if create && p != path && !p.try_exists().map_err(|_| INVALID)? {
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let mut builder=builder;
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(&p) {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(INVALID.into());
                }
            }
        }
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_symlink() || (p != path && !m.is_dir()) || (p == path && !m.is_file()) => {
                return Err(INVALID.into())
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(INVALID.into()),
            _ => {}
        }
    }
    Ok(())
}
pub(super) fn bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let m = fs::symlink_metadata(path).map_err(|_| INVALID)?;
    if !m.is_file() || m.len() > limit as u64 {
        return Err(INVALID.into());
    }
    let mut buf = Vec::with_capacity(m.len() as usize);
    fs::File::open(path)
        .map_err(|_| INVALID)?
        .take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| INVALID)?;
    if buf.len() > limit {
        return Err(INVALID.into());
    }
    Ok(buf)
}
impl<'a> Scope<'a> {
    pub fn new(vault: &'a Path, root: &'a str) -> Result<Self> {
        if !vault.is_dir()
            || !Path::new(root).is_absolute()
            || !Path::new(root).is_dir()
            || config::is_container_parent_dir(Path::new(root))
            || config::project_root(root) != root
            || crate::import::is_eval_or_temp_cwd(root)
            || crate::import::excluded_project(root)
        {
            return Err("assist requires an available project root".into());
        }
        let vault_key = config::vault_lock_key(vault);
        let key = sha256_hex(format!("{vault_key}/{root}").as_bytes());
        let state = config::state_dir();
        if fs::symlink_metadata(&state).is_ok_and(|m| m.is_symlink() || !m.is_dir()) {
            return Err(INVALID.into());
        }
        let dir = config::vault_state_dir(vault).join("assist/v1").join(&key);
        Ok(Self { vault, root, key, dir })
    }
    pub fn path(&self, name: &str, create: bool) -> Result<PathBuf> {
        let p = self.dir.join(name);
        if !p.starts_with(&self.dir) {
            return Err(INVALID.into());
        }
        check_path(&config::state_dir(), &p, create)?;
        Ok(p)
    }
    pub fn load<T: DeserializeOwned>(&self, name: &str, max: usize) -> Result<Option<T>> {
        let path = self.path(name, false)?;
        if !path.try_exists().map_err(|_| INVALID)? {
            return Ok(None);
        }
        serde_json::from_slice(&bounded(&path, max)?).map(Some).map_err(|_| INVALID.into())
    }
    pub fn save<T: Serialize>(&self, name: &str, x: &T) -> Result<()> {
        let p = self.path(name, true)?;
        let raw = serde_json::to_vec(x).map_err(|_| INVALID)?;
        crate::import::write_verified(&p, &raw).map_err(|_| INVALID.into())
    }
    pub fn control(&self) -> Result<Control> {
        let c: Control = self.load("control.json", 262144)?.ok_or(INVALID)?;
        if c.project_key != self.key
            || !id(&c.active_version)
            || !id(&c.previous_version)
            || c.stopped.contains(&c.active_version)
        {
            return Err(INVALID.into());
        }
        Ok(c)
    }
    pub fn initialize(&self) -> Result<()> {
        if self.path("control.json", false)?.try_exists().map_err(|_| INVALID)? {
            return self.control().map(|_| ());
        }
        if self.dir.exists() && fs::read_dir(&self.dir).map_err(|_| INVALID)?.next().is_some() {
            return Err(INVALID.into());
        }
        self.save(
            "control.json",
            &Control {
                project_key: self.key.clone(),
                enabled: false,
                revision: 0,
                active_version: "base".into(),
                previous_version: "base".into(),
                dismissed: BTreeSet::new(),
                stopped: BTreeSet::new(),
                last_op: String::new(),
            },
        )
    }
    pub fn view(&self) -> Result<View> {
        let view: View = self.load("view.json", 2 * 1024 * 1024)?.ok_or(INVALID)?;
        if view.project_key != self.key {
            return Err(INVALID.into());
        }
        Ok(view)
    }
    pub fn policy(&self, v: &str) -> Result<Policy> {
        if !id(v) {
            return Err(INVALID.into());
        }
        let p: Policy = self.load(&format!("policies/{v}.json"), 8192)?.ok_or(INVALID)?;
        if p.project_key != self.key
            || p.version != v
            || !matches!(p.change.as_str(), "tighten_scope" | "prefer_verified" | "limit_repeats")
            || !digest(&p.protocol)
            || !digest(&p.evaluation)
            || !digest(&p.scorer)
        {
            return Err(INVALID.into());
        }
        Ok(p)
    }

    fn audit(&self, row: &Value) -> Result<()> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f =
            opts.create(true).append(true).open(self.path("audit.jsonl", true)?).map_err(|_| INVALID)?;
        writeln!(f, "{row}").and_then(|_| f.sync_all()).map_err(|_| "assist audit failed".into())
    }
    fn settle(&self, control: &Control) -> Result<()> {
        let Some(row) = self.load::<Value>("pending.json", 4096)? else {
            return Ok(());
        };
        let op = row["op"].as_str().filter(|s| digest(s)).ok_or(INVALID)?;
        let state = if control.last_op == op {
            "committed"
        } else if row["revision"] == control.revision {
            "aborted"
        } else {
            return Err(CONFLICT.into());
        };
        self.audit(&json!({"op":op,"at":chrono::Utc::now().to_rfc3339(),"state":state,"revision":control.revision,"version":control.active_version}))?;
        fs::remove_file(self.path("pending.json", false)?).map_err(|_| INVALID.into())
    }
    pub fn change<F>(&self, action: &str, revision: u64, mutate: F) -> Result<Value>
    where
        F: FnOnce(&mut Control) -> Result<()>,
    {
        let lock = config::acquire_vault_lock(self.vault).map_err(|_| INVALID)?;
        self.change_locked(&lock, action, revision, mutate)
    }
    pub fn change_locked<F>(
        &self,
        _lock: &config::FileGuard,
        action: &str,
        revision: u64,
        mutate: F,
    ) -> Result<Value>
    where
        F: FnOnce(&mut Control) -> Result<()>,
    {
        let before = self.control()?;
        self.settle(&before)?;
        if before.revision != revision {
            return Err(CONFLICT.into());
        }
        let mut after = before.clone();
        mutate(&mut after)?;
        if before == after {
            return Ok(json!({"state":"unchanged","revision":before.revision}));
        }
        after.revision = before.revision.checked_add(1).ok_or(INVALID)?;
        let op = sha256_hex(&serde_json::to_vec(&after).map_err(|_| INVALID)?);
        after.last_op = op.clone();
        let intent = json!({"state":"intent","at":chrono::Utc::now().to_rfc3339(),"op":op,"project":self.key,
            "revision":revision,"action":action,"from":before.active_version,"to":after.active_version});
        self.save("pending.json", &intent)?;
        self.audit(&intent)?;
        let hash = sha256_hex(&bounded(&self.path("control.json", false)?, 262144)?);
        if self.control()? != before {
            return Err(CONFLICT.into());
        }
        config::cas_write_file(
            &self.path("control.json", false)?,
            Some(&hash),
            &serde_json::to_vec(&after).map_err(|_| INVALID)?,
        )
        .map_err(|_| CONFLICT)?;
        let current = self.control()?;
        if current != after {
            return Err(CONFLICT.into());
        }
        self.settle(&current).map_err(|_| "control changed, audit pending; verify status before retry")?;
        Ok(json!({"state":"committed","op":op,"revision":current.revision,"version":current.active_version}))
    }
}
