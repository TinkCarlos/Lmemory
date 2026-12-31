//! Per-request usage belongs to the host's existing incremental cursor. Never sum a
//! session's usage or infer a window from the chosen model name.
use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Usage {
    input: Option<u64>,
    window: Option<u64>,
    output_reserve: Option<u64>,
    day: Option<String>,
    alerted: u8,
    overnight: bool,
}

impl Usage {
    pub(super) fn observe(&mut self, row: &Value, codex: bool) {
        let metrics = if codex {
            if row["type"] != "event_msg" || row["payload"]["type"] != "token_count" {
                return;
            }
            &row["payload"]["info"]
        } else {
            if row["type"] != "PLANNER_RESPONSE" {
                return;
            }
            row
        };
        self.input = if codex {
            metrics["last_token_usage"]["input_tokens"].as_u64()
        } else {
            metrics["input_tokens"]
                .as_u64()
                .zip(metrics["cache_read_tokens"].as_u64())
                .and_then(|(i, c)| i.checked_add(c))
        }
        .filter(|n| *n > 0);
        self.window = metrics["model_context_window"]
            .as_u64()
            .or_else(|| metrics["context_window"].as_u64())
            .filter(|n| *n > 0);
        self.output_reserve = metrics["max_output_tokens"].as_u64();
        self.day = row["created_at"]
            .as_str()
            .or_else(|| row["timestamp"].as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|at| at.with_timezone(&Local).date_naive().to_string());
    }

    fn levels(&self) -> [u64; 3] {
        let mut levels = [200_000, 300_000, 400_000];
        if let Some(w) = self.window {
            // Keep 10% available for output if only the input window is reported.
            let usable = w.saturating_sub(self.output_reserve.unwrap_or(w.div_ceil(10)));
            for (slot, part) in levels.iter_mut().zip([50, 75, 90]) {
                *slot = (*slot).min((usable.saturating_mul(part) / 100).max(1));
            }
        }
        levels
    }
    fn level(&self) -> u8 {
        let n = self.input.unwrap_or_default();
        self.levels()
            .into_iter()
            .filter(|limit| n >= *limit)
            .count() as u8
    }
    fn tip(&mut self, stop: bool) -> Option<String> {
        let level = self.level();
        let overnight = !stop
            && !self.overnight
            && level >= 1
            && self
                .day
                .as_deref()
                .and_then(|s| s.parse::<chrono::NaiveDate>().ok())
                .is_some_and(|d| d < Local::now().date_naive());
        if (level < 2 || level <= self.alerted) && !overnight {
            return None;
        }
        self.overnight |= overnight;
        self.alerted = self.alerted.max(level);
        let action = if level >= 3 {
            "建议在下个安全交接点用精简交接卡开新会话，继续前复核进度和权限。"
        } else {
            "建议在安全交接点压缩上下文或新开会话。"
        };
        let when = if overnight { "隔夜恢复，" } else { "" };
        Some(format!(
            "Lmemory 提醒　{when}上次输入约 {}K。{action}",
            self.input? / 1000
        ))
    }
}

pub(super) fn lock(agent: &str, sid: &str) -> Option<crate::config::FileGuard> {
    acquire_named_lock(&format!(
        "scan-{}",
        sha256_hex(format!("{agent}/{sid}").as_bytes())
    ))
    .ok()
}

fn cursor(agent: &str, sid: &str) -> PathBuf {
    if agent == "antigravity" {
        agy_scan_state_file(sid)
    } else {
        state_dir()
            .join("recalled")
            .join(format!("{}.last.scan.json", safe_session_key(agent, sid)))
    }
}

fn snapshot(v: &Path, agent: &str, sid: &str, root: &str) -> Option<(PathBuf, Value, Usage)> {
    let file = import::live::history::context_file(v, agent, sid, root)?;
    let sf = cursor(agent, sid);
    let m = fs::symlink_metadata(&sf).ok()?;
    if !m.is_file() || m.len() > 32768 {
        return None;
    }
    let row: Value = serde_json::from_slice(&fs::read(&sf).ok()?).ok()?;
    let (ino, len) = file_inode_and_size(&file)?;
    if row["nocapture"] != false || row["ino"] != ino || row["offset"] != len {
        return None;
    }
    let usage = serde_json::from_value(row["usage"].clone()).ok()?;
    Some((sf, row, usage))
}

pub(crate) fn long(v: &Path, agent: &str, sid: &str, root: &str) -> bool {
    snapshot(v, agent, sid, root).is_some_and(|(_, _, u)| u.level() >= 1)
}
pub(super) fn status(v: &Path, agent: &str, sid: &str) -> Value {
    let mut result = json!({"input_tokens":null,"status":"unknown"});
    let Ok(here) = env::current_dir() else {
        return result;
    };
    let root = project_root(&here.to_string_lossy());
    if let Some((_, row, u)) = snapshot(v, agent, sid, &root) {
        if u.input.is_some() {
            let epoch = if agent == "codex" {
                &row["compacts"]
            } else {
                &row["latest_checkpoint_step"]
            };
            result = json!({"status":"observed","input_tokens":u.input,"day":u.day,"window":u.window,
                "output_reserve":u.output_reserve,"thresholds":u.levels(),"level":u.level(),
                "compression":epoch,"alerted":u.alerted,"overnight":u.overnight});
        }
    }
    result
}

fn notice(
    v: &Path,
    agent: &str,
    sid: &str,
    root: &str,
    stop: bool,
    budget: usize,
) -> Option<String> {
    let _guard = lock(agent, sid)?;
    let (path, mut row, mut u) = snapshot(v, agent, sid, root)?;
    let text = u.tip(stop)?;
    if text.len() > budget {
        return None;
    }
    if stop && !crate::nightly::desktop(&text) {
        return None;
    }
    row["usage"] = json!(u);
    if let Err(err) = import::write_verified(&path, &serde_json::to_vec(&row).ok()?) {
        eprintln!("lmemory: could not record context notice: {err}");
        return None;
    }
    Some(text)
}

pub(super) fn append(
    v: &Path,
    agent: &str,
    sid: &str,
    cwd: &str,
    query: &str,
    out: &mut String,
    previous: usize,
) {
    let available = 2000usize.saturating_sub(previous);
    if !matches!(agent, "codex" | "antigravity")
        || out.len() >= available
        || !import::privacy::may_read(v, agent, sid, cwd)
    {
        return;
    }
    let root = project_root(cwd);
    let Some(policy) = crate::assist::history(v, &root).filter(|p| p.reminders) else {
        return;
    };
    if env::current_dir()
        .ok()
        .is_none_or(|d| project_root(&d.to_string_lossy()) != root)
    {
        return;
    }
    if let Some(tip) = notice(v, agent, sid, &root, false, available - out.len() - 1) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&tip);
    }
    if policy.read
        && policy.send
        && !query.is_empty()
        && out.len() + 500 < available
        && import::live::history::context_file(v, agent, sid, &root).is_some()
    {
        if let Some(card) = crate::assist::handoff(v, &root, query, &policy) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&card);
        }
    }
}

pub(super) fn stopped(v: &Path, agent: &str, sid: &str, cwd: &str, transcript: &str) {
    if transcript.is_empty() || !import::privacy::may_read(v, agent, sid, cwd) {
        return;
    }
    let root = project_root(cwd);
    if !crate::assist::history(v, &root).is_some_and(|p| p.reminders)
        || import::live::history::context_file(v, agent, sid, &root).as_deref()
            != Some(Path::new(transcript))
    {
        return;
    }
    let blocked = if agent == "codex" {
        scan_agent_transcript(agent, sid, Path::new(transcript))
            .0
            .nocapture
    } else {
        agy_scan_transcript(Path::new(transcript), sid).0.nocapture
    };
    if !blocked && env_flag_on("LMEMORY_NOTIFY", true) {
        notice(v, agent, sid, &root, true, 1024);
    }
}
