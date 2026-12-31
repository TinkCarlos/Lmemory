//! A service switch and its reverse share the same quiescence and identity checks.
use super::*;
use crate::mcp::bridge;
use serde_json::Value;
use std::{
    os::unix::fs::{DirBuilderExt, MetadataExt},
    time::{Duration, Instant},
};

const LABEL: &str = "local.lmemory.shared";
pub(super) fn path() -> PathBuf {
    config::home_dir().join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

#[derive(Serialize, Deserialize)]
pub(super) struct Switch {
    pub first_client: usize,
    old: Option<String>,
    new: String,
    previous_client: Option<String>,
}
fn path_for_client() -> PathBuf {
    bridge::root().join("shared.py")
}
fn pid(text: &str) -> Result<u32> {
    Ok(text
        .lines()
        .find_map(|s| s.trim().strip_prefix("pid = "))
        .ok_or("missing launchd PID")?
        .parse()?)
}
fn verify(expected: &str) -> Result<Value> {
    let info = timer::runtime(&path())?.ok_or("shared service not active")?;
    let s = bridge::control(false)?;
    if s["sha256"] != expected || s["service"] != pid(&info)? || s["draining"] != false {
        return Err("shared engine ownership or binary changed".into());
    }
    let child = s["pid"]
        .as_u64()
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 1)
        .ok_or("invalid shared worker PID")?;
    let ps = Command::new("/bin/ps")
        .args(["-p", &child.to_string(), "-o", "ppid="])
        .output()?;
    if !ps.status.success() || std::str::from_utf8(&ps.stdout)?.trim() != pid(&info)?.to_string() {
        return Err("unexpected shared worker parent".into());
    }
    Ok(s)
}
fn ensure_exited() -> Result<()> {
    let record = journal_root().join("stopping.json");
    if let Some(raw) = read(&record)? {
        let old: Value = serde_json::from_slice(&raw)?;
        for key in ["pid", "service"] {
            let pid = old[key]
                .as_u64()
                .and_then(|v| i32::try_from(v).ok())
                .filter(|v| *v > 1)
                .ok_or("invalid stopping receipt")?;
            // Signal zero checks existence only. Permission errors and reused PIDs also block takeover.
            if unsafe { libc::kill(pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            {
                return Err("previous worker exit not confirmed; activation paused".into());
            }
        }
        config::remove_verified(&record, &sha256_hex(&raw))?;
    }
    Ok(())
}

fn stop(expected: &str) -> Result<()> {
    let state = verify(expected)?;
    if state["busy"] != false {
        return Err("shared service busy, service left running".into());
    }
    let start = Instant::now();
    let lease = bridge::control(true)?;
    if lease["busy"] != false
        || lease["acquired"] != true
        || lease["draining"] != true
        || lease["remaining_ms"].as_u64().unwrap_or(0) < 25000
        || lease["service"] != state["service"]
        || lease["pid"] != state["pid"]
        || lease["sha256"] != expected
        || lease["service"] != pid(&timer::runtime(&path())?.ok_or("service disappeared")?)?
        || start.elapsed() >= Duration::from_secs(5)
    {
        return Err("lost exclusive restart lease; service left running".into());
    }
    let record = journal_root().join("stopping.json");
    let receipt = serde_json::to_vec(
        &json!({"pid":state["pid"],"service":state["service"],"sha256":expected}),
    )?;
    if let Some(old) = read(&record)? {
        if old != receipt {
            ensure_exited()?;
        }
    }
    crate::import::write_verified(&record, &receipt)?;
    if start.elapsed() >= Duration::from_secs(5) {
        return Err("restart lease expired before unload".into());
    }
    timer::unload(&path())?;
    while start.elapsed() < Duration::from_secs(23) {
        if ensure_exited().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("old worker exit not confirmed; no takeover".into())
}
fn start(expected: &str) -> Result<()> {
    if timer::runtime(&path())?.is_none() {
        ensure_exited()?;
        timer::launch(&path())?;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match verify(expected) {
            Ok(_) => return Ok(()),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(150)),
        }
    }
}
impl Switch {
    pub(super) fn plan(
        target: &hosts::Target,
        changes: &mut Vec<Change>,
        dry: bool,
    ) -> Result<Option<Self>> {
        let home = config::home_dir();
        if target.vault
            != home
                .join(".pi/agent/lmemory")
                .canonicalize()
                .unwrap_or_else(|_| home.join(".pi/agent/lmemory"))
            || target.state != home.join(".local/state/lmemory")
            || config::cache_dir() != home.join(".cache/lmemory")
            || env::var_os("LMEMORY_SHARED_SOCKET").is_some()
        {
            return Err("invalid shared scope, use standalone stdio".into());
        }
        let dir = bridge::root();
        if dir.try_exists()? {
            let meta = fs::symlink_metadata(&dir)?;
            if !meta.is_dir()
                || meta.mode() & 0o077 != 0
                || meta.uid() != unsafe { libc::geteuid() }
            {
                return Err("unsafe service directory".into());
            }
        }
        let original = read(&path())?;
        let mut spec = if let Some(bytes) = &original {
            serde_json::from_slice(&timer::plist(bytes, "json")?)?
        } else {
            json!({"Label":LABEL,"WorkingDirectory":dir,"KeepAlive":true,"RunAtLoad":true,
              "ThrottleInterval":3,"StandardErrorPath":dir.join("service.log"),
              "EnvironmentVariables":{"HOME":home,"LMEMORY_AUTO_SKILL_SYNC":"0",
                "PATH":format!("{}/.local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin",home.display())}})
        };
        let argv = json!([target.bin, "shared", "serve"]);
        let mut previous_client = None;
        if original.is_some() {
            if spec["Label"] != LABEL || spec.get("Program").is_some() || spec["Disabled"] == true {
                return Err("unmanaged shared declaration".into());
            }
            if spec["ProgramArguments"] != argv {
                let old: Vec<String> = serde_json::from_value(spec["ProgramArguments"].clone())?;
                let [py, isolated, client, serve] = old.as_slice() else {
                    return Err("unknown shared launcher".into());
                };
                if isolated != "-I"
                    || Path::new(client) != path_for_client()
                    || serve != "serve"
                    || !Path::new(py).is_file()
                {
                    return Err("cannot verify the legacy service".into());
                }
                let bytes = read(&path_for_client())?.ok_or("missing old shared client")?;
                if !bytes
                    .windows(b"drain_version".len())
                    .any(|s| s == b"drain_version")
                {
                    return Err("legacy service lacks a safe restart lease".into());
                }
                previous_client = Some(sha256_hex(&bytes));
            }
        }
        let vars = spec["EnvironmentVariables"]
            .as_object_mut()
            .ok_or("invalid launch environment")?;
        for (key, p) in [
            ("HOME", &home),
            ("LMEMORY_STATE_DIR", &target.state),
            ("LMEMORY_VAULT", &target.vault),
            ("OBSIDIAN_VAULT", &target.vault),
            ("LMEMORY_CACHE_DIR", &config::cache_dir()),
        ] {
            if let Some(old) = vars.get(key) {
                let actual =
                    config::expand_tilde(old.as_str().ok_or("invalid service environment")?);
                if actual != *p && actual.canonicalize()? != p.canonicalize()? {
                    return Err(format!("incompatible {key}").into());
                }
            }
        }
        let previous_engine = vars
            .get("LMEMORY_SHARED_ENGINE")
            .map(|v| {
                v.as_str()
                    .map(config::expand_tilde)
                    .ok_or("invalid shared engine")
            })
            .transpose()?
            .unwrap_or_else(|| target.bin.clone());
        let alternate = home.join(".local/share/lmemory/bin").join(exe_name());
        if previous_engine != target.bin && previous_engine != alternate {
            return Err("custom shared engine preserved".into());
        }
        vars.insert("LMEMORY_SHARED_ENGINE".into(), json!(target.bin));
        vars.insert("LMEMORY_STATE_DIR".into(), json!(target.state));
        spec["ProgramArguments"] = argv;
        let new = sha256_hex(&fs::read(env::current_exe()?)?);
        let old = if !dry && timer::runtime(&path())?.is_some() {
            if original.is_none() {
                return Err("unrecognized running service".into());
            }
            let digest =
                sha256_hex(&read(&previous_engine)?.ok_or("previous shared binary missing")?);
            verify(&digest)?;
            Some(digest)
        } else {
            None
        };
        if let Some(prior) = read(&alternate)? {
            if installed_bin() != alternate
                && (old.as_ref() == Some(&sha256_hex(&prior))
                    || read(&target.bin)?.as_ref() == Some(&prior))
            {
                change(
                    changes,
                    alternate,
                    Some(prior),
                    fs::read(env::current_exe()?)?,
                    0o700,
                )?;
            } else if previous_engine == alternate && sha256_hex(&prior) != new {
                return Err("cannot verify old shared executable".into());
            }
        }
        let content = timer::plist(&serde_json::to_vec(&spec)?, "xml1")?;
        change(changes, path(), original, content, 0o600)?;
        if changes.is_empty() && (dry || old.as_ref() == Some(&new)) {
            return Ok(None);
        }
        Ok(Some(Self {
            first_client: changes.len(),
            old,
            new,
            previous_client,
        }))
    }

    pub(super) fn suspend(&self, v: &Path, rollback: bool) -> Result<()> {
        bridge::verify_scope(v)?;
        if let Some(ref hash) = self.previous_client {
            if read(&path_for_client())?
                .as_deref()
                .map(sha256_hex)
                .as_ref()
                != Some(hash)
            {
                return Err("legacy client changed".into());
            }
        }
        if timer::runtime(&path())?.is_some() {
            let expected = if rollback {
                &self.new
            } else {
                self.old.as_ref().ok_or("unexpected service owner")?
            };
            stop(expected)?;
        } else if !rollback && self.old.is_some() {
            return Err("service changed before takeover".into());
        }
        ensure_exited()?;
        Ok(())
    }
    pub(super) fn resume(&self, rollback: bool) -> Result<()> {
        let target = if rollback {
            self.old.as_ref()
        } else {
            Some(&self.new)
        };
        if let Some(digest) = target {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(bridge::root())?;
            start(digest)?;
        }
        Ok(())
    }
}
