//! Convert only an existing scheduler entry. Retain identity, time, logs and permissions.
use super::*;

#[cfg(target_os = "macos")]
pub(super) fn plist(bytes: &[u8], format: &str) -> Result<Vec<u8>> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new("/usr/bin/plutil")
        .args(["-convert", format, "-o", "-", "--", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.take().ok_or("plutil stdin")?.write_all(bytes)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err("invalid managed launch agent".into());
    }
    Ok(out.stdout)
}

#[cfg(target_os = "macos")]
pub(super) fn domain() -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata(config::home_dir())?.uid();
    let actual = Command::new("/usr/bin/id").arg("-u").output()?;
    if !actual.status.success() || std::str::from_utf8(&actual.stdout)?.trim() != uid.to_string() {
        return Err("home and process ownership differ".into());
    }
    Ok(format!("gui/{uid}"))
}

#[cfg(target_os = "macos")]
pub(super) fn runtime(path: &Path) -> Result<Option<String>> {
    let label = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("invalid launch agent name")?;
    let out = Command::new("/bin/launchctl")
        .args(["print", &format!("{}/{label}", domain()?)])
        .output()?;
    if !out.status.success() {
        let diagnostic = String::from_utf8_lossy(&out.stderr);
        if diagnostic.contains("Could not find service")
            || diagnostic.contains("could not find service")
            || out.status.code() == Some(113)
        {
            return Ok(None);
        }
        return Err(format!("cannot verify {label} service state").into());
    }
    let text = String::from_utf8(out.stdout)?;
    if !text.lines().any(|l| {
        l.trim()
            .strip_prefix("path = ")
            .is_some_and(|v| Path::new(v) == path)
    }) {
        return Err("another launch agent owns this label".into());
    }
    Ok(Some(text))
}

#[cfg(target_os = "macos")]
pub(super) fn unload(path: &Path) -> Result<()> {
    if !Command::new("/bin/launchctl")
        .arg("bootout")
        .arg(domain()?)
        .arg(path)
        .status()?
        .success()
    {
        return Err("could not unload existing agent; check launchctl".into());
    }
    for _ in 0..50 {
        if runtime(path)?.is_none() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("agent unload not confirmed; no takeover".into())
}

#[cfg(target_os = "macos")]
pub(super) fn launch(path: &Path) -> Result<()> {
    if !Command::new("/bin/launchctl")
        .arg("bootstrap")
        .arg(domain()?)
        .arg(path)
        .status()?
        .success()
        || runtime(path)?.is_none()
    {
        return Err("launch agent not activated".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn migrate(
    target: &hosts::Target,
    list: &mut Vec<Change>,
    _dry: bool,
) -> Result<Option<Task>> {
    let base = config::home_dir().join("Library/LaunchAgents");
    let mut found = false;
    for (label, intra) in [
        ("local.dsh-lmemory.daily-evolution", false),
        ("local.lmemory.intraday-capture", true),
    ] {
        let path = base.join(format!("{label}.plist"));
        let Some(original) = read(&path)? else {
            continue;
        };
        let mut doc: serde_json::Value = serde_json::from_slice(&plist(&original, "json")?)?;
        if doc["Label"] != label || doc.get("Program").is_some() || doc["Disabled"] == true {
            return Err("unmanaged or disabled launch agent".into());
        }
        let env = doc["EnvironmentVariables"]
            .as_object_mut()
            .ok_or("missing scheduling environment")?;
        let mut bound = false;
        for (key, expected) in [
            ("LMEMORY_VAULT", &target.vault),
            ("OBSIDIAN_VAULT", &target.vault),
            ("LMEMORY_STATE_DIR", &target.state),
        ] {
            if let Some(var) = env.get(key) {
                let root = Path::new(var.as_str().ok_or("invalid timer binding")?);
                if !root.is_absolute() || root.canonicalize()? != expected.canonicalize()? {
                    return Err("separate timer target".into());
                }
                bound |= key != "LMEMORY_STATE_DIR";
            }
        }
        if !bound {
            return Err("no recorded timer vault".into());
        }
        env.insert("LMEMORY_STATE_DIR".into(), json!(target.state));
        env.insert("LMEMORY_RUST_BIN".into(), json!(target.bin));
        env.remove("LMEMORY_ROUTER");
        let args: Vec<String> = serde_json::from_value(doc["ProgramArguments"].clone())?;
        let script = if intra {
            "intraday_capture.py"
        } else {
            "run.sh"
        };
        let legacy = |arg: &str| {
            Path::new(arg).is_absolute()
                && Path::new(arg).ends_with(format!("extras/host-daily-evolution/{script}"))
        };
        let next = if intra {
            json!([target.bin, "import", "--intraday"])
        } else {
            json!([target.bin, "daily-evolution", "--if-due"])
        };
        let ours = match args.as_slice() {
            [p] if !intra => legacy(p),
            [p, flag] if !intra => legacy(p) && flag == "--if-due",
            [py, p] if intra => {
                Path::new(py)
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|s| s.starts_with("python"))
                    && legacy(p)
            }
            _ => false,
        };
        if !ours && doc["ProgramArguments"] != next {
            return Err("custom timer preserved".into());
        }
        doc["ProgramArguments"] = next;
        let body = plist(&serde_json::to_vec(&doc)?, "xml1")?;
        if serde_json::from_slice::<serde_json::Value>(&plist(&body, "json")?)? != doc {
            return Err("timer did not round-trip".into());
        }
        change(list, path, Some(original), body, 0o600)?;
        found = true;
    }
    if !found {
        return Err("no existing daily or intraday timer to migrate".into());
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
pub(super) fn migrate(
    target: &hosts::Target,
    list: &mut Vec<Change>,
    _dry: bool,
) -> Result<Option<Task>> {
    let base = config::home_dir().join(".config/systemd/user");
    let path = base.join("dsh-lmemory-daily.service");
    if !base.join("dsh-lmemory-daily.timer").is_file() || !path.is_file() {
        return migrate_cron(target);
    }
    let original = fs::read_to_string(&path)?;
    let mut n = 0;
    let mut bound = false;
    let mut updated = String::new();
    for ln in original.lines() {
        if let Some(value) = ln.strip_prefix("Environment=") {
            let value = value.trim_matches('"');
            if let Some((name, value)) = value.split_once('=') {
                let expected = match name {
                    "OBSIDIAN_VAULT" | "LMEMORY_VAULT" => {
                        bound = true;
                        Some(&target.vault)
                    }
                    "LMEMORY_STATE_DIR" => Some(&target.state),
                    _ => None,
                };
                if let Some(expected) = expected {
                    let actual = Path::new(value.trim_matches('"'));
                    if actual != expected && actual.canonicalize()? != expected.canonicalize()? {
                        return Err("separate timer binding".into());
                    }
                }
            }
        }
        if ln.starts_with("EnvironmentFile=") {
            return Err("cannot verify external scheduling environment".into());
        }
        if ln.starts_with("Environment=LMEMORY_ROUTER=") {
            continue;
        }
        if let Some(old) = ln.strip_prefix("ExecStart=") {
            let words = shlex::split(old).ok_or("invalid service command")?;
            let expected = format!(
                "\"{}\" --vault \"{}\" --state-dir \"{}\" daily-evolution --if-due",
                target.bin.display(),
                target.vault.display(),
                target.state.display()
            );
            if !matches!(words.as_slice(),[sh,p] if sh=="/bin/sh" && Path::new(p).ends_with("extras/host-daily-evolution/run.sh"))
                && !matches!(words.as_slice(), [bin,cmd,due] if Path::new(bin)==target.bin && cmd=="daily-evolution" && due=="--if-due")
                && old != expected
            {
                return Err("custom service preserved".into());
            }
            if [&target.bin, &target.vault, &target.state].iter().any(|p| {
                p.to_string_lossy()
                    .contains(['"', '\\', '$', '%', '\n', '\r'])
            }) {
                return Err("unsafe service path".into());
            }
            updated.push_str(&format!("ExecStart={expected}\n"));
            n += 1;
        } else {
            updated.push_str(ln);
            updated.push('\n');
        }
    }
    if n != 1 || !bound {
        return Err("invalid managed service".into());
    }
    change(
        list,
        path,
        Some(original.into_bytes()),
        updated.into_bytes(),
        0o600,
    )?;
    Ok(None)
}

// Cron and Task Scheduler do not expose a writable declaration file. Record the
// single managed command, never a copy of unrelated jobs or their environment.
#[derive(Serialize, Deserialize)]
pub(super) struct Task {
    before: String,
    after: String,
}

#[cfg(target_os = "linux")]
fn cron() -> Result<(String, String)> {
    let out = Command::new("crontab").arg("-l").output()?;
    if !out.status.success() {
        return Err("cannot read user crontab".into());
    }
    let text = String::from_utf8(out.stdout)?;
    let rows: Vec<_> = text
        .lines()
        .filter(|l| l.ends_with("# dsh-lmemory-daily"))
        .collect();
    if rows.len() != 1 {
        return Err("expected one existing Lmemory job".into());
    }
    let row = rows[0].to_owned();
    Ok((text, row))
}
#[cfg(target_os = "linux")]
fn migrate_cron(target: &hosts::Target) -> Result<Option<Task>> {
    let (_, before) = cron()?;
    let Some((prefix, rest)) = before.split_once("OBSIDIAN_VAULT=") else {
        return Err("unrecognized schedule".into());
    };
    let (head, _) = rest
        .split_once(" >>")
        .ok_or("no verified cron log target")?;
    let words = shlex::split(head).ok_or("invalid cron quoting")?;
    if prefix.contains("LMEMORY_VAULT=")
        || prefix.contains("LMEMORY_STATE_DIR=")
        || prefix.trim().starts_with('#')
        || words.len() < 3
        || Path::new(&words[0]).canonicalize()? != target.vault.canonicalize()?
        || !words[1].starts_with("LMEMORY_KEYS_ENV=")
    {
        return Err("unrecognized or different cron target".into());
    }
    let action = shlex::try_join([
        target.bin.to_str().ok_or("invalid engine")?,
        "--vault",
        target.vault.to_str().ok_or("invalid vault")?,
        "--state-dir",
        target.state.to_str().ok_or("invalid state")?,
        "daily-evolution",
    ])?;
    if action.contains(['%', '\n', '\r']) {
        return Err("unsupported cron path".into());
    }
    if words[2..] == shlex::split(&action).ok_or("invalid cron command")? {
        return Ok(None);
    }
    let legacy = match &words[2..] {
        [script] if Path::new(script).ends_with("extras/host-daily-evolution/run.sh") => {
            format!("'{script}'")
        }
        [bin, cmd] if Path::new(bin) == target.bin && cmd == "daily-evolution" => {
            format!("'{bin}' daily-evolution")
        }
        _ => return Err("unknown cron action".into()),
    };
    if !head.ends_with(&legacy) {
        return Err("custom cron action".into());
    }
    let after = before.replacen(&format!(" {legacy} >>"), &format!(" {action} >>"), 1);
    if after == before {
        return Err("unexpected cron syntax".into());
    }
    Ok(Some(Task { before, after }))
}
#[cfg(windows)]
fn task_command() -> Result<String> {
    let out = Command::new("schtasks.exe")
        .args(["/Query", "/TN", "Lmemory daily evolution", "/XML"])
        .output()?;
    if !out.status.success() {
        return Err("no existing Lmemory daily task".into());
    }
    let xml = if out.stdout.contains(&0) {
        String::from_utf16(
            &out.stdout
                .chunks_exact(2)
                .map(|n| u16::from_le_bytes([n[0], n[1]]))
                .collect::<Vec<_>>(),
        )?
    } else {
        String::from_utf8(out.stdout)?
    };
    if xml.matches("<Exec>").count() != 1 || xml.contains("<Enabled>false</Enabled>") {
        return Err("disabled or custom task".into());
    }
    let field = |name: &str| -> Result<String> {
        let raw = xml
            .split_once(&format!("<{name}>"))
            .and_then(|(_, s)| s.split_once(&format!("</{name}>")))
            .ok_or("invalid task declaration")?
            .0;
        Ok(raw
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"))
    };
    Ok(format!("\"{}\" {}", field("Command")?, field("Arguments")?))
}
#[cfg(windows)]
pub(super) fn migrate(
    target: &hosts::Target,
    _list: &mut Vec<Change>,
    _dry: bool,
) -> Result<Option<Task>> {
    let before = task_command()?;
    let log = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is missing")?)
        .join("dsh-lmemory/daily.log");
    let after = format!(
        "\"{}\" --vault \"{}\" --state-dir \"{}\" daily-evolution --task-log \"{}\"",
        target.bin.display(),
        target.vault.display(),
        target.state.display(),
        log.display()
    );
    if before == after {
        return Ok(None);
    }
    if before.contains("LMEMORY_VAULT=")
        || before.contains("LMEMORY_STATE_DIR=")
        || !before.contains("extras\\host-daily-evolution\\run.py\"")
        || !before.contains(&format!("\"OBSIDIAN_VAULT={}\"", target.vault.display()))
    {
        return Err("unrecognized scheduled task, preserved".into());
    }
    Ok(Some(Task { before, after }))
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn migrate(
    _target: &hosts::Target,
    _list: &mut Vec<Change>,
    _dry: bool,
) -> Result<Option<Task>> {
    Err("schedule migration unavailable on this platform".into())
}

impl Task {
    pub(super) fn replace(&self, rollback: bool) -> Result<()> {
        let (from, to) = if rollback {
            (&self.after, &self.before)
        } else {
            (&self.before, &self.after)
        };
        #[cfg(target_os = "linux")]
        {
            use std::{io::Write, process::Stdio};
            let (all, current) = cron()?;
            if &current == to {
                return Ok(());
            }
            if &current != from || to.contains(['\n', '\r']) {
                return Err("cron changed, preserved".into());
            }
            let new = all
                .lines()
                .map(|l| if l == current { to.as_str() } else { l })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            let mut child = Command::new("crontab")
                .arg("-")
                .stdin(Stdio::piped())
                .spawn()?;
            child
                .stdin
                .take()
                .ok_or("no crontab input")?
                .write_all(new.as_bytes())?;
            if !child.wait()?.success() || cron()?.0 != new {
                return Err("crontab change not confirmed".into());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let current = task_command()?;
            if &current == to {
                return Ok(());
            }
            if &current != from {
                return Err("scheduled task changed, preserved".into());
            }
            if !Command::new("schtasks.exe")
                .args(["/Change", "/TN", "Lmemory daily evolution", "/TR", to])
                .status()?
                .success()
                || &task_command()? != to
            {
                return Err("scheduled task change not confirmed".into());
            }
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (from, to);
            Err("unsupported scheduler receipt".into())
        }
    }
}

pub(super) fn active(path: &Path) -> Result<bool> {
    #[cfg(target_os = "macos")]
    if matches!(
        path.file_name().and_then(|v| v.to_str()),
        Some("local.dsh-lmemory.daily-evolution.plist" | "local.lmemory.intraday-capture.plist")
    ) {
        return Ok(runtime(path)?.is_some());
    }
    let _ = path;
    Ok(false)
}

pub(super) fn reload(path: &Path, was_active: bool, recovery: bool) -> Result<()> {
    let _ = (was_active, recovery);
    #[cfg(target_os = "macos")]
    {
        if !matches!(
            path.file_name().and_then(|f| f.to_str()),
            Some(
                "local.dsh-lmemory.daily-evolution.plist" | "local.lmemory.intraday-capture.plist"
            )
        ) {
            return Ok(());
        }
        if !was_active {
            return Ok(());
        }
        if let Some(info) = runtime(path)? {
            if info.lines().any(|s| s.trim().starts_with("pid = ")) {
                return Err("scheduled job busy; retry when idle".into());
            }
            unload(path)?;
            launch(path)?;
        } else if recovery {
            launch(path)?;
        } else {
            return Err("scheduled task changed before reload".into());
        }
    }
    #[cfg(target_os = "linux")]
    if path
        .file_name()
        .is_some_and(|s| s == "dsh-lmemory-daily.service")
        && !Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status()?
            .success()
    {
        return Err("could not reload user units".into());
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = path;
    Ok(())
}
