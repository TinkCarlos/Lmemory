use crate::config::{acquire_named_lock, atomic_write, expand_tilde, home_dir, project_root, state_dir};
use crate::markdown::split_frontmatter;
use crate::redact::{human_words, is_machine_noise, redact, unwrap_user_text};
use crate::tokenize::compact_norm;
use crate::zones;
use chrono::{DateTime, Local, NaiveDate, Utc};
use once_cell::sync::Lazy;
use rayon::prelude::*;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const FOLDER_DEFAULT: &str = "05 时间日志/会话摘录";
pub const MARK_SOURCE: &str = "lmemory-import";
pub const ASK_MAX_CHARS: usize = 900;
pub const ANSWER_MAX_CHARS: usize = 2800;
pub const PAGE_MAX_CHARS: usize = 140_000;
pub const SEGMENT_CHARS: usize = 6_000;

static NO_CAPTURE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)#(?:不记|nocapture)(?:$|[^0-9a-z_])").unwrap());
static UNSAFE_FNAME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"[\\/:*?"<>|#^\[\]\n\r\t]+"#).unwrap());
static CURSOR_QUERY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<user_query>\s*(.*?)\s*</user_query>").unwrap());
static EXT_TOOL_CALL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)\[external_agent_tool_call:[^\]]*\].*?\[/external_agent_tool_call\]").unwrap()
});

pub fn has_no_capture_marker(text: &str) -> bool {
    NO_CAPTURE_RE.is_match(text)
}

fn progress_enabled() -> bool {
    env::var("LMEMORY_PROGRESS").ok().as_deref() == Some("1")
}

fn emit_progress(msg: &str) {
    if progress_enabled() {
        eprintln!("[progress] {msg}");
    }
}

fn slice_needs_distill(
    sess: &RawSession,
    day: NaiveDate,
    dturns: &[RawTurn],
    existing: &HashMap<(String, String), Vec<PathBuf>>,
) -> bool {
    if dturns.len() < 2 {
        return false;
    }
    let day_str = day.format("%Y-%m-%d").to_string();
    let sid_tag = short_sid_tag(&sess.agent, &sess.session_id);
    let prior = existing
        .get(&(sess.session_id.clone(), day_str.clone()))
        .or_else(|| existing.get(&(sid_tag, day_str)));
    let digest_covers = prior
        .and_then(|ps| ps.first())
        .map(|p| extract_existing_digest_and_supplements(p).1)
        .unwrap_or(0);
    digest_covers < dturns.len()
}

pub fn capture_disabled_by_env() -> bool {
    for key in ["LMEMORY_NO_QUERY_LOG", "LMEMORY_NO_CAPTURE", "ZEROGROK_CHILD_RUN"] {
        if env::var(key).ok().as_deref().map(str::trim) == Some("1") {
            return true;
        }
    }
    false
}

pub fn is_eval_or_temp_cwd(cwd: &str) -> bool {
    let norm = cwd.trim().replace('\\', "/").to_lowercase();
    if norm.is_empty() {
        return false;
    }
    if norm == "/tmp"
        || norm.starts_with("/tmp/")
        || norm == "/private/tmp"
        || norm.starts_with("/private/tmp/")
        || norm.starts_with("/var/folders/")
        || norm.starts_with("/private/var/folders/")
        || norm.contains("/t/tmp")
    {
        return true;
    }
    [
        "lmemory-llm-",
        "lmemory-probe-",
        "eval-antigravity-",
        "rw-agy-",
        "judge-agy-",
        "slot-",
    ]
    .iter()
    .any(|pat| norm.contains(pat))
}

pub fn is_eval_prompt_text(text: &str) -> bool {
    let mut s = text.trim_start();
    if let Some(rest) = s.strip_prefix("/plan ") {
        s = rest.trim_start();
    }
    s.starts_with("把下面每一条历史对话改写成【普通用户")
        || s.starts_with("你是客观严谨的评测裁判")
        || s.starts_with("[System Instructions]")
        || s.starts_with("你是独立只读复核者")
}

fn is_excluded_eval_session(sess: &RawSession) -> bool {
    is_eval_or_temp_cwd(&sess.cwd)
        || sess
            .turns
            .first()
            .map_or(false, |t| is_eval_prompt_text(&t.ask))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImportState {
    #[serde(default)]
    pub consent: bool,
    #[serde(default)]
    pub distill: bool,
    #[serde(default = "default_overlap")]
    pub overlap: String,
    #[serde(default)]
    pub cli: String,
    #[serde(default)]
    pub exclude_roots: Vec<String>,
    #[serde(default)]
    pub at: String,
}

fn default_overlap() -> String {
    "link".to_string()
}

pub fn load_import_state() -> ImportState {
    let p = state_dir().join("import.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_import_state(st: &ImportState) {
    let p = state_dir().join("import.json");
    if let Ok(js) = serde_json::to_string_pretty(st) {
        let _ = atomic_write(&p, format!("{js}\n").as_bytes());
    }
}

#[derive(Debug, Clone)]
pub struct RawTurn {
    pub ts: String,
    pub day: NaiveDate,
    pub hm: String,
    pub ask: String,
    pub answer: String,
}

#[derive(Debug, Clone)]
struct RawSession {
    pub agent: String,
    pub session_id: String,
    pub cwd: String,
    pub custom_title: String,
    pub turns: Vec<RawTurn>,
    pub nocapture: bool,
}

fn parse_ts_local(ts: &str, fallback: NaiveDate) -> (NaiveDate, String) {
    if let Ok(dt) = DateTime::parse_from_rfc3339(ts) {
        let loc = dt.with_timezone(&Local);
        return (loc.date_naive(), loc.format("%H:%M").to_string());
    }
    if ts.len() >= 10 {
        if let Ok(d) = NaiveDate::parse_from_str(&ts[..10], "%Y-%m-%d") {
            let hm = if ts.len() >= 16 && &ts[13..14] == ":" {
                ts[11..16].to_string()
            } else {
                "--:--".to_string()
            };
            return (d, hm);
        }
    }
    (fallback, "--:--".to_string())
}

fn file_fallback_day(path: &Path) -> NaiveDate {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|st| {
            let dt: DateTime<Local> = st.into();
            dt.date_naive()
        })
        .unwrap_or_else(|| Local::now().date_naive())
}

fn clean_trunc(text: &str, max_chars: usize) -> String {
    let red = redact(text.trim());
    if red.chars().count() <= max_chars {
        red
    } else {
        let cut: String = red.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn format_role_lines(text: &str) -> String {
    let mut out = Vec::new();
    for (idx, line) in text.replace("\r\n", "\n").lines().enumerate() {
        if idx == 0 {
            out.push(line.trim_end().to_string());
        } else if line.trim().is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("  {}", line.trim_end()));
        }
    }
    out.join("\n")
}

fn safe_title_slug(raw: &str, max_chars: usize) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("会话");
    let stripped = UNSAFE_FNAME_RE.replace_all(first_line, " ");
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(&['.', ' ', '-', '_'][..]);
    if trimmed.is_empty() {
        "会话".to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

fn extract_content_texts(val: &serde_json::Value, allowed_types: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    match val {
        serde_json::Value::String(s) => {
            if !s.trim().is_empty() {
                out.push(s.clone());
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if !s.trim().is_empty() {
                        out.push(s.to_string());
                    }
                } else if let Some(obj) = item.as_object() {
                    let typ = obj.get("type").and_then(|x| x.as_str()).unwrap_or("text");
                    if allowed_types.is_empty() || allowed_types.contains(&typ) {
                        if let Some(txt) = obj.get("text").and_then(|x| x.as_str()) {
                            if !txt.trim().is_empty() {
                                out.push(txt.to_string());
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn find_zstd_bin() -> Option<&'static str> {
    for cand in ["/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "/usr/bin/zstd"] {
        if Path::new(cand).is_file() {
            return Some(cand);
        }
    }
    Some("zstd")
}

fn read_codex_transcript(path: &Path) -> Option<RawSession> {
    if path.components().any(|c| c.as_os_str() == "subagents") {
        return None;
    }
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let is_zst = fname.ends_with(".jsonl.zst");
    let fb_day = file_fallback_day(path);
    let mut sid = fname
        .strip_suffix(".jsonl.zst")
        .or_else(|| fname.strip_suffix(".jsonl"))
        .unwrap_or(fname)
        .to_string();

    let mut zstd_child: Option<std::process::Child> = None;
    let reader: Box<dyn BufRead> = if is_zst {
        let zbin = find_zstd_bin()?;
        let mut child = std::process::Command::new(zbin)
            .args(["-dc", "--quiet"])
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let out = child.stdout.take()?;
        zstd_child = Some(child);
        Box::new(BufReader::new(out))
    } else {
        let file = fs::File::open(path).ok()?;
        Box::new(BufReader::new(file))
    };

    let mut cwd = String::new();
    let mut saw_first_meta = false;
    let mut nocapture = false;
    let mut turns: Vec<RawTurn> = Vec::new();
    let mut cur: Option<RawTurn> = None;
    let mut cur_has_final = false;
    let mut drop_session = false;

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let typ = d.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let Some(pl) = d.get("payload").and_then(|x| x.as_object()) else {
            continue;
        };
        if typ == "session_meta" {
            // Drop Codex `thread_spawn` subagent rollouts immediately (their Line 2 copies parent session_meta!)
            if let Some(src) = pl.get("source") {
                if src.is_object() && src.get("subagent").is_some() {
                    drop_session = true;
                    break;
                }
                if let Some(s) = src.as_str() {
                    if s.contains("subagent") || s.contains("thread_spawn") {
                        drop_session = true;
                        break;
                    }
                }
            }
            if !saw_first_meta {
                if let Some(id) = pl.get("id").and_then(|x| x.as_str()) {
                    if !id.is_empty() {
                        sid = id.to_string();
                    }
                }
                saw_first_meta = true;
            }
            if let Some(c) = pl.get("cwd").and_then(|x| x.as_str()) {
                if !c.is_empty() {
                    cwd = c.to_string();
                }
            }
            if let Some(orig) = pl.get("originator").and_then(|x| x.as_str()) {
                if orig.contains("exec") {
                    drop_session = true;
                    break; // Drop headless `codex exec` runs (including distill calls!)
                }
            }
            if cwd.contains("lmemory-llm-") || cwd.contains("/T/tmp") {
                drop_session = true;
                break;
            }
            continue;
        }
        if typ != "response_item" || pl.get("type").and_then(|x| x.as_str()) != Some("message") {
            continue;
        }
        let role = pl.get("role").and_then(|x| x.as_str()).unwrap_or("");
        let ts = d
            .get("timestamp")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if role == "user" {
            let Some(content) = pl.get("content") else {
                continue;
            };
            let raw_texts = extract_content_texts(content, &["input_text", "text"]);
            let mut asks = Vec::new();
            for rt in &raw_texts {
                if has_no_capture_marker(rt) {
                    nocapture = true;
                }
                let hw = human_words(rt);
                if !hw.trim().is_empty() {
                    asks.push(hw);
                }
            }
            if !asks.is_empty() {
                if let Some(prev) = cur.take() {
                    if !prev.ask.is_empty() {
                        turns.push(prev);
                    }
                }
                cur_has_final = false;
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn {
                    ts,
                    day,
                    hm,
                    ask: asks.join("\n"),
                    answer: String::new(),
                });
            } else if raw_texts.iter().any(|rt| {
                let st = rt.trim_start();
                st.starts_with("<hook_prompt")
                    || st.starts_with("<turn_aborted")
                    || st.starts_with("<codex_internal_context")
                    || st.starts_with("Error: Antigravity API error")
                    || st.starts_with("Briefly inform the user about the task result")
            }) {
                // Flush the completed user turn before Stop-hook / error-retry / internal audit replies run
                if let Some(prev) = cur.take() {
                    if !prev.ask.is_empty() && !prev.answer.is_empty() {
                        turns.push(prev);
                    }
                }
                cur_has_final = false;
            }
        } else if role == "assistant" {
            if let (Some(ref mut turn), Some(content)) = (&mut cur, pl.get("content")) {
                let phase = pl.get("phase").and_then(|x| x.as_str());
                let is_final = phase == Some("final_answer");
                let is_commentary = phase == Some("commentary");
                let said = extract_content_texts(content, &["output_text", "text"]);
                if let Some(cleaned) = said
                    .iter()
                    .rev()
                    .map(|s| EXT_TOOL_CALL_RE.replace_all(s, "").trim().to_string())
                    .find(|s| !s.is_empty())
                {
                    if is_final || !cur_has_final || !is_commentary {
                        turn.answer = cleaned;
                        if is_final {
                            cur_has_final = true;
                        }
                    }
                }
            }
        }
    }
    if let Some(mut ch) = zstd_child {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    if drop_session {
        return None;
    }
    if let Some(prev) = cur {
        if !prev.ask.is_empty() {
            turns.push(prev);
        }
    }
    if turns.is_empty() && !nocapture {
        return None;
    }
    Some(RawSession {
        agent: "codex".to_string(),
        session_id: sid,
        cwd,
        custom_title: String::new(),
        turns,
        nocapture,
    })
}

fn read_antigravity_transcript(path: &Path) -> Option<RawSession> {
    // Prefer `transcript_full.jsonl` when `transcript.jsonl` is passed
    let actual_path = if path.file_name().and_then(|s| s.to_str()) == Some("transcript.jsonl") {
        let full = path.with_file_name("transcript_full.jsonl");
        if full.is_file() {
            full
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };

    // Parent structure: <brain_root>/<conv_uuid>/.system_generated/logs/transcript[_full].jsonl
    let sid = actual_path
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if sid.is_empty() {
        return None;
    }

    let file = fs::File::open(&actual_path).ok()?;
    let reader = BufReader::new(file);
    let fb_day = file_fallback_day(&actual_path);
    let mut cwd = String::new();
    let mut nocapture = false;
    let mut turns: Vec<RawTurn> = Vec::new();
    let mut cur: Option<RawTurn> = None;
    let mut is_subagent = false;

    for (line_idx, line_res) in reader.lines().enumerate() {
        let Ok(line) = line_res else { continue };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let typ = d.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if typ == "USER_INPUT" {
            let src = d.get("source").and_then(|x| x.as_str());
            if !matches!(src, None | Some("USER_EXPLICIT")) {
                continue;
            }
            let raw_content = d.get("content").and_then(|x| x.as_str()).unwrap_or("");
            if line_idx <= 3
                && (raw_content.contains("You are Independent Requirements Reviewer")
                    || raw_content.contains("Survey the first half of")
                    || raw_content.contains("Survey the second half of")
                    || raw_content.contains("Strict read-only `/code-review`")
                    || raw_content.contains("STRICTLY READ-ONLY:")
                    || raw_content.contains("[ZeroGrok Child Execution]")
                    || (!raw_content.contains("<USER_REQUEST>")
                        && (raw_content.starts_with("Write three pure Rust modules")
                            || raw_content.starts_with("Write five pure Rust modules")
                            || raw_content.starts_with("Run Round "))))
            {
                is_subagent = true;
                break;
            }
            if cwd.is_empty() {
                // Extract Active Workspaces from initial user_information if present
                if let Some(pos) = raw_content.find("Command Working Directory:") {
                    if let Some(line_end) = raw_content[pos..].lines().next() {
                        cwd = line_end
                            .trim_start_matches("Command Working Directory:")
                            .trim()
                            .to_string();
                    }
                }
            }
            let unwrapped = unwrap_user_text(raw_content);
            if has_no_capture_marker(&unwrapped) {
                nocapture = true;
            }
            if is_machine_noise(&unwrapped) || unwrapped.trim().is_empty() {
                continue;
            }
            if let Some(prev) = cur.take() {
                if !prev.ask.is_empty() {
                    turns.push(prev);
                }
            }
            let ts = d
                .get("created_at")
                .or_else(|| d.get("timestamp"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let (day, hm) = parse_ts_local(&ts, fb_day);
            cur = Some(RawTurn {
                ts,
                day,
                hm,
                ask: unwrapped,
                answer: String::new(),
            });
        } else if typ == "PLANNER_RESPONSE" {
            if let Some(ref mut turn) = cur {
                let ans = d
                    .get("content")
                    .or_else(|| d.get("response"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                if !ans.is_empty() {
                    turn.answer = ans.to_string();
                }
            }
        }
    }
    if cwd.is_empty() {
        // Fallback for `antigravity-cli`: read WorkspaceURIs from `<app_root>/cache/conversation_metadata.json`
        if let Some(app_root) = actual_path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            let meta_p = app_root.join("cache/conversation_metadata.json");
            if let Ok(raw_m) = fs::read_to_string(meta_p) {
                if let Ok(mj) = serde_json::from_str::<serde_json::Value>(&raw_m) {
                    if let Some(uri) = mj
                        .get("conversations")
                        .and_then(|c| c.get(&sid))
                        .and_then(|e| e.get("summary"))
                        .and_then(|s| s.get("WorkspaceURIs"))
                        .and_then(|arr| arr.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|v| v.as_str())
                    {
                        cwd = uri.strip_prefix("file://").unwrap_or(uri).to_string();
                    }
                }
            }
        }
    }
    if let Some(prev) = cur {
        if !prev.ask.is_empty() {
            turns.push(prev);
        }
    }
    if is_subagent
        || is_eval_or_temp_cwd(&cwd)
        || turns.first().map_or(false, |t| is_eval_prompt_text(&t.ask))
    {
        return None;
    }
    if turns.is_empty() && !nocapture {
        return None;
    }
    Some(RawSession {
        agent: "antigravity".to_string(),
        session_id: sid,
        cwd,
        custom_title: String::new(),
        turns,
        nocapture,
    })
}

fn read_claude_transcript(path: &Path) -> Option<RawSession> {
    if path.components().any(|c| c.as_os_str() == "subagents") {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let fb_day = file_fallback_day(path);
    let mut sid = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut cwd = String::new();
    let mut custom_title = String::new();
    let mut nocapture = false;
    let mut turns: Vec<RawTurn> = Vec::new();
    let mut cur: Option<RawTurn> = None;

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if d.get("isSidechain").and_then(|x| x.as_bool()) == Some(true)
            || d.get("isMeta").and_then(|x| x.as_bool()) == Some(true)
            || d.get("isCompactSummary").and_then(|x| x.as_bool()) == Some(true)
        {
            continue;
        }
        if let Some(ep) = d.get("entrypoint").and_then(|x| x.as_str()) {
            if ep.starts_with("sdk-") {
                return None;
            }
        }
        let typ = d.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if typ == "custom-title" {
            if let Some(ct) = d.get("customTitle").and_then(|x| x.as_str()) {
                custom_title = ct.trim().to_string();
            }
            continue;
        }
        if let Some(s) = d.get("sessionId").and_then(|x| x.as_str()) {
            if !s.is_empty() {
                sid = s.to_string();
            }
        }
        if let Some(c) = d.get("cwd").and_then(|x| x.as_str()) {
            if !c.is_empty() {
                cwd = c.to_string();
            }
        }
        let ts = d
            .get("timestamp")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if typ == "user" {
            if let Some(orig) = d
                .get("origin")
                .and_then(|o| o.get("kind"))
                .and_then(|x| x.as_str())
            {
                if orig != "human" {
                    continue;
                }
            }
            let Some(content) = d.get("message").and_then(|m| m.get("content")) else {
                continue;
            };
            let texts = extract_content_texts(content, &["text"]);
            let mut asks = Vec::new();
            for rt in texts {
                if has_no_capture_marker(&rt) {
                    nocapture = true;
                }
                let hw = human_words(&rt);
                if !hw.trim().is_empty() {
                    asks.push(hw);
                }
            }
            if !asks.is_empty() {
                if let Some(prev) = cur.take() {
                    turns.push(prev);
                }
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn {
                    ts,
                    day,
                    hm,
                    ask: asks.join("\n"),
                    answer: String::new(),
                });
            }
        } else if typ == "assistant" {
            if let (Some(ref mut turn), Some(content)) =
                (&mut cur, d.get("message").and_then(|m| m.get("content")))
            {
                let said = extract_content_texts(content, &["text"]);
                if let Some(last) = said.last() {
                    turn.answer = last.trim().to_string();
                }
            }
        }
    }
    if let Some(prev) = cur {
        turns.push(prev);
    }
    if turns.is_empty() && !nocapture {
        return None;
    }
    Some(RawSession {
        agent: "claude-code".to_string(),
        session_id: sid,
        cwd,
        custom_title,
        turns,
        nocapture,
    })
}

fn read_cursor_transcript(path: &Path) -> Option<RawSession> {
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let fb_day = file_fallback_day(path);
    let sid = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut nocapture = false;
    let mut turns: Vec<RawTurn> = Vec::new();
    let mut cur: Option<RawTurn> = None;

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let role = d.get("role").and_then(|x| x.as_str()).unwrap_or("");
        let Some(content) = d.get("message").and_then(|m| m.get("content")).or_else(|| d.get("content")) else {
            continue;
        };
        let texts = extract_content_texts(content, &["text"]);
        let joined = texts.join("\n");
        if role == "user" {
            let ask_txt = if let Some(caps) = CURSOR_QUERY_RE.captures(&joined) {
                caps[1].trim().to_string()
            } else {
                human_words(&joined)
            };
            if has_no_capture_marker(&ask_txt) {
                nocapture = true;
            }
            if !ask_txt.is_empty() && !is_machine_noise(&ask_txt) {
                if let Some(prev) = cur.take() {
                    turns.push(prev);
                }
                cur = Some(RawTurn {
                    ts: String::new(),
                    day: fb_day,
                    hm: "--:--".to_string(),
                    ask: ask_txt,
                    answer: String::new(),
                });
            }
        } else if role == "assistant" {
            if let Some(ref mut turn) = cur {
                if !joined.trim().is_empty() {
                    turn.answer = joined.trim().to_string();
                }
            }
        }
    }
    if let Some(prev) = cur {
        turns.push(prev);
    }
    if turns.is_empty() && !nocapture {
        return None;
    }
    Some(RawSession {
        agent: "cursor".to_string(),
        session_id: sid,
        cwd: String::new(),
        custom_title: String::new(),
        turns,
        nocapture,
    })
}

fn is_pi_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if *ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn read_pi_transcript(path: &Path) -> Option<RawSession> {
    if is_pi_symlink(path) || path.parent().map_or(false, is_pi_symlink) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let fb_day = file_fallback_day(path);
    let mut lines = reader.lines();

    let header: serde_json::Value = loop {
        let Some(line_res) = lines.next() else {
            return None;
        };
        let Ok(line) = line_res else { continue };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            return None;
        };
        break v;
    };

    if header.get("type").and_then(|x| x.as_str()) != Some("session") {
        return None;
    }
    let sid = header
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_valid_uuid(&sid) {
        return None;
    }
    let cwd = header
        .get("cwd")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if is_eval_or_temp_cwd(&cwd) {
        return None;
    }

    let has_parent_session = header
        .get("parentSession")
        .and_then(|x| x.as_str())
        .map_or(false, |s| !s.trim().is_empty());
    let forked_at = if has_parent_session {
        let ts = header.get("timestamp").and_then(|x| x.as_str()).unwrap_or("");
        let Ok(dt) = DateTime::parse_from_rfc3339(ts) else {
            return None;
        };
        Some(dt.with_timezone(&Utc))
    } else {
        None
    };

    let mut by_id: HashMap<String, serde_json::Value> = HashMap::new();
    let mut leaf: Option<String> = None;
    let mut nocapture = false;

    for line_res in lines {
        let Ok(line) = line_res else { continue };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if let Some(msg) = row.get("message").and_then(|m| m.as_object()) {
            if msg.get("role").and_then(|x| x.as_str()) == Some("user") {
                if let Some(content) = msg.get("content") {
                    let txts = extract_content_texts(content, &["text"]);
                    if txts.iter().any(|t| has_no_capture_marker(t)) {
                        nocapture = true;
                        break;
                    }
                }
            }
        }
        if let (Some(key), Some(obj)) = (
            row.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()),
            row.as_object(),
        ) {
            if obj.contains_key("parentId") {
                leaf = Some(key.to_string());
                by_id.insert(key.to_string(), row);
            }
        }
    }

    if nocapture {
        return Some(RawSession {
            agent: "pi".to_string(),
            session_id: sid,
            cwd,
            custom_title: String::new(),
            turns: Vec::new(),
            nocapture: true,
        });
    }

    // Follow only the last persisted branch in Pi's conversation tree.
    let mut branch: Vec<serde_json::Value> = Vec::new();
    let mut cur_id = leaf;
    while let Some(id_key) = cur_id {
        let Some(row) = by_id.remove(&id_key) else {
            return None; // Broken parent chain cannot be paired reliably.
        };
        cur_id = row
            .get("parentId")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        branch.push(row);
    }
    branch.reverse();

    let mut turns: Vec<RawTurn> = Vec::new();
    let mut cur: Option<RawTurn> = None;

    for row in branch {
        if row.get("type").and_then(|x| x.as_str()) != Some("message") {
            continue;
        }
        let Some(msg) = row.get("message").and_then(|m| m.as_object()) else {
            continue;
        };
        let role = msg.get("role").and_then(|x| x.as_str()).unwrap_or("");
        if role == "user" {
            if let Some(ref prev) = cur {
                if !prev.answer.is_empty() {
                    turns.push(cur.take().unwrap());
                }
            }
            let ts = row
                .get("timestamp")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let Ok(dt) = DateTime::parse_from_rfc3339(&ts) else {
                cur = None;
                continue;
            };
            if let Some(fat) = forked_at {
                if dt.with_timezone(&Utc) < fat {
                    cur = None;
                    continue;
                }
            }
            let Some(content) = msg.get("content") else {
                continue;
            };
            let raw_texts = extract_content_texts(content, &["text"]).join("\n");
            let ask = human_words(&raw_texts);
            let trimmed = ask.trim();
            let first_line = trimmed.lines().next().unwrap_or("");
            if trimmed.is_empty()
                || is_machine_noise(trimmed)
                || trimmed.starts_with("<skill name=")
                || (trimmed.starts_with("Background subagent job ")
                    && first_line.contains(" finished"))
            {
                continue;
            }
            if let Some(ref mut turn) = cur {
                turn.ask.push('\n');
                turn.ask.push_str(trimmed);
            } else {
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn {
                    ts,
                    day,
                    hm,
                    ask: trimmed.to_string(),
                    answer: String::new(),
                });
            }
        } else if role == "assistant" {
            if let Some(ref mut turn) = cur {
                let stop_reason = msg.get("stopReason").and_then(|x| x.as_str());
                if stop_reason == Some("stop") {
                    if let Some(content) = msg.get("content") {
                        let ans = extract_content_texts(content, &["text"]).join("\n");
                        turn.answer = ans.trim().to_string();
                    }
                } else {
                    turn.answer.clear();
                }
            }
        }
    }

    if let Some(prev) = cur {
        if !prev.answer.is_empty() && !prev.ask.is_empty() {
            turns.push(prev);
        }
    }
    if turns.is_empty() {
        return None;
    }
    Some(RawSession {
        agent: "pi".to_string(),
        session_id: sid,
        cwd,
        custom_title: String::new(),
        turns,
        nocapture: false,
    })
}

fn turn_fingerprint(t: &RawTurn) -> String {
    let mut h = Sha1::new();
    let head: String = t.ask.chars().take(400).collect();
    h.update(format!("{}|{}", t.hm, compact_norm(&head)).as_bytes());
    hex::encode(h.finalize())[..12].to_string()
}

fn extract_existing_digest_and_supplements(path: &Path) -> (String, usize, String, String) {
    // Returns (existing_digest_section_body, digest_turns, supplements_block, superseded_by)
    let Ok(raw) = fs::read_to_string(path) else {
        return (String::new(), 0, String::new(), String::new());
    };
    let (meta, body) = split_frontmatter(&raw);
    let digest_turns: usize = meta
        .get("digest_turns")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let superseded_by = meta.get("superseded_by").cloned().unwrap_or_default();

    let mut digest_lines = Vec::new();
    let mut supp_lines = Vec::new();
    let mut mode = 0; // 0=none, 1=digest, 2=supplement
    for line in body.lines() {
        if line.starts_with("## ") {
            if line.starts_with("## 定了什么") || line.starts_with("## What was decided") {
                mode = 1;
                continue;
            } else if line.trim_end() == "## 补录原对话" {
                mode = 2;
                supp_lines.push(line.to_string());
                continue;
            } else {
                mode = 0;
                continue;
            }
        }
        if mode == 1 {
            digest_lines.push(line.to_string());
        } else if mode == 2 {
            supp_lines.push(line.to_string());
        }
    }
    (
        digest_lines.join("\n").trim().to_string(),
        digest_turns,
        supp_lines.join("\n").trim().to_string(),
        superseded_by,
    )
}

#[derive(Deserialize)]
struct DistillDecision {
    #[serde(default)]
    entity: String,
    #[serde(default)]
    val: String,
    #[serde(default)]
    old: String,
    #[serde(default)]
    ts: String,
}

#[derive(Clone, Deserialize)]
struct DistillGuardrail {
    #[serde(default)]
    when: String,
    #[serde(default)]
    wrong: String,
    #[serde(default)]
    rule: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    category: String,
}

#[derive(Deserialize)]
struct DistillResponse {
    #[serde(default)]
    decisions: Vec<DistillDecision>,
    #[serde(default)]
    guardrails: Vec<DistillGuardrail>,
}

fn distill_turns_if_requested(
    vault: &Path,
    agent: &str,
    project: &str,
    turns: &[RawTurn],
    prior_digest: &str,
    prior_covers: usize,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Result<(String, usize, Vec<DistillGuardrail>), String> {
    if turns.len() <= prior_covers {
        return Ok((prior_digest.to_string(), turns.len(), Vec::new()));
    }
    let mut bullets: Vec<String> = prior_digest
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("- "))
        .map(String::from)
        .collect();
    let mut guardrails_out: Vec<DistillGuardrail> = Vec::new();
    let mut covered = prior_covers;

    let mut idx = prior_covers;
    while idx < turns.len() {
        let mut chunk = String::new();
        let start_idx = idx;
        while idx < turns.len() {
            let t = &turns[idx];
            let entry = format!(
                "[Turn {} @ {}]\nUser: {}\nAgent: {}\n\n",
                idx + 1,
                t.hm,
                clean_trunc(&t.ask, 500),
                clean_trunc(&t.answer, 700)
            );
            if !chunk.is_empty() && chunk.chars().count() + entry.chars().count() > SEGMENT_CHARS {
                break;
            }
            chunk.push_str(&entry);
            idx += 1;
        }
        let state_ctx = if bullets.is_empty() {
            "（尚无前序决定）".to_string()
        } else {
            bullets.join("\n")
        };
        let prompt = format!(
            "请从以下项目「{}」的真实编程对话分段中提炼两类内容：\n1) `decisions`：「明确拍板的决定」与「改了主意的纠正」；\n2) `guardrails`：「AI 犯错被人工纠正/需要改进/需要遵循的防错规则」（包括改错代码被纠正、给出错误建议被指出、修 bug 后没跑测试被发现、以及任何人工明确要求以后遵守的规范）。拿不准是否跨项目通用时 `scope` 必须填 `\"project\"`，仅明确适用于所有项目的通用工程准则填 `\"global\"`。\n命令、路径、标识符、数字与外文专有术语按原样保留，严格只输出 JSON 对象 {{\"decisions\": [{{\"entity\": \"对象\", \"val\": \"新决定\", \"old\": \"被取代旧做法或空串\", \"ts\": \"HH:MM\"}}], \"guardrails\": [{{\"when\": \"触发场景\", \"wrong\": \"AI错误做法\", \"rule\": \"正确做法或规则\", \"scope\": \"project|global\", \"category\": \"wrong_edit|bad_advice|missing_test|process_rule\"}}]}}（每类最多 8 条；无明确内容输出空数组）。\n\n已知前序状态：\n{}\n\n本段对话（第 {}..{} 轮）：\n{}",
            if project.is_empty() { "未命名" } else { project },
            state_ctx,
            start_idx + 1,
            idx,
            chunk
        );
        match crate::llm::complete_for_agent(
            Some(vault),
            &prompt,
            "distill",
            Some(agent),
            cli_opt,
            model_opt,
        ) {
            Ok(raw_out) => {
                // Extract JSON object from response
                let json_slice = if let (Some(s), Some(e)) = (raw_out.find('{'), raw_out.rfind('}'))
                {
                    &raw_out[s..=e]
                } else {
                    raw_out.as_str()
                };
                if let Ok(parsed) = serde_json::from_str::<DistillResponse>(json_slice) {
                    for d in parsed.decisions.into_iter().take(8) {
                        if d.val.trim().is_empty() {
                            continue;
                        }
                        let ts_suf = if d.ts.trim().is_empty() {
                            String::new()
                        } else {
                            format!("（{}）", d.ts.trim())
                        };
                        let line = if !d.old.trim().is_empty() {
                            format!("- 原来 {} → 改成 {}{}", d.old.trim(), d.val.trim(), ts_suf)
                        } else if !d.entity.trim().is_empty() && !d.val.contains(&d.entity) {
                            format!("- {}：{}{}", d.entity.trim(), d.val.trim(), ts_suf)
                        } else {
                            format!("- {}{}", d.val.trim(), ts_suf)
                        };
                        if !bullets.contains(&line) {
                            bullets.push(line);
                        }
                    }
                    for g in parsed.guardrails.into_iter().take(8) {
                        if !g.rule.trim().is_empty() {
                            guardrails_out.push(g);
                        }
                    }
                }
                covered = idx;
            }
            Err(e) => {
                if covered > prior_covers {
                    return Ok((bullets.join("\n"), covered, guardrails_out));
                }
                return Err(e);
            }
        }
    }
    if bullets.len() > 24 {
        // Keep `→` corrections first, then newest
        let (mut arrows, plain): (Vec<String>, Vec<String>) =
            bullets.into_iter().partition(|b| b.contains('→'));
        arrows.truncate(16);
        let rem = 24usize.saturating_sub(arrows.len());
        let skip = plain.len().saturating_sub(rem);
        arrows.extend(plain.into_iter().skip(skip));
        bullets = arrows;
    }
    Ok((bullets.join("\n"), covered, guardrails_out))
}

fn render_excerpt_page(
    en: bool,
    agent: &str,
    session_id: &str,
    day: NaiveDate,
    project: &str,
    proj_root: &str,
    title: &str,
    turns: &[RawTurn],
    first_fp: &str,
    digest_body: &str,
    digest_covers: usize,
    superseded_by: &str,
    part_idx: usize,
    total_parts: usize,
) -> String {
    let day_str = day.format("%Y-%m-%d").to_string();
    let part_suffix = if total_parts > 1 {
        format!(" (part {part_idx}/{total_parts})")
    } else {
        String::new()
    };
    let full_title = format!("{title}{part_suffix}");

    let first_digest_bullet = digest_body
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("- "))
        .map(|l| l.trim_start_matches("- ").trim().to_string());

    let how = if let Some(b) = first_digest_bullet {
        clean_trunc(&b, 80)
    } else if en {
        clean_trunc(
            &format!(
                "session excerpt ({} turns, not distilled yet): {}",
                turns.len(),
                full_title
            ),
            80,
        )
    } else {
        clean_trunc(
            &format!("会话摘录（{} 轮，还没提炼）：{}", turns.len(), full_title),
            80,
        )
    };

    let status = if !superseded_by.is_empty() {
        "superseded"
    } else {
        "imported"
    };

    let mut fm = Vec::new();
    fm.push("---".to_string());
    fm.push(format!("title: \"{}\"", full_title.replace('"', "'")));
    fm.push("type: session-excerpt".to_string());
    fm.push(format!("source: {MARK_SOURCE}"));
    fm.push("excerpt_format: role-lines-v2".to_string());
    fm.push(format!("status: {status}"));
    fm.push(format!("date: {day_str}"));
    fm.push(format!("agent: {agent}"));
    fm.push(format!("session: {session_id}"));
    if !project.is_empty() {
        fm.push(format!("project: \"{}\"", project.replace('"', "'")));
    }
    if !proj_root.is_empty() {
        fm.push(format!("project_root: \"{}\"", proj_root.replace('"', "'")));
    }
    fm.push(format!("turns: {}", turns.len()));
    if !first_fp.is_empty() {
        fm.push(format!("first_turn: {first_fp}"));
    }
    if !digest_body.is_empty() && digest_covers > 0 {
        fm.push(format!("digest_turns: {digest_covers}"));
    }
    if !superseded_by.is_empty() {
        fm.push(format!(
            "superseded_by: \"{}\"",
            superseded_by.replace('"', "'")
        ));
    }
    fm.push(format!("how: \"{}\"", how.replace('"', "'")));
    fm.push("---".to_string());

    let mut body = Vec::new();
    body.push(format!("# {full_title}"));
    body.push(String::new());

    if !digest_body.is_empty() {
        body.push(if en {
            "## What was decided / what changed".to_string()
        } else {
            "## 定了什么、改了什么（模型提炼）".to_string()
        });
        body.push(String::new());
        body.push(digest_body.to_string());
        body.push(String::new());
    }

    let proj_label = if project.is_empty() { "general" } else { project };
    body.push(if en {
        format!(
            "## Excerpt ({day_str} · {proj_label} · {agent} · {} turns)",
            turns.len()
        )
    } else {
        format!(
            "## 摘录（{day_str} · {proj_label} · {agent} · {} 轮）",
            turns.len()
        )
    });
    body.push(String::new());

    for t in turns {
        let ask_c = format_role_lines(&clean_trunc(&t.ask, ASK_MAX_CHARS));
        let ans_c = format_role_lines(&clean_trunc(&t.answer, ANSWER_MAX_CHARS));
        if en {
            body.push(format!("- **Q** ({}): {ask_c}", t.hm));
            if !ans_c.trim().is_empty() {
                body.push(format!("  **A**: {ans_c}"));
            }
        } else {
            body.push(format!("- **问**（{}）：{ask_c}", t.hm));
            if !ans_c.trim().is_empty() {
                body.push(format!("  **答**：{ans_c}"));
            }
        }
        body.push(String::new());
    }

    format!("{}\n\n{}\n", fm.join("\n"), body.join("\n").trim_end())
}

pub(crate) fn short_sid_tag(agent: &str, sid: &str) -> String {
    if agent == "codex" && sid.len() >= 8 {
        if sid.starts_with("019") || sid.starts_with("01a") {
            return sid.to_string();
        }
        let p1 = sid.find("-019").map(|i| i + 1);
        let p2 = sid.find("-01a").map(|i| i + 1);
        if let Some(pos) = match (p1, p2) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        } {
            return sid[pos..].to_string();
        }
        sid.chars().take(36).collect()
    } else {
        sid.chars().take(8).collect()
    }
}

fn write_session_day_pages(
    vault: &Path,
    folder: &Path,
    en: bool,
    sess: &RawSession,
    day: NaiveDate,
    day_turns: &[RawTurn],
    existing_by_sid_day: &HashMap<(String, String), Vec<PathBuf>>,
    do_distill: bool,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
    dry_run: bool,
) -> (usize, bool, bool, usize) {
    // Returns (written_pages_count, distilled_ok, distill_failed, guardrails_upserted)
    if day_turns.is_empty() {
        return (0, false, false, 0);
    }
    let day_str = day.format("%Y-%m-%d").to_string();
    let sid_tag = short_sid_tag(&sess.agent, &sess.session_id);
    let prior_paths = existing_by_sid_day
        .get(&(sess.session_id.clone(), day_str.clone()))
        .or_else(|| existing_by_sid_day.get(&(sid_tag.clone(), day_str.clone())))
        .cloned()
        .unwrap_or_default();

    let (mut digest_body, mut digest_covers, supplements, superseded_by) =
        if let Some(first_old) = prior_paths.first() {
            extract_existing_digest_and_supplements(first_old)
        } else {
            (String::new(), 0, String::new(), String::new())
        };

    let proj_root = if sess.cwd.is_empty() {
        String::new()
    } else {
        project_root(&sess.cwd)
    };
    let project = if !proj_root.is_empty() {
        Path::new(&proj_root)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    };

    let mut distilled_now = false;
    let mut distill_failed = false;
    let mut extracted_guardrails: Vec<DistillGuardrail> = Vec::new();
    if do_distill && !dry_run && day_turns.len() >= 2 && digest_covers < day_turns.len() {
        match distill_turns_if_requested(
            vault,
            &sess.agent,
            &project,
            day_turns,
            &digest_body,
            digest_covers,
            cli_opt,
            model_opt,
        ) {
            Ok((new_dig, cov, guards)) => {
                if !new_dig.is_empty() {
                    digest_body = new_dig;
                    digest_covers = cov;
                    distilled_now = true;
                }
                extracted_guardrails = guards;
            }
            Err(err) => {
                distill_failed = true;
                let short: String = err.chars().take(180).collect();
                eprintln!("distill {} {sid_tag}: {short}", sess.agent);
            }
        }
    }

    let raw_title = if !sess.custom_title.is_empty() {
        &sess.custom_title
    } else {
        &day_turns[0].ask
    };
    let title_slug = safe_title_slug(raw_title, 40);
    let first_fp = turn_fingerprint(&day_turns[0]);

    // Split into chunks of <= PAGE_MAX_CHARS so zero turns are ever truncated out of the vault!
    let mut chunks: Vec<Vec<RawTurn>> = Vec::new();
    let mut cur_chunk: Vec<RawTurn> = Vec::new();
    let mut cur_chars = 0usize;
    for t in day_turns {
        let est = t.ask.chars().count().min(ASK_MAX_CHARS)
            + t.answer.chars().count().min(ANSWER_MAX_CHARS)
            + 40;
        if !cur_chunk.is_empty() && cur_chars + est > PAGE_MAX_CHARS {
            chunks.push(std::mem::take(&mut cur_chunk));
            cur_chars = 0;
        }
        cur_chars += est;
        cur_chunk.push(t.clone());
    }
    if !cur_chunk.is_empty() {
        chunks.push(cur_chunk);
    }

    if dry_run {
        return (chunks.len(), false, false, 0);
    }

    let _ = fs::create_dir_all(folder);
    let total_parts = chunks.len();
    let mut written_paths = Vec::new();

    for (idx0, chunk_turns) in chunks.into_iter().enumerate() {
        let part_no = idx0 + 1;
        let fname = if total_parts == 1 {
            format!("{day_str}｜{title_slug}（{sid_tag}）.md")
        } else {
            format!("{day_str}｜{title_slug}（{sid_tag}-p{part_no}）.md")
        };
        let target = folder.join(&fname);
        if target.exists() {
            if let Ok(existing_txt) = fs::read_to_string(&target) {
                let (emeta, _) = split_frontmatter(&existing_txt);
                let src = emeta.get("source").map(|s| s.as_str()).unwrap_or("");
                if !matches!(src, MARK_SOURCE | "krouter-import") {
                    // Never overwrite user-authored page!
                    continue;
                }
            }
        }
        let mut page_text = render_excerpt_page(
            en,
            &sess.agent,
            if sess.agent == "codex" {
                &sid_tag
            } else {
                &sess.session_id
            },
            day,
            &project,
            &proj_root,
            &title_slug,
            &chunk_turns,
            if part_no == 1 { &first_fp } else { "" },
            if part_no == 1 { &digest_body } else { "" },
            if part_no == 1 { digest_covers } else { 0 },
            &superseded_by,
            part_no,
            total_parts,
        );
        if part_no == 1 && !supplements.is_empty() {
            page_text.push('\n');
            page_text.push_str(&redact(&supplements));
            page_text.push('\n');
        }
        let _ = atomic_write(&target, page_text.as_bytes());
        written_paths.push(target);
    }

    // Remove stale old filenames for the same `(session, day)` if title changed
    for old_p in prior_paths {
        if !written_paths.contains(&old_p) && old_p.is_file() {
            let _ = fs::remove_file(old_p);
        }
    }

    let mut guardrails_written = 0usize;
    if !extracted_guardrails.is_empty() {
        let src_rel = written_paths
            .first()
            .and_then(|p| p.strip_prefix(vault).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let src_link = if src_rel.is_empty() {
            String::new()
        } else {
            format!("[[{}]]", src_rel.strip_suffix(".md").unwrap_or(&src_rel))
        };
        for g in &extracted_guardrails {
            if crate::ops::upsert_guardrail(
                vault,
                &crate::ops::GuardrailInput {
                    new_text: g.rule.trim(),
                    old_text: if g.wrong.trim().is_empty() { None } else { Some(g.wrong.trim()) },
                    when: if g.when.trim().is_empty() { None } else { Some(g.when.trim()) },
                    scope: if g.scope.trim().is_empty() { None } else { Some(g.scope.trim()) },
                    project: if project.is_empty() { None } else { Some(&project) },
                    project_root: if proj_root.is_empty() { None } else { Some(&proj_root) },
                    category: if g.category.trim().is_empty() { None } else { Some(g.category.trim()) },
                    source: Some("lmemory-distill"),
                    source_ref: if src_link.is_empty() { None } else { Some(&src_link) },
                    commit_git: false,
                    ..Default::default()
                },
            )
            .is_ok()
            {
                guardrails_written += 1;
            }
        }
    }

    (written_paths.len(), distilled_now, distill_failed, guardrails_written)
}

fn index_existing_imported_pages(folder: &Path) -> HashMap<(String, String), Vec<PathBuf>> {
    let mut map: HashMap<(String, String), Vec<PathBuf>> = HashMap::new();
    if !folder.is_dir() {
        return map;
    }
    if let Ok(rd) = fs::read_dir(folder) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                let head: String = raw.chars().take(2500).collect();
                let (meta, _) = split_frontmatter(&head);
                let src = meta.get("source").map(|s| s.as_str()).unwrap_or("");
                if matches!(src, MARK_SOURCE | "krouter-import") {
                    if let (Some(sid), Some(day)) = (meta.get("session"), meta.get("date")) {
                        map.entry((sid.clone(), day.clone()))
                            .or_default()
                            .push(p.clone());
                        if sid.len() > 8 {
                            map.entry((sid[..8].to_string(), day.clone()))
                                .or_default()
                                .push(p);
                        }
                    }
                }
            }
        }
    }
    map
}

pub fn import_single_file_local(
    vault: &Path,
    file: &Path,
    agent_hint: Option<&str>,
    conv_id_hint: Option<&str>,
    cwd_hint: Option<&str>,
) -> Result<(), String> {
    let _guard = acquire_named_lock("import").map_err(|e| e.to_string())?;
    import_single_file_unlocked(vault, file, agent_hint, conv_id_hint, cwd_hint)
}

fn import_single_file_unlocked(
    vault: &Path,
    file: &Path,
    agent_hint: Option<&str>,
    conv_id_hint: Option<&str>,
    cwd_hint: Option<&str>,
) -> Result<(), String> {
    let st = load_import_state();
    let p_str = file.to_string_lossy();
    let mut sess = if agent_hint == Some("antigravity")
        || p_str.contains("/antigravity/")
        || p_str.contains("/antigravity-cli/")
        || file.file_name().and_then(|s| s.to_str()) == Some("transcript.jsonl")
        || file.file_name().and_then(|s| s.to_str()) == Some("transcript_full.jsonl")
    {
        read_antigravity_transcript(file)
    } else if agent_hint == Some("codex") || p_str.contains("/.codex/") {
        read_codex_transcript(file)
    } else if agent_hint == Some("cursor") || p_str.contains("/.cursor/") {
        read_cursor_transcript(file)
    } else if agent_hint == Some("pi") || p_str.contains("/.pi/") {
        read_pi_transcript(file)
    } else {
        read_claude_transcript(file)
    }
    .ok_or_else(|| "no eligible turns in transcript".to_string())?;

    if let Some(cid) = conv_id_hint {
        if !cid.is_empty() {
            sess.session_id = cid.to_string();
        }
    }
    if let Some(c) = cwd_hint {
        if !c.is_empty() && sess.cwd.is_empty() {
            sess.cwd = c.to_string();
        }
    }

    let folder = zones::path(vault, FOLDER_DEFAULT);
    let existing = index_existing_imported_pages(&folder);
    let proj_root = if sess.cwd.is_empty() {
        String::new()
    } else {
        project_root(&sess.cwd)
    };
    let excluded_by_root = !proj_root.is_empty()
        && st
            .exclude_roots
            .iter()
            .any(|r| proj_root == *r || proj_root.starts_with(&format!("{r}/")));

    if sess.nocapture || excluded_by_root || is_excluded_eval_session(&sess) {
        let sid_tag = short_sid_tag(&sess.agent, &sess.session_id);
        for ((s, _), paths) in &existing {
            if s == &sess.session_id || s == &sid_tag {
                for p in paths {
                    let _ = fs::remove_file(p);
                }
            }
        }
        return Ok(());
    }

    let en = zones::lang(vault) == "en";
    let mut by_day: BTreeMap<NaiveDate, Vec<RawTurn>> = BTreeMap::new();
    for t in &sess.turns {
        by_day.entry(t.day).or_default().push(t.clone());
    }
    for (day, dturns) in by_day {
        write_session_day_pages(
            vault, &folder, en, &sess, day, &dturns, &existing, false, None, None, false,
        );
    }
    Ok(())
}

fn discover_all_transcript_files() -> Vec<(&'static str, PathBuf)> {
    let h = home_dir();
    let mut out = Vec::new();

    // 1. Claude Code
    let claude_root = env::var("LMEMORY_CLAUDE_PROJECTS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| h.join(".claude/projects"));
    if claude_root.is_dir() {
        for e in WalkDir::new(claude_root).into_iter().flatten() {
            if e.file_type().is_file()
                && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl")
                && !e.path().components().any(|c| c.as_os_str() == "subagents")
            {
                out.push(("claude-code", e.path().to_path_buf()));
            }
        }
    }

    // 2. Codex (supports both uncompressed `.jsonl` and zstd-archived `.jsonl.zst`)
    let codex_root = env::var("LMEMORY_CODEX_SESSIONS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| h.join(".codex/sessions"));
    if codex_root.is_dir() {
        for e in WalkDir::new(codex_root).into_iter().flatten() {
            if !e.file_type().is_file()
                || e.path().components().any(|c| c.as_os_str() == "subagents")
            {
                continue;
            }
            let fname = e.file_name().to_string_lossy();
            if fname.ends_with(".jsonl") {
                out.push(("codex", e.path().to_path_buf()));
            } else if fname.ends_with(".jsonl.zst") {
                let raw_sibling = e.path().with_extension("");
                if !raw_sibling.is_file() {
                    out.push(("codex", e.path().to_path_buf()));
                }
            }
        }
    }

    // 3. Cursor
    let cursor_root = env::var("LMEMORY_CURSOR_PROJECTS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| h.join(".cursor/projects"));
    if cursor_root.is_dir() {
        for e in WalkDir::new(cursor_root).into_iter().flatten() {
            if e.file_type().is_file()
                && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl")
                && e.path()
                    .components()
                    .any(|c| c.as_os_str() == "agent-transcripts")
            {
                out.push(("cursor", e.path().to_path_buf()));
            }
        }
    }

    // 4. Antigravity (`~/.gemini/antigravity/brain` & `~/.gemini/antigravity-cli/brain`)
    let agy_roots: Vec<PathBuf> = if let Ok(custom) = env::var("LMEMORY_ANTIGRAVITY_BRAIN") {
        if custom.trim().is_empty() {
            Vec::new()
        } else {
            vec![expand_tilde(&custom)]
        }
    } else {
        vec![
            h.join(".gemini/antigravity/brain"),
            h.join(".gemini/antigravity-cli/brain"),
        ]
    };
    let self_conv = env::var("ANTIGRAVITY_CONVERSATION_ID").unwrap_or_default();
    for ar in agy_roots {
        if !ar.is_dir() {
            continue;
        }
        if let Ok(rd) = fs::read_dir(&ar) {
            for entry in rd.flatten() {
                let sid = entry.file_name().to_string_lossy().to_string();
                if !self_conv.is_empty() && sid == self_conv {
                    continue;
                }
                let logs = entry.path().join(".system_generated/logs");
                let full = logs.join("transcript_full.jsonl");
                let compact = logs.join("transcript.jsonl");
                if full.is_file() {
                    out.push(("antigravity", full));
                } else if compact.is_file() {
                    out.push(("antigravity", compact));
                }
            }
        }
    }

    // 5. Pi (`~/.pi/agent/sessions/*/*.jsonl`)
    let pi_root = env::var("LMEMORY_PI_SESSIONS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| {
            env::var("PI_CODING_AGENT_DIR")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| expand_tilde(&s))
                .unwrap_or_else(|| h.join(".pi/agent"))
                .join("sessions")
        });
    if pi_root.is_dir() && !is_pi_symlink(&pi_root) {
        if let Ok(proj_dirs) = fs::read_dir(&pi_root) {
            for proj in proj_dirs.flatten() {
                let pdir = proj.path();
                if is_pi_symlink(&pdir) || !pdir.is_dir() {
                    continue;
                }
                if let Ok(files) = fs::read_dir(&pdir) {
                    for f in files.flatten() {
                        let fp = f.path();
                        if !is_pi_symlink(&fp)
                            && fp.is_file()
                            && fp.extension().and_then(|s| s.to_str()) == Some("jsonl")
                        {
                            out.push(("pi", fp));
                        }
                    }
                }
            }
        }
    }

    out
}

fn normalize_agent_filter(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "agy" | "antigravity" => "antigravity".to_string(),
        "claude" | "claude-code" | "claude_code" => "claude-code".to_string(),
        "codex" => "codex".to_string(),
        "cursor" => "cursor".to_string(),
        "pi" => "pi".to_string(),
        other => other.to_string(),
    }
}

pub fn cli_import(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut days: i64 = 7;
    let mut all_history = false;
    let mut yesterday_only = false;
    let mut distill = false;
    let mut dry_run = false;
    let mut consent_flag = false;
    let mut revoke_flag = false;
    let mut nightly = false;
    let mut intraday = false;
    let mut local_only = false;
    let mut overlap_opt: Option<String> = None;
    let mut exclude_roots: Vec<String> = Vec::new();
    let mut explicit_files: Vec<PathBuf> = Vec::new();
    let mut agent_filters: Vec<String> = Vec::new();
    let mut distill_max: usize = 40;
    let mut undo_rid: Option<String> = None;
    let mut cli_override: Option<String> = None;
    let mut model_override: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--days" if i + 1 < args.len() => {
                days = args[i + 1].parse().unwrap_or(7);
                if days <= 0 {
                    all_history = true;
                }
                i += 2;
            }
            "--all" | "--all-history" => {
                all_history = true;
                i += 1;
            }
            "--agent" | "--agents" if i + 1 < args.len() => {
                for part in args[i + 1].split(',') {
                    let norm = normalize_agent_filter(part);
                    if !norm.is_empty() && !agent_filters.contains(&norm) {
                        agent_filters.push(norm);
                    }
                }
                i += 2;
            }
            "--yesterday" => {
                yesterday_only = true;
                i += 1;
            }
            "--distill" => {
                distill = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--consent" => {
                consent_flag = true;
                i += 1;
            }
            "--revoke" => {
                revoke_flag = true;
                i += 1;
            }
            "--nightly" => {
                nightly = true;
                yesterday_only = true;
                i += 1;
            }
            "--intraday" => {
                intraday = true;
                days = 2;
                i += 1;
            }
            "--local" => {
                local_only = true;
                i += 1;
            }
            "--overlap" if i + 1 < args.len() => {
                overlap_opt = Some(args[i + 1].clone());
                i += 2;
            }
            "--exclude-root" if i + 1 < args.len() => {
                exclude_roots.push(project_root(&args[i + 1]));
                i += 2;
            }
            "--file" if i + 1 < args.len() => {
                explicit_files.push(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--distill-max" if i + 1 < args.len() => {
                let parsed: usize = args[i + 1].parse().unwrap_or(40);
                distill_max = if parsed == 0 { usize::MAX } else { parsed };
                i += 2;
            }
            "--undo" if i + 1 < args.len() => {
                undo_rid = Some(args[i + 1].clone());
                i += 2;
            }
            "--cli" if i + 1 < args.len() => {
                cli_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_override = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    if revoke_flag {
        let mut st = load_import_state();
        st.consent = false;
        save_import_state(&st);
        println!("{}", serde_json::json!({"import": "revoked"}));
        return 0;
    }

    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };

    if let Some(rid) = undo_rid {
        match crate::ops::undo_run(&v, &rid) {
            Ok(msg) => {
                println!("{msg}");
                return 0;
            }
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }

    let mut st = load_import_state();
    if consent_flag {
        st.consent = true;
        st.distill = distill;
        if let Some(ref ov) = overlap_opt {
            st.overlap = ov.clone();
        }
        if let Some(ref c) = cli_override {
            st.cli = c.clone();
        }
        for r in &exclude_roots {
            if !r.is_empty() && !st.exclude_roots.contains(r) {
                st.exclude_roots.push(r.clone());
            }
        }
        st.at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        save_import_state(&st);
    }

    if (nightly || intraday) && !st.consent {
        println!(
            "{}",
            serde_json::json!({"import": "off", "reason": "no consent recorded"})
        );
        return 0;
    }

    if (nightly || intraday) && !local_only {
        distill = distill || st.distill;
        if cli_override.is_none() && !st.cli.is_empty() {
            cli_override = Some(st.cli.clone());
        }
    }
    if local_only {
        distill = false;
    }

    let _guard = match acquire_named_lock("import") {
        Ok(g) => g,
        Err(e) => {
            eprintln!("lock failed: {e}");
            return 1;
        }
    };

    if !explicit_files.is_empty() {
        let mut ok_cnt = 0usize;
        for f in &explicit_files {
            if import_single_file_unlocked(&v, f, None, None, None).is_ok() {
                ok_cnt += 1;
            }
        }
        println!(
            "{}",
            serde_json::json!({"import": "done", "files": explicit_files.len(), "updated": ok_cnt})
        );
        return 0;
    }

    let today = Local::now().date_naive();
    let (from_day, through_day) = if yesterday_only {
        let y = today - chrono::Duration::days(1);
        (y, y)
    } else if all_history {
        (NaiveDate::from_ymd_opt(1970, 1, 1).unwrap(), today)
    } else {
        let start = today - chrono::Duration::days((days - 1).max(0));
        (start, today)
    };

    emit_progress("scanning transcript files...");
    let candidates: Vec<(&'static str, PathBuf)> = discover_all_transcript_files()
        .into_iter()
        .filter(|(kind, _)| agent_filters.is_empty() || agent_filters.iter().any(|f| f == kind))
        .collect();
    let raw_sessions: Vec<RawSession> = candidates
        .par_iter()
        .filter_map(|(kind, p)| match *kind {
            "codex" => read_codex_transcript(p),
            "antigravity" => read_antigravity_transcript(p),
            "cursor" => read_cursor_transcript(p),
            "pi" => read_pi_transcript(p),
            _ => read_claude_transcript(p),
        })
        .collect();
    emit_progress(&format!(
        "scanned {} transcript files, parsed {} sessions",
        candidates.len(),
        raw_sessions.len()
    ));

    let folder = zones::path(&v, FOLDER_DEFAULT);
    let existing = index_existing_imported_pages(&folder);
    let en = zones::lang(&v) == "en";

    let mut all_excl = st.exclude_roots.clone();
    for r in exclude_roots {
        if !r.is_empty() && !all_excl.contains(&r) {
            all_excl.push(r);
        }
    }

    // Group session-day slices within `[from_day, through_day]` and deduplicate forks sharing `first_turn`
    let mut slices: Vec<(RawSession, NaiveDate, Vec<RawTurn>)> = Vec::new();
    for sess in raw_sessions {
        let proj_root = if sess.cwd.is_empty() {
            String::new()
        } else {
            project_root(&sess.cwd)
        };
        let excluded_root = !proj_root.is_empty()
            && all_excl
                .iter()
                .any(|r| proj_root == *r || proj_root.starts_with(&format!("{r}/")));
        if sess.nocapture || excluded_root || is_excluded_eval_session(&sess) {
            if !dry_run {
                let sid_tag = short_sid_tag(&sess.agent, &sess.session_id);
                for ((s, _), paths) in &existing {
                    if s == &sess.session_id || s == &sid_tag {
                        for p in paths {
                            let _ = fs::remove_file(p);
                        }
                    }
                }
            }
            continue;
        }
        let mut by_day: BTreeMap<NaiveDate, Vec<RawTurn>> = BTreeMap::new();
        for t in &sess.turns {
            if t.day >= from_day && t.day <= through_day {
                by_day.entry(t.day).or_default().push(t.clone());
            }
        }
        for (day, dturns) in by_day {
            if !dturns.is_empty() {
                slices.push((sess.clone(), day, dturns));
            }
        }
    }

    // First merge rollout splits sharing the exact same `(agent, sid_tag, day)` (e.g. Codex
    // `<sid>.jsonl.zst` + `<sid>_<child>.jsonl`) so a 1-turn sibling NEVER overwrites a 22-turn rollout!
    let mut merged_by_key: BTreeMap<(String, String, NaiveDate), (RawSession, Vec<RawTurn>)> =
        BTreeMap::new();
    for (sess, day, dturns) in slices {
        let key = (
            sess.agent.clone(),
            short_sid_tag(&sess.agent, &sess.session_id),
            day,
        );
        match merged_by_key.get_mut(&key) {
            None => {
                merged_by_key.insert(key, (sess, dturns));
            }
            Some((existing_sess, existing_turns)) => {
                if existing_sess.cwd.is_empty() && !sess.cwd.is_empty() {
                    existing_sess.cwd = sess.cwd;
                }
                if existing_sess.custom_title.is_empty() && !sess.custom_title.is_empty() {
                    existing_sess.custom_title = sess.custom_title;
                }
                existing_turns.extend(dturns);
            }
        }
    }

    let mut merged_slices: Vec<(RawSession, NaiveDate, Vec<RawTurn>)> = Vec::new();
    for ((_, _, day), (sess, mut all_turns)) in merged_by_key {
        all_turns.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.hm.cmp(&b.hm)));
        // Deduplicate identical turns within the same session-day (including aborted+resumed rollout splits
        // that differ by 1 minute in `hm`), keeping the fullest/latest answer!
        let mut dedup_turns: Vec<RawTurn> = Vec::new();
        let mut idx_by_key: HashMap<String, usize> = HashMap::new();
        for t in all_turns {
            let head: String = t.ask.chars().take(400).collect();
            let ask_key = compact_norm(&head);
            let dedup_key = if ask_key.chars().count() >= 12 {
                format!("ask|{ask_key}")
            } else {
                turn_fingerprint(&t)
            };
            if let Some(&pos) = idx_by_key.get(&dedup_key) {
                if t.answer.chars().count() >= dedup_turns[pos].answer.chars().count() {
                    dedup_turns[pos].answer = t.answer;
                    if t.hm != "--:--" {
                        dedup_turns[pos].hm = t.hm;
                    }
                    if !t.ts.is_empty() {
                        dedup_turns[pos].ts = t.ts;
                    }
                }
            } else {
                idx_by_key.insert(dedup_key, dedup_turns.len());
                dedup_turns.push(t);
            }
        }
        if !dedup_turns.is_empty() {
            merged_slices.push((sess, day, dedup_turns));
        }
    }

    // Cross-session fork deduplication: on the same `(day, first_turn_fp)`, keep the longest turn sequence first
    merged_slices.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.len().cmp(&a.2.len()))
            .then_with(|| a.0.session_id.cmp(&b.0.session_id))
    });
    let mut seen_turn_keys_by_day: HashMap<(NaiveDate, String), HashSet<String>> = HashMap::new();
    let mut deduped_slices = Vec::new();
    for (sess, day, dturns) in merged_slices {
        let fp0 = turn_fingerprint(&dturns[0]);
        let seen_set = seen_turn_keys_by_day.entry((day, fp0)).or_default();
        let unique_turns: Vec<RawTurn> = dturns
            .into_iter()
            .filter(|t| seen_set.insert(turn_fingerprint(t)))
            .collect();
        if !unique_turns.is_empty() {
            deduped_slices.push((sess, day, unique_turns));
        }
    }

    let mut pages_written = 0usize;
    let mut turns_total = 0usize;
    let mut distilled_cnt = 0usize;
    let mut distill_failed_cnt = 0usize;
    let mut guardrails_cnt = 0usize;
    let mut distill_attempt = 0usize;
    let mut agent_counts: BTreeMap<String, usize> = BTreeMap::new();
    let total_slices = deduped_slices.len();
    let needs_distill: Vec<bool> = deduped_slices
        .iter()
        .map(|(sess, day, dturns)| distill && !dry_run && slice_needs_distill(sess, *day, dturns, &existing))
        .collect();
    let pending_distill = needs_distill.iter().filter(|&&b| b).count().min(distill_max);
    emit_progress(&format!(
        "importing {total_slices} sessions (pending distill: {pending_distill})"
    ));

    for (idx, (sess, day, dturns)) in deduped_slices.iter().enumerate() {
        turns_total += dturns.len();
        *agent_counts.entry(sess.agent.clone()).or_insert(0) += 1;
        let allow_distill = distill && distilled_cnt < distill_max && needs_distill[idx];
        if allow_distill {
            distill_attempt += 1;
            emit_progress(&format!(
                "distilling {distill_attempt}/{pending_distill} ({} {})...",
                sess.agent, day
            ));
        }
        let (pw, dist_ok, dist_err, gw) = write_session_day_pages(
            &v,
            &folder,
            en,
            sess,
            *day,
            dturns,
            &existing,
            allow_distill,
            cli_override.as_deref(),
            model_override.as_deref(),
            dry_run,
        );
        pages_written += pw;
        guardrails_cnt += gw;
        if dist_ok {
            distilled_cnt += 1;
        }
        if dist_err {
            distill_failed_cnt += 1;
        }
        if allow_distill || (idx + 1) % 25 == 0 || idx + 1 == total_slices {
            emit_progress(&format!(
                "imported {}/{} sessions (pages: {}, distilled: {}, failed: {})",
                idx + 1,
                total_slices,
                pages_written,
                distilled_cnt,
                distill_failed_cnt
            ));
        }
    }

    let out = serde_json::json!({
        "import": if dry_run { "dry-run" } else { "done" },
        "from": from_day.format("%Y-%m-%d").to_string(),
        "through": through_day.format("%Y-%m-%d").to_string(),
        "sessions": deduped_slices.len(),
        "pages": pages_written,
        "turns": turns_total,
        "agents": agent_counts,
        "distilled": distilled_cnt,
        "distill_failed": distill_failed_cnt,
        "guardrails": guardrails_cnt,
    });
    println!("{out}");
    0
}

pub fn cli_import_claude_mem(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut db_path = env::var("LMEMORY_CLAUDE_MEM_DB")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".claude-mem/claude-mem.db"));
    let mut dry_run = false;
    let mut consent = false;
    let mut revoke = false;
    let mut nightly = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--db" if i + 1 < args.len() => {
                db_path = expand_tilde(&args[i + 1]);
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--consent" => {
                consent = true;
                i += 1;
            }
            "--revoke" => {
                revoke = true;
                i += 1;
            }
            "--nightly" => {
                nightly = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let st_path = state_dir().join("import-claude-mem.json");
    if revoke {
        let _ = atomic_write(&st_path, b"{\"consent\": false}\n");
        println!("{}", serde_json::json!({"claude_mem": "revoked"}));
        return 0;
    }
    if consent {
        let _ = atomic_write(&st_path, b"{\"consent\": true}\n");
    }
    if nightly {
        let has_consent = fs::read_to_string(&st_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("consent").and_then(|b| b.as_bool()))
            .unwrap_or(false);
        if !has_consent || !db_path.is_file() {
            println!("{}", serde_json::json!({"claude_mem": "off"}));
            return 0;
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        return 2;
    };
    if !db_path.is_file() {
        println!("{}", serde_json::json!({"claude_mem": "missing", "db": db_path.display().to_string()}));
        return 0;
    }
    let Ok(con) = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return 0;
    };
    let mut count = 0usize;
    if let Ok(mut stmt) = con.prepare(
        "SELECT project, title, narrative, created_at FROM observations
         WHERE type IN ('decision','change','feature','bugfix','refactor')
         ORDER BY id DESC LIMIT 120",
    ) {
        let mut by_proj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
            ))
        }) {
            for (proj, title, narr, at) in rows.flatten() {
                let p = if proj.trim().is_empty() {
                    "general".to_string()
                } else {
                    safe_title_slug(&proj, 32)
                };
                let day = at.chars().take(10).collect::<String>();
                by_proj.entry(p).or_default().push(format!(
                    "- ({day}) **{}**: {}",
                    redact(&title),
                    clean_trunc(&narr, 240)
                ));
                count += 1;
            }
        }
        if !dry_run {
            let out_dir = zones::path(&v, "02 经验与方法/从 claude-mem 导入");
            let _ = fs::create_dir_all(&out_dir);
            for (proj, bullets) in by_proj {
                let dst = out_dir.join(format!("{proj} 的决定（claude-mem）.md"));
                let content = format!(
                    "---\ntitle: \"{proj} 的决定（claude-mem）\"\ntype: method\nstatus: candidate\nsource: lmemory-claude-mem\n---\n\n# {proj} 的决定（claude-mem）\n\n{}\n",
                    bullets.join("\n")
                );
                let _ = atomic_write(&dst, content.as_bytes());
            }
        }
    }
    println!(
        "{}",
        serde_json::json!({"claude_mem": if dry_run { "dry-run" } else { "done" }, "observations": count})
    );
    0
}

pub fn cli_pi_backfill(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut merged: Vec<String> = vec!["--agents".to_string(), "pi".to_string()];
    let has_window = args
        .iter()
        .any(|a| matches!(a.as_str(), "--days" | "--yesterday" | "--all" | "--all-history"));
    if !has_window {
        merged.push("--all".to_string());
    }
    merged.extend(args.iter().cloned());
    cli_import(vault_opt, &merged)
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*NO_CAPTURE_RE,
        &*UNSAFE_FNAME_RE,
        &*CURSOR_QUERY_RE,
        &*EXT_TOOL_CALL_RE,
    ] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_read_pi_transcript_v3_tree_and_filters() {
        let dir = env::temp_dir().join(format!("lmemory-pi-test-{}", std::process::id()));
        let proj = dir.join("--Users-libo-projects-demo--");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&proj).unwrap();

        let sid = "019fd764-d007-7f55-ab9f-a7c6a21febb8";
        let fpath = proj.join("session.jsonl");
        let rows = [
            serde_json::json!({"type":"session","version":3,"id":sid,"timestamp":"2026-08-06T14:05:36.135Z","cwd":"/work/demo"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-06T14:06:00.000Z","message":{"role":"user","content":[{"type":"text","text":"第一步怎么做"}]}}),
            serde_json::json!({"type":"message","id":"a1_tool","parentId":"u1","timestamp":"2026-08-06T14:06:02.000Z","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"text","text":"调用工具中"}]}}),
            serde_json::json!({"type":"message","id":"a1_alt","parentId":"a1_tool","timestamp":"2026-08-06T14:06:05.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"被切换掉的分支回答"}]}}),
            serde_json::json!({"type":"message","id":"a1_ok","parentId":"a1_tool","timestamp":"2026-08-06T14:06:10.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"thinking","thinking":"internal"},{"type":"text","text":"这是最终回答"}]}}),
            serde_json::json!({"type":"message","id":"u2","parentId":"a1_ok","timestamp":"2026-08-06T14:07:00.000Z","message":{"role":"user","content":[{"type":"text","text":"未完成的追问"}]}}),
        ];
        fs::write(
            &fpath,
            rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();

        let sess = read_pi_transcript(&fpath).expect("should parse pi session");
        assert_eq!(sess.agent, "pi");
        assert_eq!(sess.session_id, sid);
        assert_eq!(sess.cwd, "/work/demo");
        assert_eq!(sess.turns.len(), 1);
        assert_eq!(sess.turns[0].ask, "第一步怎么做");
        assert_eq!(sess.turns[0].answer, "这是最终回答");

        // Temp cwd must be excluded
        let tmp_f = proj.join("tmp_eval.jsonl");
        let tmp_rows = [
            serde_json::json!({"type":"session","version":3,"id":"019fd764-d007-7f55-ab9f-a7c6a21febb9","timestamp":"2026-08-06T14:05:36.135Z","cwd":"/var/folders/xx/T/openbot-profile-123"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-06T14:06:00.000Z","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-06T14:06:10.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}),
        ];
        fs::write(
            &tmp_f,
            tmp_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        assert!(read_pi_transcript(&tmp_f).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_antigravity_single_turn_eval_filtered() {
        let dir = env::temp_dir().join(format!("lmemory-agy-eval-{}", std::process::id()));
        let logs = dir.join("11111111-2222-3333-4444-555555555555/.system_generated/logs");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&logs).unwrap();
        let f = logs.join("transcript_full.jsonl");
        let rows = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-11-30T10:00:00Z","content":"你是客观严谨的评测裁判，请打分"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"OK"}),
        ];
        fs::write(
            &f,
            rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        assert!(read_antigravity_transcript(&f).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_cli_import_all_history_pi_and_agents_filter() {
        let _g = ENV_LOCK.lock().unwrap();
        let base = env::temp_dir().join(format!("lmemory-import-all-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let pi_proj = base.join("pi-sessions/--Users-libo-projects-demo--");
        let vault = base.join("vault");
        let state = base.join("state");
        fs::create_dir_all(&pi_proj).unwrap();
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&state).unwrap();

        let old_sid = "019fd764-d007-7f55-ab9f-a7c6a21febb1";
        let fpath = pi_proj.join("old.jsonl");
        let rows = [
            serde_json::json!({"type":"session","version":3,"id":old_sid,"timestamp":"2026-08-01T10:00:00.000Z","cwd":"/work/demo"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-01T10:01:00.000Z","message":{"role":"user","content":[{"type":"text","text":"历史问题 A"}]}}),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-01T10:01:05.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"历史回答 A"}]}}),
        ];
        fs::write(
            &fpath,
            rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();

        env::set_var("LMEMORY_PI_SESSIONS", base.join("pi-sessions"));
        env::set_var("LMEMORY_STATE_DIR", &state);
        env::set_var("LMEMORY_CLAUDE_PROJECTS", base.join("empty-claude"));
        env::set_var("LMEMORY_CODEX_SESSIONS", base.join("empty-codex"));
        env::set_var("LMEMORY_CURSOR_PROJECTS", base.join("empty-cursor"));
        env::set_var("LMEMORY_ANTIGRAVITY_BRAIN", "");

        let rc = cli_import(
            Some(&vault),
            &[
                "--all".to_string(),
                "--agents".to_string(),
                "pi".to_string(),
                "--local".to_string(),
            ],
        );
        assert_eq!(rc, 0);
        let excerpt_dir = vault.join("05 时间日志/会话摘录");
        let written: Vec<_> = fs::read_dir(&excerpt_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(written.len(), 1);
        assert!(written[0].starts_with("2026-08-01｜"));

        env::remove_var("LMEMORY_PI_SESSIONS");
        env::remove_var("LMEMORY_STATE_DIR");
        env::remove_var("LMEMORY_CLAUDE_PROJECTS");
        env::remove_var("LMEMORY_CODEX_SESSIONS");
        env::remove_var("LMEMORY_CURSOR_PROJECTS");
        env::remove_var("LMEMORY_ANTIGRAVITY_BRAIN");
        let _ = fs::remove_dir_all(&base);
    }
}
