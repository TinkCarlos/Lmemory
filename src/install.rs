//! Native install and recovery. The journal never contains user configuration bodies.
mod hosts;
#[cfg(target_os = "macos")]
mod service;
mod timer;
use crate::config::{self, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn exe_name() -> &'static str {
    if cfg!(windows) {
        "lmemory.exe"
    } else {
        "lmemory"
    }
}
fn installed_bin() -> PathBuf {
    config::home_dir().join(".local/bin").join(exe_name())
}
fn journal_root() -> PathBuf {
    config::state_dir().join("native-install")
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(fs::read(path)?)),
        Ok(_) => Err(format!("not a regular file: {}", path.display()).into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    before: Option<String>,
    after: String,
    mode: u32,
    #[serde(default)]
    was_active: bool,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    id: String,
    apps: Vec<String>,
    vault: PathBuf,
    files: Vec<Entry>,
    complete: bool,
    task: Option<timer::Task>,
    #[cfg(target_os = "macos")]
    service: Option<service::Switch>,
}

fn save(history: &[Batch]) -> Result<()> {
    crate::import::write_verified(
        &journal_root().join("changes.json"),
        &serde_json::to_vec_pretty(history)?,
    )?;
    Ok(())
}

fn backup_path(id: &str, index: usize) -> Result<PathBuf> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid recovery batch".into());
    }
    Ok(journal_root().join(id).join(index.to_string()))
}

fn guard_writers(vault: &Path) -> Result<Vec<config::FileGuard>> {
    let mut guards = vec![];
    let mut reserve = |name: &str| -> Result<()> {
        guards.push(
            config::try_acquire_named_lock(name)?.ok_or("an independent publisher is running")?,
        );
        Ok(())
    };
    for name in [
        "live-events",
        "import",
        "history-worker",
        "model-channel",
        "model-usage",
        "cli",
        "capture-policy",
    ] {
        reserve(name)?;
    }
    reserve(&format!("nightly-{}", config::vault_lock_key(vault)))?;
    let live = config::vault_state_dir(vault).join("live");
    if live.try_exists()? {
        for e in fs::read_dir(live)? {
            let p = e?.path();
            let Some(id) = p
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            else {
                continue;
            };
            match p.extension().and_then(|s| s.to_str()) {
                Some("json") => reserve(&format!("live-{id}"))?,
                Some("reflect") => reserve(&format!("review-live-{id}"))?,
                _ => {}
            }
        }
    }
    Ok(guards)
}

impl Batch {
    fn restore(&self, dry: bool) -> Result<()> {
        // The same admission guards must cover validation *and* every old entry
        // becoming callable again, even when this batch only changed a scheduler.
        let _writers = if dry {
            None
        } else {
            Some(guard_writers(&self.vault)?)
        };
        if self.task.is_some()
            || self
                .files
                .iter()
                .any(|e| e.before.is_some() && e.path != config::vault_file())
        {
            crate::import::privacy::check_rollback(&self.vault)?;
        }
        let mut modified = false;
        for entry in &self.files {
            let current = read(&entry.path)?.as_deref().map(sha256_hex);
            if current != entry.before {
                if current.as_ref() != Some(&entry.after) {
                    return Err(format!("user edits preserved at {}", entry.path.display()).into());
                }
                modified = true;
            }
        }
        if dry {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        let _held = if let Some(s) = &self.service {
            if modified || self.complete {
                Some(s.suspend(&self.vault, true)?)
            } else {
                None
            }
        } else {
            None
        };
        let _ = modified;
        let mut conflicts = Vec::new();
        if let Some(task) = &self.task {
            if !dry {
                task.replace(true)?;
            }
        }
        for (i, e) in self.files.iter().enumerate().rev() {
            let current = read(&e.path)?.as_deref().map(sha256_hex);
            let reload = backup_path(&self.id, i)?.with_extension("reload");
            let pending = read(&reload)?;
            if pending.as_ref().is_some_and(|b| b != e.after.as_bytes()) {
                return Err("invalid reload marker".into());
            }
            if current == e.before {
                if pending.is_some() || !self.complete {
                    timer::reload(&e.path, e.was_active, true)?;
                    if let Some(bytes) = pending {
                        config::remove_verified(&reload, &sha256_hex(&bytes))?;
                    }
                }
                continue;
            }
            if current.as_ref() != Some(&e.after) {
                conflicts.push(e.path.display().to_string());
                continue;
            }
            let scheduled = e.was_active
                || e.path
                    .file_name()
                    .is_some_and(|s| s == "dsh-lmemory-daily.service");
            if scheduled && pending.is_none() {
                if self.complete && e.was_active && !timer::active(&e.path)? {
                    return Err("schedule activation changed outside installer".into());
                }
                config::install_file(&reload, None, e.after.as_bytes(), 0o600)?;
            }
            if let Some(hash) = &e.before {
                let original = read(&backup_path(&self.id, i)?)?.ok_or("missing managed backup")?;
                if sha256_hex(&original) != *hash {
                    return Err("backup verification failed".into());
                }
                if !dry {
                    config::install_file(&e.path, Some(&e.after), &original, e.mode)?;
                }
            } else if !dry {
                config::remove_verified(&e.path, &e.after)?;
            }
            if !dry {
                timer::reload(&e.path, e.was_active, true)?;
                if scheduled {
                    config::remove_verified(&reload, &sha256_hex(e.after.as_bytes()))?;
                }
            }
            if !dry && read(&e.path)?.as_deref().map(sha256_hex) != e.before {
                return Err("rollback verification failed".into());
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(s) = &self.service {
            s.resume(true)?;
        }
        if !conflicts.is_empty() {
            return Err(format!("user edits preserved; inspect: {}", conflicts.join(", ")).into());
        }
        Ok(())
    }
}

struct Change {
    path: PathBuf,
    before: Option<Vec<u8>>,
    next: Vec<u8>,
    mode: u32,
}
fn change(
    list: &mut Vec<Change>,
    path: PathBuf,
    before: Option<Vec<u8>>,
    next: Vec<u8>,
    mode: u32,
) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        || path.to_string_lossy().contains(['\r', '\n', '\0'])
    {
        return Err("invalid managed path".into());
    }
    if before.as_ref() != Some(&next) {
        if list.iter().any(|c| c.path == path) {
            return Err("overlapping host settings".into());
        }
        list.push(Change {
            path,
            before,
            next,
            mode,
        });
    }
    Ok(())
}

fn apply(
    changes: Vec<Change>,
    history: &mut Vec<Batch>,
    apps: Vec<String>,
    vault: PathBuf,
    task: Option<timer::Task>,
    timer_guard: Option<config::FileGuard>,
    #[cfg(target_os = "macos")] service: Option<service::Switch>,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    let service_change = service.is_some();
    #[cfg(not(target_os = "macos"))]
    let service_change = false;
    if changes.is_empty() && task.is_none() && !service_change {
        return Ok(());
    }
    let id = chrono::Utc::now()
        .timestamp_nanos_opt()
        .ok_or("clock unavailable")?
        .to_string();
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(journal_root())?;
    if journal_root().is_symlink() {
        return Err("invalid install state".into());
    }
    builder.recursive(false).create(journal_root().join(&id))?;
    let mut files = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        #[cfg(unix)]
        let mode = if c.before.is_some() {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&c.path)?.permissions().mode() & 0o777
        } else {
            c.mode
        };
        #[cfg(not(unix))]
        let mode = c.mode;
        if let Some(content) = &c.before {
            config::install_file(&backup_path(&id, i)?, None, content, 0o600)?;
        }
        files.push(Entry {
            path: c.path.clone(),
            before: c.before.as_deref().map(sha256_hex),
            after: sha256_hex(&c.next),
            was_active: timer::active(&c.path)?,
            mode,
        });
    }
    history.push(Batch {
        id,
        files,
        apps,
        vault,
        complete: false,
        task,
        #[cfg(target_os = "macos")]
        service,
    });
    save(history)?;
    let result = (|| -> Result<()> {
        let batch = history.last().ok_or("missing install journal")?;
        #[cfg(target_os = "macos")]
        let _held = if let Some(s) = &batch.service {
            let writers = guard_writers(&batch.vault)?;
            s.suspend(&batch.vault, false)?;
            Some(writers)
        } else {
            None
        };
        for (n, (entry, c)) in batch.files.iter().zip(&changes).enumerate() {
            #[cfg(target_os = "macos")]
            if let Some(s) = batch.service.as_ref().filter(|s| s.first_client == n) {
                s.resume(false)?;
            }
            let _ = n;
            config::install_file(&c.path, entry.before.as_deref(), &c.next, c.mode)?;
            if read(&c.path)?.as_ref() != Some(&c.next) {
                return Err(format!("readback failed at {}", c.path.display()).into());
            }
            if c.path == installed_bin() {
                let response = Command::new(&c.path).arg("--version").output()?;
                if !response.status.success()
                    || String::from_utf8(response.stdout)?.trim()
                        != format!("lmemory {}", config::VERSION)
                {
                    return Err("installed engine failed its version check".into());
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(s) = batch
            .service
            .as_ref()
            .filter(|s| s.first_client == changes.len())
        {
            s.resume(false)?;
        }
        for entry in &batch.files {
            timer::reload(&entry.path, entry.was_active, false)?;
        }
        if let Some(task) = &history.last().unwrap().task {
            task.replace(false)?;
        }
        history.last_mut().unwrap().complete = true;
        save(history)
    })();
    // Recovery must take the full writer set, including the nightly guard.
    drop(timer_guard);
    if let Err(e) = result {
        history
            .last()
            .unwrap()
            .restore(false)
            .map_err(|roll| format!("{e}; rollback requires attention: {roll}"))?;
        history.pop();
        save(history)?;
        return Err(e);
    }
    Ok(())
}

// Packaged text is inert except for the translator loaded by OpenCode itself.
// Only replace a version we installed, or the exact previous shipped template.
fn client_files(
    app: &str,
    target: &hosts::Target,
    history: &[Batch],
    changes: &mut Vec<Change>,
) -> Result<()> {
    let home = config::home_dir();
    let mut put = |path: PathBuf, text: &str, legacy: &str| -> Result<()> {
        if changes
            .iter()
            .any(|c| c.path == path && c.next == text.as_bytes())
        {
            return Ok(());
        }
        let old = read(&path)?;
        if old.as_deref() == Some(text.as_bytes()) {
            return Ok(());
        }
        if let Some(b) = &old {
            let digest = sha256_hex(b);
            if digest != legacy
                && !history
                    .iter()
                    .rev()
                    .flat_map(|h| &h.files)
                    .find(|e| e.path == path)
                    .is_some_and(|e| e.after == digest)
            {
                return Err(format!(
                    "preserving unrecognized or edited client file: {}",
                    path.display()
                )
                .into());
            }
        }
        change(changes, path, old, text.as_bytes().to_vec(), 0o600)
    };
    match app {
        "codex" | "pi" => {
            let root = if app == "codex" {
                env::var_os("LMEMORY_SKILL_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".agents/skills/lmemory"))
            } else {
                hosts::paths(app)?
                    .0
                    .parent()
                    .ok_or("invalid Pi directory")?
                    .join("skills/lmemory")
            };
            if root.is_symlink() {
                let canonical = home.join(".agents/skills/lmemory");
                if app == "pi"
                    && root.canonicalize()? == canonical.canonicalize()?
                    && !canonical.is_symlink()
                {
                    return put(
                        canonical.join("SKILL.md"),
                        include_str!("../skill/lmemory/SKILL.md"),
                        "7cf36a80620fc167e1b5a321ed948e42ed17059ad749791dbcb6f12437db1e48",
                    );
                }
                return Err("custom Skill link preserved".into());
            }
            put(
                root.join("SKILL.md"),
                include_str!("../skill/lmemory/SKILL.md"),
                "7cf36a80620fc167e1b5a321ed948e42ed17059ad749791dbcb6f12437db1e48",
            )?;
        }
        "antigravity" => put(
            home.join(".gemini/config/skills/lmemory/SKILL.md"),
            include_str!("../plugin/skills/lmemory/SKILL.md"),
            "1b0b9b0d85afc5409fc195c8f8f242ea07a2b6eadc72e07aee7c8c0aafd7172f",
        )?,
        "cursor" => {
            let rules = home.join(".cursor/rules");
            put(
                rules.join("lmemory.mdc"),
                include_str!("../extras/cursor/lmemory.mdc"),
                "20481c26411e36ecd25ab7ab8f4365e0250cd8f9f26b1ab1f04d3cd723e008c9",
            )?;
            put(
                rules.join("lmemory-ask-product.mdc"),
                include_str!("../extras/cursor/lmemory-ask-product.mdc"),
                "69264f690cd8f59114b034ad9cc19bed5cf7692222dbc87a90552aca0d78fde7",
            )?;
        }
        "opencode" => {
            let root = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            let script = include_str!("../scripts/lmemory-opencode.mjs");
            let mut text = String::new();
            for line in script.lines() {
                if line.starts_with("const bin = ") {
                    text.push_str(&format!("const bin = {};", json!(target.bin)));
                } else if line.starts_with("const vault = ") {
                    text.push_str(&format!("const vault = {};", json!(target.vault)));
                } else if line.contains("...process.env, LMEMORY_AUTO_SKILL_SYNC:") {
                    text.push_str(&line.replace(
                        "...process.env,",
                        &format!(
                            "...process.env, LMEMORY_STATE_DIR: {},",
                            json!(target.state)
                        ),
                    ));
                } else {
                    text.push_str(line);
                }
                text.push('\n');
            }
            put(root.join("opencode/plugins/lmemory-capture.js"), &text, "")?;
        }
        _ => {}
    }
    Ok(())
}

fn configure(cmd: &str, v: Option<&Path>, args: &[String]) -> Result<()> {
    if cmd == "host-config" {
        return hosts::from_stdin();
    }
    let dry = args.iter().any(|s| s == "--dry-run");
    let _guard = if dry {
        None
    } else {
        Some(config::try_acquire_named_lock("native-install")?.ok_or("installation busy")?)
    };
    let mut history: Vec<Batch> = match read(&journal_root().join("changes.json"))? {
        Some(raw) => serde_json::from_slice(&raw)?,
        None => Vec::new(),
    };
    if matches!(cmd, "uninstall" | "rollback") {
        if args.iter().any(|s| s != "--dry-run") {
            return Err("only --dry-run is valid during recovery".into());
        }
        let mut count = 0;
        while let Some(last) = history.last() {
            last.restore(dry)?;
            count += 1;
            history.pop();
            if !dry {
                save(&history)?;
            }
            if cmd == "rollback" || dry {
                break;
            }
        }
        println!(
            "{}",
            json!({"operation":cmd,"batches":count,"dry_run":dry,"vault_preserved":true})
        );
        return Ok(());
    }
    if history.last().is_some_and(|r| !r.complete) {
        return Err("interrupted installation; run lmemory rollback before retrying".into());
    }
    let mut vault = v.map(Path::to_owned).or_else(|| config::vault_path(None));
    let mut apps = history.last().map(|h| h.apps.clone()).unwrap_or_default();
    let mut lang = config::env_lang().to_owned();
    let mut timer = false;
    #[cfg(target_os = "macos")]
    let mut shared = service::path().try_exists()?;
    #[cfg(not(target_os = "macos"))]
    let shared = false;
    let mut args = args.iter();
    while let Some(option) = args.next() {
        match option.as_str() {
            "--apps" | "--connect" => {
                apps = args
                    .next()
                    .ok_or("missing apps")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .collect()
            }
            "--lang" => lang = args.next().ok_or("missing language")?.clone(),
            "--vault" => vault = Some(config::expand_tilde(args.next().ok_or("missing vault")?)),
            "--dry-run" => {}
            "--timer" => timer = true,
            #[cfg(target_os = "macos")]
            "--shared" => shared = true,
            _ => return Err(format!("invalid install option: {option}").into()),
        }
    }
    if !matches!(lang.as_str(), "zh" | "en") {
        return Err("use --lang en or --lang zh".into());
    }
    let selected = apps.clone();
    if shared {
        for &app in hosts::HOSTS {
            let (path, _) = hosts::paths(app)?;
            if let Some(b) = read(&path)? {
                let raw = std::str::from_utf8(&b)?;
                if hosts::registered(app, raw)? {
                    apps.push(app.to_owned());
                }
            }
        }
    }
    apps.sort();
    apps.dedup();
    let home = config::home_dir();
    let vault = vault.unwrap_or_else(|| home.join(".pi/agent/lmemory"));
    if !home.is_absolute()
        || !vault.is_absolute()
        || vault
            .components()
            .any(|p| p == std::path::Component::ParentDir)
        || vault
            .to_str()
            .is_none_or(|s| s.contains(['\n', '\r', '\0']))
    {
        return Err("absolute home and vault paths required".into());
    }
    let vault = if vault.try_exists()? {
        vault.canonicalize()?
    } else {
        vault
    };
    let pointer = config::vault_file();
    let old = read(&pointer)?;
    let recorded = std::str::from_utf8(old.as_deref().unwrap_or_default())?.trim();
    if !recorded.is_empty()
        && config::expand_tilde(recorded)
            .canonicalize()
            .unwrap_or_else(|_| config::expand_tilde(recorded))
            != vault
    {
        return Err(
            "different recorded vault; preserve it and explicitly migrate all clients together"
                .into(),
        );
    }
    let exe = env::current_exe()?;
    let bin = installed_bin();
    let bytes = fs::read(&exe)?;
    let prior = read(&bin)?;
    if let Some(old) = prior.as_ref().filter(|b| **b != bytes) {
        let previously_managed = history
            .iter()
            .rev()
            .flat_map(|h| &h.files)
            .find(|e| e.path == bin)
            .is_some_and(|e| e.after == sha256_hex(old));
        if !previously_managed
            && read(&home.join(".local/share/lmemory/bin").join(exe_name()))?.as_ref() != Some(old)
        {
            return Err("unrecognized or edited executable at the install location".into());
        }
    }
    let mut changes = Vec::new();
    // The supplemental GNU build uses a dynamically linked CPU runtime. Do
    // not adopt a foreign DLL already installed next to the executable.
    #[cfg(all(windows, target_env = "gnu"))]
    for (name, expected) in [
        ("onnxruntime.dll", option_env!("LMEMORY_ORT_SHA256")),
        (
            "onnxruntime_providers_shared.dll",
            option_env!("LMEMORY_ORT_SHARED_SHA256"),
        ),
    ] {
        let digest =
            expected.ok_or("Windows GNU package is missing its recorded ONNX runtime checksum")?;
        let dll = read(&exe.with_file_name(name))?.ok_or("missing packaged ONNX runtime")?;
        if sha256_hex(&dll) != digest {
            return Err("ONNX runtime verification failed".into());
        }
        let path = bin.with_file_name(name);
        let original = read(&path)?;
        if let Some(b) = original.as_ref().filter(|bytes| **bytes != dll) {
            if !history
                .iter()
                .rev()
                .flat_map(|h| &h.files)
                .find(|e| e.path == path)
                .is_some_and(|e| e.after == sha256_hex(b))
            {
                return Err("another ONNX runtime is installed at this location".into());
            }
        }
        change(&mut changes, path, original, dll, 0o700)?;
    }
    change(&mut changes, bin.clone(), prior, bytes, 0o700)?;
    let target = hosts::Target {
        bin,
        vault: vault.clone(),
        state: config::state_dir(),
        shared,
        previous: None,
    };
    #[cfg(target_os = "macos")]
    let switch = if shared {
        service::Switch::plan(&target, &mut changes, dry)?
    } else {
        None
    };
    let timer_guard = if timer && !dry && !shared {
        Some(
            config::try_acquire_named_lock(&format!("nightly-{}", config::vault_lock_key(&vault)))?
                .ok_or("maintenance busy")?,
        )
    } else {
        None
    };
    let schedule = if timer {
        timer::migrate(&target, &mut changes, dry)?
    } else {
        None
    };
    for app in &apps {
        if selected.contains(app) {
            client_files(app, &target, &history, &mut changes)?;
        }
        if app == "opencode" {
            continue;
        }
        let (mcp, hooks) = hosts::paths(app)?;
        for (path, is_hook) in [(Some(mcp), false), (hooks, true)] {
            let Some(path) = path else { continue };
            let before = read(&path)?;
            let raw = std::str::from_utf8(before.as_deref().unwrap_or_default())?;
            if is_hook && !selected.contains(app) && !raw.contains("lmemory") {
                continue;
            }
            if is_hook
                && app == "claude"
                && serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .is_some_and(|settings| settings["enabledPlugins"]["lmemory@lmemory"] == true)
            {
                continue;
            }
            let next = target
                .render(raw, app, is_hook, selected.contains(app))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            change(&mut changes, path, before, next.into_bytes(), 0o600)?;
        }
    }
    change(
        &mut changes,
        pointer,
        old,
        format!("{}\n", vault.display()).into_bytes(),
        0o600,
    )?;
    if !dry {
        let marker = journal_root().join("initializing.json");
        let saved = read(&marker)?;
        let empty = !vault.try_exists()? || fs::read_dir(&vault)?.next().transpose()?.is_none();
        if empty || saved.is_some() {
            let seed = serde_json::to_vec(&json!({"vault":vault,"language":lang}))?;
            if saved.as_ref().is_some_and(|s| s != &seed) {
                return Err("finish initialization with the original vault and language".into());
            }
            if saved.is_none() {
                config::install_file(&marker, None, &seed, 0o600)?;
            }
            for (rel, body) in crate::demo::template_files(&lang) {
                let path = vault.join(rel);
                if read(&path)?.is_none() {
                    let body = body.replacen("\nlamp: running\n", "\nlamp: unused\n", 1);
                    config::install_file(&path, None, body.as_bytes(), 0o600)?;
                }
            }
            config::remove_verified(&marker, &sha256_hex(&seed))?;
        }
    }
    let count = changes.len();
    if !dry {
        apply(
            changes,
            &mut history,
            selected,
            vault.clone(),
            schedule,
            timer_guard,
            #[cfg(target_os = "macos")]
            switch,
        )?;
    }
    println!(
        "{}",
        json!({"operation":cmd,"dry_run":dry,"vault":vault,"engine":target.bin,"apps":apps,"changed":count})
    );
    Ok(())
}

pub(crate) fn cli(cmd: &str, vault: Option<&Path>, args: &[String]) -> i32 {
    match configure(cmd, vault, args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("lmemory {cmd}: {e}");
            1
        }
    }
}
