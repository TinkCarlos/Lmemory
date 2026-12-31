//! One request per session day. Revalidate at the point the transport takes ownership.
use super::*;
use crate::config::{self, sha256_hex, FileGuard};
use std::time::UNIX_EPOCH;

type Res<T> = Result<T, String>;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Source {
    path: PathBuf,
    bytes: u64,
    modified: u128,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    digest: String,
}
impl Source {
    pub(super) fn capture(file: &Path) -> Res<Self> {
        let m = fs::symlink_metadata(file).map_err(|e| e.to_string())?;
        if !m.is_file() {
            return Err("untrusted transcript".into());
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            path: file.into(),
            bytes: m.len(),
            modified: m
                .modified()
                .map_err(|e| e.to_string())?
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos(),
            #[cfg(unix)]
            identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
            #[cfg(not(unix))]
            digest: sha256_hex(&fs::read(file).map_err(|e| e.to_string())?),
        })
    }
    pub(super) fn unchanged(&self) -> bool {
        Self::capture(&self.path).as_ref() == Ok(self)
    }
}

pub(crate) enum Permit<'a> {
    Session(Session<'a>),
    Maintenance {
        request: &'a str,
        verify: &'a dyn Fn() -> Res<()>,
    },
}
impl Permit<'_> {
    fn check(&self) -> Res<()> {
        match self {
            Self::Session(p) => p.check(),
            Self::Maintenance { verify, .. } => verify(),
        }
    }
    fn id(&self) -> &str {
        match self {
            Self::Session(p) => p.request,
            Self::Maintenance { request, .. } => request,
        }
    }
}

pub(crate) struct Session<'a> {
    pub(super) vault: &'a Path,
    pub(super) state: &'a ImportState,
    pub(super) session: &'a RawSession,
    pub(super) sources: &'a [Source],
    pub(super) job: &'a str,
    pub(super) token: &'a str,
    pub(super) request: &'a str,
    pub(super) once: bool,
    pub(super) live_generation: Option<&'a str>,
}

impl Session<'_> {
    pub(crate) fn check(&self) -> Res<()> {
        let s = self.session;
        let current = read_import_state()?;
        if current != *self.state
            || !(current.allows_model() || self.once)
            || !current.applies_to(self.vault)
            || !current.includes(&s.agent)
            || current.local_only(&s.agent)
            || matches_exclusion(&s.cwd, &current.exclude_roots)
            || live::restricted(self.vault, s)
            || crate::capture::session_opt_out_status(&s.agent, &s.session_id)?
            || self.sources.is_empty()
            || self.sources.iter().any(|p| !p.unchanged())
        {
            return Err("deferred: permission or transcript changed before submission".into());
        }
        if let Some(g) = self.live_generation {
            if !live::current_review(self.vault, s, g)? {
                return Err("deferred: review superseded".into());
            }
        }
        if !queue::owns_request(self.vault, self.job, self.token)? {
            return Err("deferred: request no longer owned".into());
        }
        Ok(())
    }
}

pub(crate) fn channel_wait_ms() -> u64 {
    env::var("LMEMORY_CHANNEL_WAIT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|ms| ms.min(300_000))
        .unwrap_or(if cfg!(test) { 0 } else { 95_000 })
}

pub(crate) fn wait_channel() -> Res<FileGuard> {
    let wait_ms = channel_wait_ms();
    let start = std::time::Instant::now();
    loop {
        if let Some(lock) = config::try_acquire_named_lock("model-channel")
            .map_err(|e| format!("deferred: model channel: {e}"))?
        {
            return Ok(lock);
        }
        if start.elapsed().as_millis() >= u128::from(wait_ms) {
            return Err("deferred: model channel busy".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

pub(crate) fn maintenance_channel(v: Option<&Path>) -> Res<(FileGuard, Option<FileGuard>)> {
    // Lock order matches import.rs:1636-1641: history-turn -> model-channel (LIFO drop).
    let turn = if capture_disabled_by_env() {
        None
    } else {
        Some(
            config::try_acquire_named_lock("history-turn")
                .map_err(|e| format!("deferred: history turn: {e}"))?
                .ok_or_else(|| "deferred: another batch is dispatching".to_string())?,
        )
    };
    let lock = wait_channel()?;
    if let Some(vault) = v {
        let file = config::vault_state_dir(vault).join("model-turn");
        write_verified(&file, b"history")?;
    }
    Ok((lock, turn))
}

pub(crate) fn channel() -> Res<FileGuard> {
    config::try_acquire_named_lock("model-channel")
        .map_err(|e| format!("deferred: model channel: {e}"))?
        .ok_or_else(|| "deferred: model channel busy".into())
}

pub(super) fn session_channel(v: &Path, realtime: bool) -> Res<FileGuard> {
    let lock = if realtime { channel()? } else { wait_channel()? };
    let file = config::vault_state_dir(v).join("model-turn");
    if realtime
        && config::try_acquire_named_lock("history-turn")
            .map_err(|e| e.to_string())?
            .is_none()
        && fs::read(&file).is_ok_and(|b| b == b"live")
    {
        return Err("deferred: yielding to history".into());
    }
    write_verified(&file, if realtime { b"live" } else { b"history" })?;
    Ok(lock)
}

// One immutable reservation ID is also written into the legacy CLI usage log.
// A process crash leaves the charge held until non-execution is confirmed.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Reserved,
    Received,
    Unknown,
    Rejected,
}
#[derive(Serialize, Deserialize)]
struct Charge {
    provider: String,
    request: Option<String>,
    state: Outcome,
}
type Usage = BTreeMap<String, Charge>;
fn ledger(day: &str) -> PathBuf {
    state_dir().join("model-usage").join(format!("{day}.json"))
}
fn usage(path: &Path) -> Res<Usage> {
    if path.is_symlink() || path.parent().is_some_and(Path::is_symlink) {
        return Err("unsafe quota ledger".into());
    }
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid quota ledger".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.to_string()),
    }
}
fn save(path: &Path, entries: &Usage) -> Res<()> {
    write_verified(
        path,
        &serde_json::to_vec(entries).map_err(|e| e.to_string())?,
    )
}
fn used(day: &str, rows: &Usage, provider: &str) -> Res<usize> {
    let mut n = rows
        .values()
        .filter(|r| (r.provider == "cli") == (provider == "cli") && r.state != Outcome::Rejected)
        .count();
    if provider == "cli" {
        let path = state_dir().join("host-calls.jsonl");
        if path.is_symlink() {
            return Err("unsafe CLI usage log".into());
        }
        let log = match fs::read_to_string(path) {
            Ok(log) => log,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(n),
            Err(e) => return Err(e.to_string()),
        };
        for line in log.lines().filter(|l| !l.trim().is_empty()) {
            let row: Value = serde_json::from_str(line).map_err(|_| "invalid CLI usage log")?;
            let when = row["at"].as_str().ok_or("invalid CLI usage timestamp")?;
            if when.starts_with(day)
                && !row["attempt"]
                    .as_str()
                    .is_some_and(|id| rows.contains_key(id))
            {
                n += 1;
            }
        }
    }
    Ok(n)
}
/// Read-only diagnostic. Successful CLI log entries are reconciled by attempt ID.
pub(crate) fn daily_usage() -> Res<Value> {
    let day = Local::now().format("%Y-%m-%d").to_string();
    let rows = usage(&ledger(&day))?;
    let cli = used(&day, &rows, "cli")?;
    let api = used(&day, &rows, "api")?;
    let limit = crate::llm::api_max();
    let cli_limit = crate::llm::host_cli_max();
    Ok(serde_json::json!({
        "day":day,
        "api":{"limit":limit,"occupied":api,"remaining":limit.map(|n|n.saturating_sub(api))},
        "cli":{"limit":cli_limit,"occupied":cli,"remaining":cli_limit.saturating_sub(cli)},
        "unresolved":rows.values().filter(|r|matches!(r.state,Outcome::Reserved|Outcome::Unknown)).count()
    }))
}

pub(crate) fn cli_occupied() -> Res<usize> {
    let day = Local::now().format("%Y-%m-%d").to_string();
    used(&day, &usage(&ledger(&day))?, "cli")
}

pub(crate) struct Attempt {
    pub id: String,
    path: PathBuf,
}
fn capacity(provider: &str, day: &str, rows: &Usage) -> Res<()> {
    let cap = if provider == "cli" {
        crate::llm::host_cli_max()
    } else {
        crate::llm::api_max().ok_or("API request budget unavailable (LMEMORY_API_MAX)")?
    };
    if used(day, rows, provider)? >= cap {
        return Err(format!("daily {provider} request limit reached"));
    }
    Ok(())
}

// Catalog discovery transmits the provider credential. Never start discovery
// for a request whose authorization or budget is already invalid.
pub(crate) fn before_catalog(provider: &str, permit: Option<&Permit<'_>>) -> Res<()> {
    let day = Local::now().format("%Y-%m-%d").to_string();
    capacity(provider, &day, &usage(&ledger(&day))?)?;
    if let Some(p) = permit {
        p.check()?;
    }
    Ok(())
}
impl Attempt {
    pub(crate) fn reserve(provider: &str, permit: Option<&Permit<'_>>) -> Res<(Self, FileGuard)> {
        // Lock order: capture-policy -> model-usage (matches live/history::post -> queue).
        let lock = privacy::policy_lock()?;
        let _guard = config::acquire_named_lock("model-usage").map_err(|e| e.to_string())?;
        let now = Local::now();
        let day = now.format("%Y-%m-%d").to_string();
        let path = ledger(&day);
        let mut rows = usage(&path)?;
        capacity(provider, &day, &rows)?;
        if let Some(p) = permit {
            p.check()?;
        }
        let request = permit.map(|p| p.id().to_owned());
        let id = sha256_hex(
            format!(
                "{:?}/{provider}/{}/{}/{}",
                request,
                now.timestamp_nanos_opt().ok_or("invalid clock")?,
                std::process::id(),
                rows.len()
            )
            .as_bytes(),
        );
        if rows
            .insert(
                id.clone(),
                Charge {
                    provider: provider.into(),
                    request,
                    state: Outcome::Reserved,
                },
            )
            .is_some()
        {
            return Err("duplicate reservation".into());
        }
        save(&path, &rows)?;
        Ok((Self { id, path }, lock))
    }

    pub(crate) fn finish(&self, result: Outcome) -> Res<()> {
        let _lock = acquire_named_lock("model-usage").map_err(|e| e.to_string())?;
        let mut rows = usage(&self.path)?;
        let charge = rows.get_mut(&self.id).ok_or("missing model reservation")?;
        if charge.state != Outcome::Reserved && charge.state != result {
            return Err("model receipt conflict".into());
        }
        charge.state = result;
        save(&self.path, &rows)
    }
}

pub(super) fn release_unexecuted(request: &str) -> Res<()> {
    let _lock = acquire_named_lock("model-usage").map_err(|e| e.to_string())?;
    let dir = state_dir().join("model-usage");
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = entry.map_err(|e| e.to_string())?.path();
        if p.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let mut rows = usage(&p)?;
        let mut changed = false;
        for row in rows
            .values_mut()
            .filter(|r| r.request.as_deref() == Some(request))
        {
            if matches!(row.state, Outcome::Reserved | Outcome::Unknown) {
                row.state = Outcome::Rejected;
                changed = true;
            }
        }
        if changed {
            save(&p, &rows)?;
        }
    }
    Ok(())
}

/// Returns `Ok(true)` only when a non-empty `request` has at least one `"cli"` reservation
/// and zero non-`"cli"` non-`Rejected` reservations in `model-usage`.
pub(crate) fn cli_only_request(request: &str) -> Res<bool> {
    if request.trim().is_empty() {
        return Ok(false);
    }
    let _lock = acquire_named_lock("model-usage").map_err(|e| e.to_string())?;
    let dir = state_dir().join("model-usage");
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(false);
    }
    let mut saw_cli = false;
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = entry.map_err(|e| e.to_string())?.path();
        if p.extension().is_none_or(|s| s != "json") {
            continue;
        }
        for r in usage(&p)?.values() {
            if r.request.as_deref() == Some(request) {
                if r.provider == "cli" {
                    saw_cli = true;
                } else if r.state != Outcome::Rejected {
                    return Ok(false);
                }
            }
        }
    }
    Ok(saw_cli)
}

/// Returns `Ok(false)` only when a non-empty `request` has zero non-CLI reservations in `model-usage`.
pub(crate) fn paid_api_touched(request: &str) -> Res<bool> {
    if request.trim().is_empty() {
        return Ok(true);
    }
    let _lock = acquire_named_lock("model-usage").map_err(|e| e.to_string())?;
    let dir = state_dir().join("model-usage");
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(false);
    }
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = entry.map_err(|e| e.to_string())?.path();
        if p.extension().is_none_or(|s| s != "json") {
            continue;
        }
        if usage(&p)?.values().any(|r| {
            r.request.as_deref() == Some(request) && r.provider != "cli" && r.state != Outcome::Rejected
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn check_rollback() -> Res<()> {
    let dir = state_dir().join("model-usage");
    if !dir.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let today = ledger(&Local::now().format("%Y-%m-%d").to_string());
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        if usage(&path)?.values().any(|charge| {
            matches!(charge.state, Outcome::Reserved | Outcome::Unknown)
                || (path == today && charge.state != Outcome::Rejected)
        }) {
            return Err("unresolved model usage or current budget may be lost on downgrade".into());
        }
    }
    Ok(())
}
