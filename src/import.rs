use crate::config::{acquire_named_lock, atomic_write, expand_tilde, home_dir, project_root, state_dir};
use crate::markdown::{parse_page_turns, split_frontmatter, turn_evidence, TurnEvidence};
use crate::redact::{is_automated_prompt, is_machine_noise, redact, redact_secrets_always, unwrap_user_text};
use crate::zones;
use chrono::{DateTime, FixedOffset, Local, NaiveDate, TimeZone, Utc};
use once_cell::sync::Lazy;
use rayon::prelude::*;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub(crate) mod live;
pub(crate) mod admission;
pub(crate) mod privacy;
mod queue;
mod review;
mod rules;
pub(crate) mod sources;

pub const FOLDER_DEFAULT: &str = "05 时间日志/会话摘录";
pub const MARK_SOURCE: &str = "lmemory-import";
pub const PAGE_MAX_CHARS: usize = 140_000;
pub const SEGMENT_CHARS: usize = 6_000;

static NO_CAPTURE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)#(?:不记|nocapture)(?:$|[^0-9a-z_])").unwrap());
static UNSAFE_FNAME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"[\\/:*?"<>|#^\[\]\n\r\t]+"#).unwrap());
static CURSOR_QUERY_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<user_query>\s*(.*?)\s*</user_query>").unwrap());
static CURSOR_TIME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)<timestamp>\s*(?:[a-z]+,\s*)?([a-z]{3,9})\s+(\d{1,2}),\s*(\d{4}),\s*(\d{1,2}):(\d{2})\s*(AM|PM)?\s*\(UTC([+-])(\d{1,2})(?::(\d{2}))?\)\s*</timestamp>").unwrap());
static EXT_TOOL_CALL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)\[external_agent_tool_call:[^\]]*\].*?\[/external_agent_tool_call\]").unwrap());
static EXEC_JS_CMD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"tools\.exec_command\(\s*\{\s*cmd\s*:\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`([^`]*)`)"#).unwrap());
static JS_GET_APP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"getApp\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap());
static URL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"https?://[^\s"'`<>)]+"#).unwrap());
static EGO_OP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?s)(?:taskSpace|page\.(?:goto|click|fill|type|selectOption|setInputFiles|waitForSelector|waitForURL))\(\s*(?:'([^']{1,140})'|"([^"]{1,140})"|`([^`]{1,140})`)"#).unwrap());
static EGO_LABEL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"label\s*:\s*['"]([^'"]{1,80})['"]"#).unwrap());

const MAX_ACTIONS_PER_TURN: usize = 16;

pub fn has_no_capture_marker(text: &str) -> bool {
    NO_CAPTURE_RE.is_match(crate::redact::strip_host_prompt(text.trim_start()))
}
fn emit_progress(msg: &str) { if env::var("LMEMORY_PROGRESS").ok().as_deref() == Some("1") { eprintln!("[progress] {msg}"); } }

pub fn capture_disabled_by_env() -> bool {
    ["LMEMORY_NO_QUERY_LOG", "LMEMORY_NO_CAPTURE", "ZEROGROK_CHILD_RUN"].iter().any(|k| env::var(k).ok().as_deref().map(str::trim) == Some("1"))
}

pub fn is_eval_or_temp_cwd(cwd: &str) -> bool {
    let n = cwd.trim().replace('\\', "/").to_lowercase();
    !n.is_empty() && (n == "/tmp" || n.starts_with("/tmp/") || n == "/private/tmp" || n.starts_with("/private/tmp/")
        || n.starts_with("/var/folders/") || n.starts_with("/private/var/folders/") || n.contains("/t/tmp")
        || ["lmemory-llm-", "lmemory-probe-", "eval-antigravity-", "rw-agy-", "judge-agy-", "slot-"].iter().any(|p| n.contains(p)))
}

pub fn is_eval_prompt_text(text: &str) -> bool {
    let mut s = text.trim_start();
    if let Some(r) = s.strip_prefix("/plan ") { s = r.trim_start(); }
    s.starts_with("把下面每一条历史对话改写成【普通用户") || s.starts_with("你是客观严谨的评测裁判") || s.starts_with("[System Instructions]") || s.starts_with("你是独立只读复核者")
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ImportState {
    #[serde(default)] pub consent: bool,
    #[serde(default)] pub distill: bool,
    #[serde(default = "default_overlap")] pub overlap: String,
    #[serde(default)] pub exclude_roots: Vec<String>,
    #[serde(default)] pub cli: String,
    // Older installs have no channel list. A new explicit selection is a persistent allowlist.
    #[serde(default)] pub agents: Vec<String>,
    #[serde(default)] pub history_scope: String,
    #[serde(default)] pub queue_id: String,
    #[serde(default)] pub at: String,
    #[serde(flatten)] pub extra: BTreeMap<String, Value>,
}
impl ImportState {
    pub(crate) fn is_exclusion_only(&self) -> bool {
        !self.consent
            && self.at.is_empty()
            && !self.exclude_roots.is_empty()
            && self.agents.is_empty()
            && self.history_scope.is_empty()
            && !self.distill
            && self.queue_id.is_empty()
    }
    pub(crate) fn allows_model(&self) -> bool {
        self.consent && self.distill
    }
    fn capture_since(&self) -> Result<Option<DateTime<FixedOffset>>, String> {
        if self.extra.get("past_imported") == Some(&Value::Bool(false)) {
            DateTime::parse_from_rfc3339(&self.at).map(Some).map_err(|_| "capture start time is unavailable".into())
        } else {
            Ok(None)
        }
    }
    fn since_for(&self, agent: &str) -> Result<Option<DateTime<FixedOffset>>, String> {
        let common = self.capture_since()?;
        if canonical_agent(agent) != "opencode" { return Ok(common); }
        let Some(value) = self.extra.get("opencode_local_since") else { return Ok(common) };
        let since = DateTime::parse_from_rfc3339(value.as_str().unwrap_or_default())
            .map_err(|_| "invalid OpenCode consent boundary")?;
        Ok(Some(common.map_or(since, |dt| dt.max(since))))
    }
    fn local_only(&self, agent: &str) -> bool {
        canonical_agent(agent) == "opencode" && self.extra.contains_key("opencode_local_since")
    }
    fn includes(&self, agent: &str) -> bool {
        if self.agents.is_empty() {
            return !matches!(canonical_agent(agent), "opencode" | "gemini-cli");
        }
        self.agents.iter().any(|a| canonical_agent(a) == canonical_agent(agent))
    }
    pub(crate) fn applies_to(&self, vault: &Path) -> bool {
        self.history_scope.is_empty() || self.history_scope == crate::config::vault_lock_key(vault)
    }
}

pub(crate) fn local_only_agent(agent:&str)->bool {
    canonical_agent(agent)=="opencode" && read_import_state().map_or(true,|s|s.local_only(agent))
}

fn canonical_agent(agent: &str) -> &str {
    match agent {
        "agy" => "antigravity",
        "claude" | "claude_code" => "claude-code",
        "gemini" | "gemini_cli" => "gemini-cli",
        "open-code" => "opencode",
        name => name,
    }
}

pub(crate) fn agent_allowed(agent: &str) -> bool {
    read_import_state().is_ok_and(|st| st.includes(agent))
}

pub(crate) fn model_consent(vault: &Path) -> bool {
    read_import_state().is_ok_and(|st| st.applies_to(vault) && st.allows_model())
}

pub(crate) fn resume_after_capture(vault: &Path) {
    let st = load_import_state();
    if st.allows_model() && st.applies_to(vault) && !st.queue_id.is_empty() && queue::needs_work(vault, &st) {
        let mut result = Value::Null;
        if queue::command(vault, "--resume", false, None, &mut result) != 0 {
            eprintln!("lmemory: history incomplete, inspect import --queue-status");
        }
    }
}

pub(crate) fn model_selector(requested: Option<&str>) -> Option<String> {
    let saved = load_import_state();
    let saved_cli = saved.cli.trim();
    if saved.allows_model() && !saved_cli.is_empty() && saved_cli != "auto" {
        return Some(saved_cli.to_string());
    }
    requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| (saved.allows_model() && !saved_cli.is_empty()).then(|| saved_cli.to_string()))
}

fn default_overlap() -> String { "auto".into() }
pub(crate) fn read_import_state() -> Result<ImportState, String> {
    match fs::read(state_dir().join("import.json")) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| format!("invalid import.json: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ImportState::default()),
        Err(e) => Err(format!("cannot read import.json: {e}")),
    }
}
pub fn load_import_state() -> ImportState { read_import_state().unwrap_or_default() }
pub(crate) fn write_verified(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if fs::read(path).map_err(|e| format!("{}: {e}", path.display()))? != bytes {
        return Err(format!("readback mismatch: {}", path.display()));
    }
    Ok(())
}
pub fn save_import_state(st: &ImportState) -> Result<(), String> {
    let _policy=privacy::policy_lock()?;
    write_verified(&state_dir().join("import.json"), &serde_json::to_vec_pretty(st).map_err(|e| e.to_string())?)
}
pub(crate) fn matches_exclusion(cwd: &str, roots: &[String]) -> bool {
    if cwd.trim().is_empty() || roots.is_empty() { return false; }
    let project = project_root(cwd);
    let source = fs::canonicalize(expand_tilde(cwd)).unwrap_or_else(|_| expand_tilde(cwd));
    // Preserve the requested exclusion path across repo moves. Keep protecting older
    // pages for which only the enclosing Git project was recorded.
    roots.iter().filter(|r| !r.is_empty()).any(|r| source.starts_with(r)
        || Path::new(&project).starts_with(r) || project == project_root(r))
}
pub(crate) fn excluded_project(cwd: &str) -> bool {
    read_import_state().map_or(true, |st| matches_exclusion(cwd, &st.exclude_roots))
}

#[derive(Debug, Clone)]
struct ActionResult { line:usize, operation:String, exit:i32 }
#[derive(Debug,Clone)]
pub struct RawTurn { pub ts: String, pub day: NaiveDate, pub hm: String, pub ask: String, pub answer: String, pub actions: Vec<String>, complete: bool, outcomes:Vec<ActionResult>, prior_answers: Vec<String> }
impl RawTurn {
    fn eligible(&self)->bool { self.complete && !self.answer.trim().is_empty() }
}
#[derive(Debug, Clone)]
pub(crate) struct RawSession { pub(crate) agent: String, pub(crate) project_hint: String, pub(crate) session_id: String, pub(crate) cwd: String, pub(crate) custom_title: String, pub(crate) turns: Vec<RawTurn>, pub(crate) marker: CaptureMark }

/// Stop processing automated envelopes without conferring authority to delete.
#[derive(Debug,Default,Clone,Copy,PartialEq,Eq,PartialOrd,Ord)]
pub(crate) enum CaptureMark {
    #[default]
    None,
    Skip,
    User,
}
impl CaptureMark {
    pub(crate) fn blocked(self)->bool{self!=Self::None}
    fn parse(&mut self,parts:&[impl AsRef<str>])->(Vec<String>,bool){
        let mut restricted=false;
        let (asks,boundary)=import_questions(parts,&mut restricted);
        if restricted {
            let mark=if asks.iter().any(|s|has_no_capture_marker(s)){Self::User}else{Self::Skip};
            *self=(*self).max(mark);
        }
        (asks,boundary)
    }
}
struct DistillGuardrail {
    when: String,
    wrong: String,
    rule: String,
    scope: String,
    category: String,
    turn: usize,
    topic: Option<String>,
}

impl DistillGuardrail {
    fn from_item(item: crate::extract::MemoryItem, offset: usize) -> Self {
        let topic = (!item.slot.trim().is_empty() && !item.entity.trim().is_empty()).then(|| {
            crate::config::sha256_hex(format!("{}\0{}", item.entity.trim(), item.slot.trim()).to_lowercase().as_bytes())
        });
        Self {
            turn: offset + item.turn_idx,
            when: item.when,
            wrong: item.old_value,
            rule: item.value,
            scope: item.scope,
            category: item.category,
            topic,
        }
    }
}

pub(crate) fn is_excluded_eval_session(s: &RawSession) -> bool { is_eval_or_temp_cwd(&s.cwd) || s.turns.first().is_some_and(|t| is_eval_prompt_text(&t.ask)) }

pub(crate) const MAX_TRANSCRIPT_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

pub(crate) fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    buf.clear();
    let mut discarding = false;
    loop {
        let avail = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                buf.clear();
                return Err(e);
            }
        };
        if avail.is_empty() {
            if discarding {
                return Ok(BoundedLine::TooLong);
            }
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let nl = avail.iter().position(|&b| b == b'\n');
        let take = nl.map_or(avail.len(), |i| i + 1);
        if discarding {
            reader.consume(take);
            if nl.is_some() {
                return Ok(BoundedLine::TooLong);
            }
            continue;
        }
        let body = nl.map_or(avail, |i| &avail[..i]);
        if buf.len().saturating_add(body.len()) > max_bytes {
            buf.clear();
            buf.shrink_to(0);
            reader.consume(take);
            if nl.is_some() {
                return Ok(BoundedLine::TooLong);
            }
            discarding = true;
            continue;
        }
        buf.extend_from_slice(body);
        reader.consume(take);
        if nl.is_some() {
            break;
        }
    }
    while buf.last().is_some_and(|&b| b == b'\r' || b == b'\n') {
        buf.pop();
    }
    std::str::from_utf8(buf)
        .map(|s| BoundedLine::Line(s.to_owned()))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn parse_ts_local(ts: &str, fb: NaiveDate) -> (NaiveDate, String) {
    if ts.trim().is_empty() { return (fb, "--:--".into()); }
    if let Ok(dt) = DateTime::parse_from_rfc3339(ts.trim()) {
        let loc = dt.with_timezone(&Local); return (loc.date_naive(), loc.format("%H:%M").to_string());
    }
    if ts.len() >= 16 && ts.as_bytes()[10] == b'T' {
        if let Ok(d) = NaiveDate::parse_from_str(&ts[..10], "%Y-%m-%d") { return (d, ts[11..16].into()); }
    }
    (fb, "--:--".into())
}

fn file_fallback_day(path: &Path) -> NaiveDate {
    fs::metadata(path).ok().and_then(|m| m.modified().ok()).map(|st| DateTime::<Local>::from(st).date_naive()).unwrap_or_else(|| Local::now().date_naive())
}

fn clean_trunc(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars { flat } else { format!("{}…", flat.chars().take(max_chars.saturating_sub(1)).collect::<String>().trim_end()) }
}
fn format_role_lines(text: &str) -> String { text.replace("\r\n", "\n").lines().map(str::trim_end).collect::<Vec<_>>().join("\n  ") }
fn safe_title_slug(raw: &str, max_chars: usize) -> String {
    let cleaned = UNSAFE_FNAME_RE.replace_all(raw.trim(), " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = cleaned.chars().take(max_chars).collect();
    let trimmed = cut.trim().trim_matches('.');
    if trimmed.is_empty() { "untitled".into() } else { trimmed.into() }
}

fn extract_content_texts(val: &Value, allowed: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    match val {
        Value::String(s) => if !s.trim().is_empty() { out.push(s.clone()); },
        Value::Array(arr) => for item in arr {
            match item {
                Value::String(s) => if !s.trim().is_empty() { out.push(s.clone()); },
                Value::Object(map) => {
                    let tp = map.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    if allowed.is_empty() || allowed.contains(&tp) {
                        if let Some(t) = map.get("text").or_else(|| map.get("content")).and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) { out.push(t.into()); }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionFormat {
    Current, Legacy,
    // Archived manifests cover the old unfiltered representation. Recreate that
    // representation for digest comparison only. Its turns are never eligible.
    ReceiptV1, ReceiptLegacy,
}
impl ActionFormat {
    fn legacy(self)->bool{matches!(self,Self::Legacy|Self::ReceiptLegacy)}
    fn receipt(self)->bool{matches!(self,Self::ReceiptV1|Self::ReceiptLegacy)}
}

fn push_turn_action(actions: &mut Vec<String>, summary: Option<String>, format: ActionFormat) {
    let Some(s) = summary.map(|x| x.trim().to_string()).filter(|x| !x.is_empty()) else { return; };
    if actions.iter().any(|existing| existing == &s) { return; }
    if actions.len() >= MAX_ACTIONS_PER_TURN && format.legacy() {
        actions.remove(8);
    } else if actions.len() >= MAX_ACTIONS_PER_TURN {
        // Reserve the middle of long workflows for connections, verification and cleanup.
        let priority = |x:&str| ["port-forward", "ssh ", "dbeaver", "read only", "read-only", "rollback", "cleanup", "只读", "回读", "验收", "关闭"]
            .iter().any(|term| x.to_lowercase().contains(term));
        let pos = (4..actions.len()-3).chain(0..4).find(|&i| !priority(&actions[i]));
        if pos.is_none() && !priority(&s) { return; }
        actions.remove(pos.unwrap_or(4));
    }
    actions.push(s);
}

fn is_high_signal_config_path(p: &str) -> bool {
    let l = p.to_lowercase();
    ["data-sources.json", ".dbeaver", "hooks.json", "launchagents", ".plist", "jenkins", "docker-compose", "nginx", "my.cnf", "config.toml", "settings.json", ".sql", ".env", "systemd", ".service"]
        .iter().any(|k| l.contains(k))
}

fn is_high_signal_shell_cmd(cmd: &str) -> bool {
    let l = cmd.to_lowercase();
    let trimmed = l.trim();
    if trimmed.is_empty() || trimmed.starts_with("cat ") || trimmed.starts_with("nl ") || trimmed.starts_with("head ")
        || trimmed.starts_with("tail ") || trimmed.starts_with("wc ") || trimmed.starts_with("pwd") || trimmed.starts_with("ls ")
        || trimmed.starts_with("which ") || trimmed.starts_with("command -v ") || trimmed.starts_with("echo ")
        || trimmed.starts_with("ego-browser skill")
    {
        return false;
    }
    if trimmed.starts_with("sed -n ") && !is_high_signal_config_path(trimmed) {
        return false;
    }
    let has_real_op = [
        "ego-browser", "dbeaver", "data-sources.json", "xterminal", "mysql", "psql", "sqlite", "allowpublickeyretrieval",
        "lsof ", "nc ", "ssh ", "scutil", "launchctl", "plutil", "docker", "kubectl", "jenkins", "curl ", "http.server",
        "python3 ", "node ", "npm ", "pnpm ", "cargo ", "agy ", "git commit", "git push", "git merge", "git rebase",
        "git tag", "git worktree", "chmod ", "cp ", "mv ", "mkdir ", "sed -i", "tee ",
    ].iter().any(|k| l.contains(k)) || is_high_signal_config_path(trimmed);
    if !has_real_op {
        return false;
    }
    if ["rg ", "grep ", "git status", "git diff", "git log", "git rev-parse", "git show"]
        .iter().any(|p| trimmed.starts_with(p))
    {
        return [
            "ego-browser", "dbeaver", "data-sources.json", "xterminal", "mysql", "psql", "launchctl",
            "docker", "kubectl", "jenkins", "ssh ", "curl ", "sed -i", "tee ",
        ].iter().any(|k| l.contains(k));
    }
    true
}

fn summarize_ego_browser_cmd(cmd: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in URL_RE.find_iter(cmd).take(2) {
        let u = clean_trunc(c.as_str(), 90);
        if !parts.contains(&u) { parts.push(u); }
    }
    for cap in EGO_OP_RE.captures_iter(cmd).take(6) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
            let tok = clean_trunc(m.as_str(), 70);
            if !tok.is_empty() && !parts.contains(&tok) { parts.push(tok); }
        }
    }
    for cap in EGO_LABEL_RE.captures_iter(cmd).take(4) {
        let lbl = clean_trunc(&cap[1], 50);
        if !lbl.is_empty() && !parts.contains(&lbl) { parts.push(lbl); }
    }
    let body = if parts.is_empty() { clean_trunc(cmd, 160) } else { clean_trunc(&parts.join(" | "), 180) };
    format!("browser[ego-browser]: {}", redact_secrets_always(&body))
}

fn extract_shell_commands(raw_args: &str, format: ActionFormat) -> Vec<String> {
    if let Ok(v) = serde_json::from_str::<Value>(raw_args) {
        for k in ["cmd", "CommandLine", "command", "script"] {
            if let Some(s) = v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                return vec![s.to_string()];
            }
        }
    }
    let mut out = Vec::new();
    // Only literal terminal commands. Never archive arbitrary GUI fields or evaluate scripts.
    static INPUT: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?s)(?:["'](?:type_text|insert_text|typeText|set_value)["'][^;]{0,240}?\b(?:text|value)["']?\s*:\s*|(?:paste|typeText|insertText)\(\s*)["']([^"'\r\n]{1,1024})["']"#).unwrap());
    static TERMINAL: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:timeout\s+\d+[smh]?\s+)?(?:kubectl|ssh|docker|psql|mysql|git|curl|lsof|nc|cargo|npm|pnpm)\s").unwrap());
    for cap in INPUT.captures_iter(raw_args) {
        let s = cap[1].trim();
        if !format.legacy() && TERMINAL.is_match(s) && !crate::redact::contains_raw_secret(s) {
            out.push(s.to_string());
        }
    }
    for cap in EXEC_JS_CMD_RE.captures_iter(raw_args) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
            let s = m.as_str().replace("\\n", " ").replace("\\\"", "\"");
            if !s.trim().is_empty() { out.push(s); }
        }
    }
    if out.is_empty() && !raw_args.contains("write_stdin") && raw_args.contains("tools.") {
        for m in URL_RE.find_iter(raw_args).take(2) {
            out.push(format!("open {}", m.as_str()));
        }
    }
    out
}

fn summarize_tool_action(tool_name: &str, raw_args: &str, format: ActionFormat) -> Option<String> {
    let tool = tool_name.trim().to_lowercase();
    if tool.is_empty()
        || tool.contains("lmemory_")
        || matches!(tool.as_str(), "wait" | "write_stdin" | "update_running_summary" | "update_focus" | "update_steps" | "list_dir" | "glob" | "manage_subagents" | "manage_task" | "search_web")
        || tool.starts_with("codegraph_")
        || tool.contains("batch_search")
        || tool.contains("quick_outline")
        || tool.contains("read_slices")
    {
        return None;
    }

    let parsed = serde_json::from_str::<Value>(raw_args).ok();
    if matches!(tool.as_str(), "read_file" | "view_file" | "open_file") {
        let path = parsed.as_ref().and_then(|v| v.get("Path").or_else(|| v.get("path")).or_else(|| v.get("file_path")).and_then(Value::as_str)).unwrap_or("");
        return is_high_signal_config_path(path).then(|| format!("read: {}", clean_trunc(&redact_secrets_always(path), 140)));
    }

    if tool == "js" || tool.ends_with("__js") {
        let title = parsed.as_ref().and_then(|v| v.get("title").and_then(Value::as_str)).unwrap_or("").trim();
        let code = parsed.as_ref().and_then(|v| v.get("code").and_then(Value::as_str)).unwrap_or(raw_args);
        let has_ui_mut = ["click(", "paste(", "type", "press", "hotkey", "performsecondaryaction", "setvalue", "getapp(", "dblclick"]
            .iter().any(|k| code.to_lowercase().contains(k));
        if title.is_empty() && !has_ui_mut {
            return None;
        }
        let app = JS_GET_APP_RE.captures(code).map(|c| c[1].to_string()).unwrap_or_else(|| "desktop".into());
        let mut details = Vec::new();
        if !title.is_empty() { details.push(clean_trunc(title, 90)); }
        for m in URL_RE.find_iter(code).take(1) { details.push(clean_trunc(m.as_str(), 80)); }
        let safe_code = redact_secrets_always(code);
        if details.is_empty() {
            details.push(clean_trunc(&safe_code, 140));
        } else if !code.to_lowercase().contains("existingsecret") && !code.to_lowercase().contains("password") {
            if let Some(p_idx) = safe_code.find("paste(") {
                let frag = clean_trunc(&safe_code[p_idx..], 70);
                if !frag.is_empty() { details.push(frag); }
            }
        }
        return Some(format!("gui[{app}]: {}", redact_secrets_always(&details.join(" | "))));
    }

    if matches!(tool.as_str(), "click" | "double_click" | "right_click" | "type_text" | "press_key" | "hotkey" | "launch_app" | "invoke_menu" | "set_value" | "drag")
        || tool.contains("cua-driver")
    {
        let summary = parsed.as_ref().map(|v| {
            ["app", "appName", "menu", "menuPath", "label", "target", "keys", "text", "value"]
                .iter().filter_map(|k| v.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                .map(|s| clean_trunc(s, 70)).collect::<Vec<_>>().join(" | ")
        }).filter(|s| !s.is_empty()).unwrap_or_else(|| clean_trunc(raw_args, 140));
        return Some(format!("gui[{tool}]: {}", redact_secrets_always(&summary)));
    }

    if tool.starts_with("browser_") || tool.starts_with("playwright_") || tool.contains("ego_browser") {
        let summary = parsed.as_ref().map(|v| {
            ["url", "selector", "label", "text", "value", "action"]
                .iter().filter_map(|k| v.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                .map(|s| clean_trunc(s, 80)).collect::<Vec<_>>().join(" | ")
        }).filter(|s| !s.is_empty()).unwrap_or_else(|| clean_trunc(raw_args, 140));
        return Some(format!("browser[{tool}]: {}", redact_secrets_always(&summary)));
    }

    if matches!(tool.as_str(), "edit_file" | "write_file" | "apply_patch" | "fast_apply_edits" | "edit" | "write") {
        let path = parsed.as_ref().and_then(|v| {
            v.get("Path").or_else(|| v.get("path")).or_else(|| v.get("file_path")).or_else(|| v.get("target_file")).and_then(Value::as_str).map(String::from)
                .or_else(|| v.get("edits").and_then(Value::as_array).map(|arr| {
                    arr.iter().filter_map(|e| e.get("path").and_then(Value::as_str)).take(3).collect::<Vec<_>>().join(", ")
                }))
        }).unwrap_or_else(|| clean_trunc(raw_args, 120));
        if path.contains(".closed-loop/") { return None; }
        return (!path.trim().is_empty()).then(|| format!("edit: {}", clean_trunc(&redact_secrets_always(&path), 160)));
    }

    if matches!(tool.as_str(), "exec" | "exec_command" | "run_command" | "bash" | "shell_command" | "codemode") {
        let cmds = extract_shell_commands(raw_args, format);
        let mut kept = Vec::new();
        for c in cmds {
            if c.contains("ego-browser") && c.contains("nodejs") {
                kept.push(summarize_ego_browser_cmd(&c));
            } else if is_high_signal_shell_cmd(&c) {
                kept.push(format!("cmd: {}", clean_trunc(&redact_secrets_always(&c), 170)));
            }
        }
        return (!kept.is_empty()).then(|| clean_trunc(&kept.join(" ; "), 200));
    }

    if tool.contains("web__run") {
        let urls: Vec<String> = URL_RE.find_iter(raw_args).take(2).map(|m| clean_trunc(m.as_str(), 100)).collect();
        return (!urls.is_empty()).then(|| format!("web: {}", redact_secrets_always(&urls.join(", "))));
    }

    None
}

// A generated turn must close the preceding human turn even if its own text is discarded.
fn import_questions(parts: &[impl AsRef<str>], nocap: &mut bool) -> (Vec<String>, bool) {
    let mut boundary = false;
    let mut asks = Vec::new();
    for part in parts {
        let raw = part.as_ref();
        let text = unwrap_user_text(raw);
        let automated = is_automated_prompt(&text)
            || (text.is_empty() && !raw.trim().is_empty() && crate::redact::strip_host_prompt(raw.trim()).is_empty());
        if !automated && (is_machine_noise(raw) || is_machine_noise(&text)) { continue; }
        *nocap|=has_no_capture_marker(&text);
        if automated {boundary=true;}else{asks.push(text);}
    }
    (asks, boundary)
}

fn read_codex_transcript(path: &Path) -> Option<RawSession> {
    read_codex_turns(path, false).map(|(session,_,_)| session)
}

fn codex_child(pl: &serde_json::Map<String, Value>) -> bool {
    pl.get("source").is_some_and(|s| s.get("subagent").is_some() ||
        s.as_str().is_some_and(|x| x.contains("subagent") || x.contains("thread_spawn")))
        || pl.get("parent_thread_id").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
        || pl.get("originator").and_then(Value::as_str).is_some_and(|s| s.contains("exec"))
}

pub(crate) fn is_codex_child_transcript(path: &Path, sid: &str) -> bool {
    if path.is_symlink() || path.components().any(|c| c.as_os_str() == "subagents") {
        return true;
    }
    if path.is_file() {
        if let Some(meta) = fs::File::open(path).ok()
            .and_then(|f| BufReader::new(std::io::Read::take(f, 2 * 1024 * 1024)).lines().next())
            .and_then(Result::ok)
            .and_then(|line| serde_json::from_str::<Value>(&line).ok())
            .filter(|m| m["type"] == "session_meta")
        {
            if meta["payload"].as_object().is_some_and(codex_child) {
                return true;
            }
            if !sid.is_empty() && meta["payload"]["id"].as_str().is_some_and(|id| !id.is_empty() && id != sid) {
                return true;
            }
            return false;
        }
    }
    if is_valid_uuid(sid) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if let Some(found) = name.as_bytes().windows(36)
                .filter_map(|w| std::str::from_utf8(w).ok())
                .filter(|c| is_valid_uuid(c))
                .last()
            {
                return found != sid;
            }
        }
    }
    false
}

pub(crate) fn eligible_codex_file(path: &Path, sid: &str, root: &str) -> Result<bool,String> {
    if !is_valid_uuid(sid) || !path.is_absolute() || path.is_symlink() ||
        path.components().any(|c| c.as_os_str()=="subagents") { return Ok(false); }
    let file = path.canonicalize().map_err(|e| e.to_string())?;
    if !codex_session_roots().iter().any(|p| p.canonicalize().is_ok_and(|p| file.starts_with(p)))
        || !file.file_name().and_then(|n| n.to_str()).is_some_and(|s| s.ends_with(&format!("{sid}.jsonl"))) {
        return Ok(false);
    }
    if !file.is_file() { return Ok(false); }
    let f = fs::File::open(file).map_err(|e| e.to_string())?;
    let line = BufReader::new(std::io::Read::take(f, 2*1024*1024)).lines().next()
        .ok_or("missing session metadata")?.map_err(|e| e.to_string())?;
    let meta = serde_json::from_str::<Value>(&line).map_err(|_| "invalid session metadata")?;
    Ok(meta["type"] == "session_meta" && meta["payload"]["id"] == sid
        && meta["payload"].as_object().is_some_and(|p| !codex_child(p))
        && meta["payload"]["cwd"].as_str().is_some_and(|s| Path::new(s).is_absolute() && project_root(s) == root))
}

fn read_codex_checked(path:&Path, format:ActionFormat)->Result<Option<RawSession>,String> {
    let mut failed=false;
    let result=read_codex_input(path,false,&mut failed,format);
    if failed {Err("cannot read Codex transcript or decompress archive".into())} else {Ok(result.map(|x|x.0))}
}

fn read_codex_turns(path: &Path, completed_only: bool) -> Option<(RawSession,bool,Vec<RawTurn>)> {
    read_codex_input(path,completed_only,&mut false,ActionFormat::Current)
}

fn open_codex_stream(path: &Path) -> Option<BufReader<std::io::Take<Box<dyn std::io::Read>>>> {
    if path.components().any(|c| c.as_os_str() == "subagents") { return None; }
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let is_zst = fname.ends_with(".jsonl.zst");
    let file = open_regular_nofollow(path)?;
    let stream: Box<dyn std::io::Read> = if is_zst {
        let mut decoder = zstd::stream::read::Decoder::new(file).ok()?;
        decoder.window_log_max(27).ok()?;
        Box::new(decoder)
    } else { Box::new(file) };
    let cap = if is_zst { 1024 * 1024 * 1024 + 1 } else { u64::MAX };
    Some(BufReader::new(std::io::Read::take(stream, cap)))
}

fn read_codex_input(path: &Path, completed_only: bool, failed:&mut bool, format:ActionFormat) -> Option<(RawSession,bool,Vec<RawTurn>)> {
    *failed = true;
    let mut reader = open_codex_stream(path)?;
    let result=codex_reader_opts(path,&mut reader,completed_only,failed,format,None,false);
    if reader.get_ref().limit()==0 {*failed=true;return None;}
    result
}

fn read_codex_tolerant(path: &Path) -> Option<RawSession> {
    let mut reader = open_codex_stream(path)?;
    let mut failed = false;
    let result = codex_reader_opts(path, &mut reader, false, &mut failed, ActionFormat::Current, None, true);
    if reader.get_ref().limit() == 0 { return None; }
    result.map(|x| x.0)
}

fn codex_reader_opts(path:&Path,mut reader:impl BufRead,completed_only:bool,failed:&mut bool,format:ActionFormat,deadline:Option<std::time::Instant>,tolerant:bool)->Option<(RawSession,bool,Vec<RawTurn>)>{
    let fname=path.file_name()?.to_str()?;
    let mut sid = fname.strip_suffix(".jsonl.zst").or_else(|| fname.strip_suffix(".jsonl")).unwrap_or(fname).to_string();
    let fb_day=file_fallback_day(path);
    *failed = false;
    let (mut cwd, mut saw_meta, mut nocap, mut turns, mut cur, mut cur_fin, mut drop_s) = (String::new(), false, CaptureMark::None, Vec::new(), None::<RawTurn>, false, false);
    let mut calls = HashMap::<String,String>::new();
    let mut continuing_goal = false;
    let mut completed = Vec::<RawTurn>::new();
    let mut lifecycle=false;
    let mut earlier_finals=Vec::new();
    let mut current_id=None::<String>;
    let mut outstanding=HashMap::<String,Vec<usize>>::new();
    let mut settled = false;
    let mut buf = Vec::new();
    let mut index = 0usize;
    loop {
        if deadline.is_some_and(|end|std::time::Instant::now()>=end){return None;}
        let line = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => { index += 1; continue; }
            Ok(BoundedLine::Line(line)) => line,
            Err(e) if tolerant && e.kind() == std::io::ErrorKind::InvalidData => { index += 1; continue; }
            Err(_) => { *failed = true; drop_s = !tolerant; break; }
        };
        let line_no = index + 1;
        index += 1;
        if line.trim().is_empty() { continue; }
        let Ok(d) = serde_json::from_str::<Value>(&line) else {
            if tolerant { continue; }
            // A torn write may hide a cancellation or an opt-out. Retry the complete source.
            *failed=true;
            return None;
        };
        let typ = d["type"].as_str().unwrap_or("");
        let Some(pl) = d["payload"].as_object() else { continue; };
        if typ == "session_meta" {
            if codex_child(pl) { drop_s = true; break; }
            if !saw_meta { if let Some(id) = pl.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) { sid = id.into(); } saw_meta = true; }
            if let Some(c) = pl.get("cwd").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) { cwd = c.into(); }
            if cwd.contains("lmemory-llm-") || cwd.contains("/T/tmp") { drop_s = true; break; }
            continue;
        }
        if typ == "event_msg" && !format.receipt() {
            let id=pl.get("turn_id").and_then(Value::as_str).filter(|s|!s.is_empty());
            let event=pl.get("type").and_then(Value::as_str);
            if matches!(event,Some("task_complete"|"turn_aborted"|"task_failed"|"task_cancelled"))
                && id.zip(current_id.as_deref()).is_some_and(|(a,b)|a!=b) {
                if let Some(saved)=id.and_then(|k|outstanding.remove(k)){
                    if event==Some("task_complete"){
                        for idx in saved {let prior:&mut RawTurn=turns.get_mut(idx)?;prior.complete=true;}
                    }
                }
                continue;
            }
            match event {
                Some("task_started") => {
                    if lifecycle && cur.as_ref().is_some_and(|t|!t.complete) {
                        if cur_fin {earlier_finals.push(turns.len());}
                        if let Some(t)=cur.take(){turns.push(t);}
                        cur_fin=false;
                        continuing_goal=false;
                    }
                    if let Some(prev)=current_id.take().filter(|_|!earlier_finals.is_empty()){
                        outstanding.insert(prev,std::mem::take(&mut earlier_finals));
                    }
                    current_id=id.map(str::to_owned);
                    lifecycle=true;
                    settled=false;
                    earlier_finals.clear();
                    calls.clear();
                },
                Some("turn_aborted" | "task_failed" | "task_cancelled") => {
                    lifecycle = true;
                    earlier_finals.clear();
                    settled = false;
                    if let Some(mut t) = cur.take() { t.complete=false; turns.push(t); }
                    cur_fin = false;
                }
                Some("task_complete") => {
                    lifecycle = true;
                    for idx in earlier_finals.drain(..) {
                        let previous: &mut RawTurn = turns.get_mut(idx)?;
                        previous.complete=true;
                    }
                    if let Some(t)=cur.as_mut() {
                        t.complete=cur_fin && !t.answer.is_empty();
                        settled=t.complete;
                    } else {settled=true;}
                }
                _ => {}
            }
        }
        if typ != "response_item" { continue; }
        let item_type = pl.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if matches!(item_type,"function_call_output"|"custom_tool_call_output"|"mcp_tool_call_output") {
            if format.legacy() { continue; }
            if let (Some(t),Some(action)) = (cur.as_mut(),calls.remove(pl.get("call_id").and_then(Value::as_str).unwrap_or(""))) {
                // Record explicit results only. Tool stdout can carry passwords and unrelated content.
                let output=pl.get("output").and_then(Value::as_str).unwrap_or("");
                static EXIT: Lazy<Regex> = Lazy::new(||Regex::new(r"(?m)^Process exited with code (-?\d{1,4})\s*$").unwrap());
                let header=if format.receipt(){Some(output)}else{output.split_once("\nOutput:\n").map(|(header,_)|header).filter(|h|h.len()<1024)};
                if let Some(code)=header.and_then(|h|EXIT.captures(h).filter(|_|EXIT.find_iter(h).count()==1))
                    .and_then(|c|c[1].parse::<i32>().ok()) {
                    if let Some(slot)=t.actions.iter_mut().find(|a| **a==action) {slot.push_str(&format!(" [exit={code}]"));}
                    if format.receipt(){continue;}
                    if t.outcomes.len()==MAX_ACTIONS_PER_TURN {t.outcomes.remove(0);}
                    t.outcomes.push(ActionResult{line:line_no,operation:crate::config::sha256_hex(action.as_bytes()),exit:code});
                }
            }
            continue;
        }
        if matches!(item_type, "function_call" | "custom_tool_call" | "mcp_tool_call") {
            if let Some(ref mut t) = cur {
                let tname = pl.get("name").or_else(|| pl.get("tool")).and_then(|x| x.as_str()).unwrap_or(item_type);
                let raw_args = pl.get("arguments").or_else(|| pl.get("input")).map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }).unwrap_or_default();
                let summary=summarize_tool_action(tname, &raw_args, format);
                if let (Some(id),Some(a))=(pl.get("call_id").and_then(Value::as_str),summary.as_ref()) {
                    if calls.len()>=64 {calls.clear();}
                    calls.insert(id.into(),a.clone());
                }
                push_turn_action(&mut t.actions, summary, format);
            }
            continue;
        }
        if item_type != "message" { continue; }
        let (role, ts) = (pl.get("role").and_then(|x| x.as_str()).unwrap_or(""), d["timestamp"].as_str().unwrap_or("").to_string());
        if role == "user" {
            let Some(c) = pl.get("content") else { continue; };
            let rts = extract_content_texts(c, &["input_text", "text"]);
            let (mut asks, boundary) = nocap.parse(&rts);
            // The host can run several goal continuations after one human
            // request. Keep their final replies, never the internal prompts.
            if !boundary && asks.is_empty() && cur_fin && rts.iter().all(|s| {
                let s = s.trim();
                s.starts_with("<codex_internal_context source=\"goal\">")
                    || s.starts_with("<codex_internal_context source=\"user_goal\">")
            }) && !rts.is_empty() {
                continuing_goal = true;
                continue;
            }
            for ask in &mut asks {
                const STEERING: &str = "[Mid-task message: the user sent this while the current task was still running.";
                if let Some((text, tail)) = ask.rsplit_once(STEERING) {
                    if (text.is_empty() || text.ends_with('\n')) && tail.ends_with(']') && !tail.contains('\n') {
                        *ask = text.trim_end().to_string();
                    }
                }
            }
            asks.retain(|s| !s.trim().is_empty());
            if !asks.is_empty() {
                settled = false;
                if let Some(p)=cur.take().filter(|p|!p.ask.is_empty()) {
                    if cur_fin && !p.complete && !p.answer.is_empty(){earlier_finals.push(turns.len());}
                    turns.push(p);
                }
                continuing_goal = false;
                cur_fin = false;
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn { ts, day, hm, ask: asks.join("\n"), answer: String::new(), actions: Vec::new(), outcomes:Vec::new(), complete: false, prior_answers: Vec::new() });
            } else if boundary || rts.iter().any(|rt| { let st = rt.trim_start(); st.starts_with("<hook_prompt") || st.starts_with("<turn_aborted") || st.starts_with("<codex_internal_context") || st.starts_with("Error: Antigravity API error") || st.starts_with("Briefly inform the user about the task result") }) {
                if let Some(p) = cur.take() { if !p.ask.is_empty() && !p.answer.is_empty() { turns.push(p); } }
                cur_fin = false;
            }
        } else if role == "assistant" {
            if let (Some(ref mut t), Some(c)) = (&mut cur, pl.get("content")) {
                let ph = pl.get("phase").and_then(|x| x.as_str());
                let parts = extract_content_texts(c, &["output_text", "text"]);
                let cl = if format.legacy() {
                    parts.iter().rev().map(|s| EXT_TOOL_CALL_RE.replace_all(s, "").trim().to_string())
                        .find(|s| !s.is_empty()).unwrap_or_default()
                } else {
                    EXT_TOOL_CALL_RE.replace_all(&parts.join("\n"), "").trim().to_string()
                };
                if !cl.is_empty() {
                    if continuing_goal {
                        if ph == Some("final_answer") && !t.answer.ends_with(&cl) {
                            t.answer.push_str("\n\n");
                            t.answer.push_str(&cl);
                        }
                    } else if ph == Some("final_answer") || !cur_fin || (format.receipt() && ph!=Some("commentary")) {
                        t.answer = cl;
                        cur_fin = cur_fin || ph == Some("final_answer");
                        // Legacy message streams have no task events or commentary channel.
                        t.complete = !format.receipt() && !lifecycle && (cur_fin || ph.is_none());
                        settled = t.complete;
                    }
                }
            }
        }
    }
    if drop_s { return None; }
    if let Some(p) = cur { if !p.ask.is_empty() { turns.push(p); } }
    if completed_only {
        completed.extend(turns.iter().filter(|t|t.complete && !t.answer.is_empty()).cloned());
        std::mem::swap(&mut turns, &mut completed);
    }
    if turns.is_empty() && !nocap.blocked() && !completed_only { return None; }
    Some((RawSession { agent: "codex".into(), project_hint: String::new(), session_id: short_sid_tag("codex", &sid), cwd, custom_title: String::new(), turns, marker:nocap }, settled, completed))
}

pub fn agy_recorded_workspace(transcript: &Path, sid: &str) -> Option<String> {
    let meta = transcript.ancestors().nth(4)?.parent()?.join("cache/conversation_metadata.json");
    let modified = fs::metadata(&meta).ok()?.modified().ok()?;
    type Ws = (std::time::SystemTime, HashMap<String, String>);
    static CACHE: Lazy<std::sync::Mutex<HashMap<PathBuf, Ws>>> = Lazy::new(Default::default);
    let mut cache = CACHE.lock().ok()?;
    if cache.get(&meta).map(|r| r.0) != Some(modified) {
        let data: Value = serde_json::from_slice(&fs::read(&meta).ok()?).ok()?;
        let mut by_id = HashMap::new();
        for (id, row) in data.get("conversations")?.as_object()? {
            if let Some(uris) = row.pointer("/summary/WorkspaceURIs").and_then(|v| v.as_array()) {
                let mut paths = uris.iter().filter_map(Value::as_str).filter_map(|uri| {
                    let path = match uri.strip_prefix("file://") {
                        Some(path) => crate::mcp::percent_decode_strict(path).ok()?,
                        None => uri.to_owned(),
                    };
                    (!path.is_empty() && !path.contains(['\r', '\n'])).then_some(path)
                });
                if let Some(cwd) = paths.clone().find(|s| is_eval_or_temp_cwd(s)).or_else(|| paths.next()) { by_id.insert(id.clone(), cwd); }
            }
        }
        cache.insert(meta.clone(), (modified, by_id));
    }
    cache.get(&meta)?.1.get(sid).cloned()
}

fn read_antigravity_transcript(path: &Path) -> Option<RawSession> {
    read_agy(path,false,ActionFormat::Current)
}
pub(crate) fn open_regular_nofollow(path: &Path) -> Option<fs::File> {
    #[cfg(not(unix))]
    if fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    let mut open = fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}
fn read_agy(path:&Path,final_only:bool,format:ActionFormat)->Option<RawSession>{
    read_agy_opts(path, final_only, format, false)
}
fn read_agy_tolerant(path:&Path)->Option<RawSession>{
    read_agy_opts(path, false, ActionFormat::Current, true)
}
fn read_agy_opts(path:&Path,final_only:bool,format:ActionFormat,tolerant:bool)->Option<RawSession>{
    let ap = if path.file_name().and_then(|s| s.to_str()) == Some("transcript.jsonl") {
        let full = path.with_file_name("transcript_full.jsonl");
        match fs::symlink_metadata(&full) {
            Ok(m) if m.is_file() => full,
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_path_buf(),
            Err(_) => return None,
        }
    } else { path.to_path_buf() };
    let sid = ap.ancestors().nth(3)?.file_name()?.to_str()?;
    if ap.ancestors().take(4).any(|p| fs::symlink_metadata(p).map_or(true, |m| m.file_type().is_symlink())) {
        return None;
    }
    let file = open_regular_nofollow(&ap)?;
    let ws = agy_recorded_workspace(&ap, sid).unwrap_or_default();
    agy_reader_opts(&ap, BufReader::new(file), ws, final_only, format, None, tolerant)
}

fn agy_reader_opts(ap:&Path,mut reader:impl BufRead,ws:String,final_only:bool,format:ActionFormat,deadline:Option<std::time::Instant>,tolerant:bool)->Option<RawSession>{
    let sid=ap.ancestors().nth(3)?.file_name()?.to_str()?.to_string();
    if sid.is_empty(){return None;}
    let mut last_reply: Option<String> = None;
    if is_eval_or_temp_cwd(&ws) { return None; }
    let fb_day = file_fallback_day(&ap);
    let (mut cwd, mut nocap, mut turns, mut cur, mut is_sub) = (String::new(), CaptureMark::None, Vec::new(), None::<RawTurn>, false);
    let record_prior = |t: &mut RawTurn, next: &str| {
        if !t.answer.is_empty() && t.answer != next && !t.prior_answers.iter().any(|p| p == &t.answer) {
            t.prior_answers.push(std::mem::take(&mut t.answer));
        }
    };
    let mut buf = Vec::new();
    let mut idx = 0usize;
    loop {
        if deadline.is_some_and(|end|std::time::Instant::now()>=end){return None;}
        let line = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => { idx += 1; continue; }
            Ok(BoundedLine::Line(line)) => line,
            Err(e) if tolerant && e.kind() == std::io::ErrorKind::InvalidData => { idx += 1; continue; }
            Err(_) if tolerant => break,
            Err(_) => return None,
        };
        let line_idx = idx;
        idx += 1;
        if line.trim().is_empty() { continue; }
        let d = match serde_json::from_str::<Value>(&line) {
            Ok(v) => v,
            Err(_) if tolerant => continue,
            Err(_) => return None,
        };
        match d["type"].as_str().unwrap_or("") {
            "USER_INPUT" if matches!(d["source"].as_str(), None | Some("USER_EXPLICIT")) => {
                let rc = d["content"].as_str().unwrap_or("");
                if line_idx <= 3 && (["You are Independent Requirements Reviewer", "Survey the first half of", "Survey the second half of", "Strict read-only `/code-review`", "STRICTLY READ-ONLY:", "[ZeroGrok Child Execution]"].iter().any(|p| rc.contains(p))
                    || (!rc.contains("<USER_REQUEST>") && (rc.starts_with("Write three pure Rust modules") || rc.starts_with("Write five pure Rust modules") || rc.starts_with("Run Round ")))) {
                    is_sub = true; break;
                }
                if cwd.is_empty() { if let Some(pos) = rc.find("Command Working Directory:") { if let Some(ln) = rc[pos..].lines().next() { cwd = ln.trim_start_matches("Command Working Directory:").trim().into(); } } }
                let unw = unwrap_user_text(rc);
                if has_no_capture_marker(&unw) {nocap=nocap.max(if is_machine_noise(&unw){CaptureMark::Skip}else{CaptureMark::User});}
                // Even an empty bridge update ends the previous user's reply.
                if final_only {if let Some(t)=cur.as_mut(){
                    // A trusted Stop plus the following explicit request closes legacy replies.
                    t.complete=last_reply.is_some();
                    if let Some(reply)=last_reply.take(){record_prior(t,&reply);t.answer=reply;}
                }}
                last_reply = None;
                if let Some(p) = cur.take() { if !p.ask.is_empty() { turns.push(p); } }
                if is_machine_noise(&unw) { continue; }
                let ts = d.get("created_at").or_else(|| d.get("timestamp")).and_then(|x| x.as_str()).unwrap_or("").to_string();
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn { ts, day, hm, ask: unw, answer: String::new(), actions: Vec::new(), outcomes:Vec::new(), complete:false, prior_answers: Vec::new() });
            }
            "PLANNER_RESPONSE" => if let Some(ref mut t) = cur {
                if let Some(calls) = d.get("tool_calls").or_else(|| d.get("toolCalls")).and_then(Value::as_array) {
                    for tc in calls {
                        let tname = tc.get("name").and_then(Value::as_str).unwrap_or("");
                        let raw_args = tc.get("args").or_else(|| tc.get("arguments")).map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        }).unwrap_or_default();
                        push_turn_action(&mut t.actions, summarize_tool_action(tname, &raw_args, format), format);
                    }
                }
                let tool_step=["tool_calls","toolCalls"].iter().any(|k|d[*k].as_array().is_some_and(|v|!v.is_empty()));
                let status=d["status"].as_str();
                if tool_step || status.is_some_and(|s|s!="DONE"){last_reply=None;t.complete=false;}
                let a = d.get("content").or_else(|| d.get("response")).and_then(|x| x.as_str()).unwrap_or("").trim();
                if a.is_empty() { continue; }
                // A terminal acknowledgement can follow a complete reply in the same user turn.
                if a.eq_ignore_ascii_case("ok") {
                    t.answer = last_reply.clone().unwrap_or_else(|| a.into());
                } else {
                    record_prior(t, a);
                    t.answer = a.into();
                    if !tool_step && status.is_none_or(|s|s=="DONE") {
                        last_reply=Some(t.answer.clone());
                        t.complete=status==Some("DONE");
                    }
                }
            }
            _ => {}
        }
        if matches!(d["type"].as_str(),Some("CANCELLED"|"CANCELED"|"ERROR"|"FAILED"|"USER_CANCELLED")) {
            last_reply=None;
            if let Some(t)=cur.as_mut(){t.complete=false;}
        }
    }
    if cwd.is_empty() { cwd = ws; }
    if final_only {
        if let Some(t)=cur.as_mut(){t.complete=last_reply.is_some();if let Some(reply)=last_reply{record_prior(t,&reply);t.answer=reply;}}
    }
    if let Some(p) = cur { if !p.ask.is_empty() { turns.push(p); } }
    if is_sub || is_eval_or_temp_cwd(&cwd) || turns.first().is_some_and(|t| is_eval_prompt_text(&t.ask)) || (turns.is_empty() && !nocap.blocked()) { return None; }
    Some(RawSession { agent: "antigravity".into(), project_hint: String::new(), session_id: sid, cwd, custom_title: String::new(), turns, marker:nocap })
}

fn read_claude_transcript(path: &Path, format: ActionFormat) -> Option<RawSession> {
    if path.components().any(|c| c.as_os_str() == "subagents") { return None; }
    let fb_day = file_fallback_day(path);
    let mut sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let (mut cwd, mut ctitle, mut nocap, mut turns, mut cur) = (String::new(), String::new(), CaptureMark::None, Vec::new(), None::<RawTurn>);
    let mut reader = BufReader::new(open_regular_nofollow(path)?);
    let mut buf = Vec::new();
    loop {
        let line = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => continue,
            Ok(BoundedLine::Line(line)) => line,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(_) => break,
        };
        if line.trim().is_empty() { continue; }
        let Ok(d) = serde_json::from_str::<Value>(&line) else { continue; };
        if d["isSidechain"].as_bool() == Some(true) || d["isMeta"].as_bool() == Some(true) || d["isCompactSummary"].as_bool() == Some(true) { continue; }
        if d["entrypoint"].as_str().is_some_and(|e| e.starts_with("sdk-")) { return None; }
        let typ = d["type"].as_str().unwrap_or("");
        if typ == "custom-title" { if let Some(ct) = d["customTitle"].as_str() { ctitle = ct.trim().into(); } continue; }
        if let Some(s) = d["sessionId"].as_str().filter(|s| !s.is_empty()) { sid = s.into(); }
        if let Some(c) = d["cwd"].as_str().filter(|s| !s.is_empty()) { cwd = c.into(); }
        let ts = d["timestamp"].as_str().unwrap_or("").to_string();
        if typ == "user" {
            if d["origin"]["kind"].as_str().is_some_and(|k| k != "human") { continue; }
            let Some(c) = d.get("message").and_then(|m| m.get("content")) else { continue; };
            let parts = extract_content_texts(c, &["text"]);
            let (asks, boundary) = nocap.parse(&parts);
            if boundary || !asks.is_empty() {
                if let Some(p) = cur.take() { turns.push(p); }
            }
            if !asks.is_empty() {
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn { ts, day, hm, ask: asks.join("\n"), answer: String::new(), actions: Vec::new(), outcomes:Vec::new(), complete: true, prior_answers: Vec::new() });
            }
        } else if typ == "assistant" {
            if let (Some(ref mut t), Some(c)) = (&mut cur, d.get("message").and_then(|m| m.get("content"))) {
                if let Some(arr) = c.as_array() {
                    for item in arr {
                        if item.get("type").and_then(Value::as_str) == Some("tool_use") {
                            let tname = item.get("name").and_then(Value::as_str).unwrap_or("");
                            let raw_args = item.get("input").map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            }).unwrap_or_default();
                            push_turn_action(&mut t.actions, summarize_tool_action(tname, &raw_args, format), format);
                        }
                    }
                }
                let parts = extract_content_texts(c, &["text"]);
                if let Some(last) = parts.last() {
                    t.answer = if format.legacy() { last.trim().into() } else { parts.join("\n").trim().into() };
                }
            }
        }
    }
    if let Some(p) = cur { turns.push(p); }
    if turns.is_empty() && !nocap.blocked() { return None; }
    Some(RawSession { agent: "claude-code".into(), project_hint: String::new(), session_id: sid, cwd, custom_title: ctitle, turns, marker:nocap })
}

fn cursor_project_root(slug: &str) -> Option<PathBuf> {
    if slug.is_empty() || slug == "empty-window" { return None; }
    fn resolve(base: &Path, parts: &[&str], depth: usize) -> Option<PathBuf> {
        for end in (1..=parts.len()).rev() {
            let dir = base.join(parts[..end].join("-"));
            if !dir.is_dir() { continue; }
            if end == parts.len() { return Some(dir); }
            if let Some(p) = resolve(&dir, &parts[end..], depth + 1) { return Some(p); }
        }
        (depth >= 2).then(|| base.join(parts.join("-")))
    }
    let parts: Vec<_> = slug.split('-').collect();
    resolve(&home_dir().ancestors().last()?.to_path_buf(), &parts, 0)
}

fn cursor_question_time(text: &str) -> Option<String> {
    let caps = CURSOR_TIME_RE.captures(text)?;
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let month = months.iter().position(|m| caps[1][..3].eq_ignore_ascii_case(m))? as u32 + 1;
    let date = NaiveDate::from_ymd_opt(caps[3].parse().ok()?, month, caps[2].parse().ok()?)?;
    let mut hour = caps[4].parse::<u32>().ok()?;
    if let Some(ap) = caps.get(6) { if !(1..=12).contains(&hour) { return None; } hour = hour % 12 + if ap.as_str().eq_ignore_ascii_case("PM") { 12 } else { 0 }; }
    let local = date.and_hms_opt(hour, caps[5].parse().ok()?, 0)?;
    let min = caps.get(9).map_or(Some(0), |m| m.as_str().parse::<i32>().ok())?;
    if min >= 60 { return None; }
    let off = caps[8].parse::<i32>().ok()? * 3600 + min * 60;
    Some(FixedOffset::east_opt(if &caps[7] == "-" { -off } else { off })?.from_local_datetime(&local).single()?.with_timezone(&Utc).to_rfc3339())
}

fn read_cursor_transcript(path: &Path) -> Option<RawSession> {
    if path.components().any(|c| c.as_os_str()=="subagents") { return None; }
    let fb_day = file_fallback_day(path);
    let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let (mut nocap, mut turns, mut cur, mut cwd) = (CaptureMark::None, Vec::new(), None::<RawTurn>, None::<PathBuf>);
    let mut reader = BufReader::new(open_regular_nofollow(path)?);
    let mut buf = Vec::new();
    loop {
        let line = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => continue,
            Ok(BoundedLine::Line(line)) => line,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(_) => break,
        };
        if line.trim().is_empty() { continue; }
        let Ok(d) = serde_json::from_str::<Value>(&line) else { continue; };
        let role = d["role"].as_str().unwrap_or("");
        if cwd.is_none() { cwd = d.get("cwd").or_else(|| d.pointer("/message/cwd")).and_then(|v| v.as_str()).filter(|s| Path::new(s).is_absolute()).map(PathBuf::from); }
        let Some(c) = d.get("message").and_then(|m| m.get("content")).or_else(|| d.get("content")) else { continue; };
        let joined = extract_content_texts(c, &["text"]).join("\n");
        if role == "user" {
            let query = CURSOR_QUERY_RE.captures(&joined).and_then(|c| c.get(1)).map_or(joined.as_str(), |m| m.as_str().trim());
            let (asks, boundary) = nocap.parse(&[query]);
            if boundary || !asks.is_empty() {
                if let Some(p) = cur.take() { turns.push(p); }
            }
            if let Some(ask) = asks.into_iter().next() {
                let ts = d.get("timestamp").or_else(|| d.pointer("/message/timestamp")).and_then(|v| v.as_str())
                    .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok()).map(|dt| dt.with_timezone(&Utc).to_rfc3339())
                    .or_else(|| cursor_question_time(&joined)).unwrap_or_default();
                let (day, hm) = parse_ts_local(&ts, fb_day);
                cur = Some(RawTurn { ts, day, hm, ask, answer: String::new(), actions: Vec::new(), outcomes:Vec::new(), complete: true, prior_answers: Vec::new() });
            }
        } else if role == "assistant" {
            if let Some(ref mut t) = cur { if !joined.trim().is_empty() { t.answer = joined.trim().into(); } }
        }
    }
    if let Some(p) = cur { turns.push(p); }
    if turns.is_empty() && !nocap.blocked() { return None; }
    let slug = path.ancestors().find(|p| p.file_name().is_some_and(|n| n == "agent-transcripts")).and_then(|p| p.parent()?.file_name()?.to_str()).unwrap_or("");
    let resolved_cwd = cwd.or_else(|| cursor_project_root(slug)).map_or_else(String::new, |p| p.to_string_lossy().into());
    let cwd_is_container = !resolved_cwd.is_empty() && crate::config::is_container_parent_dir(Path::new(&resolved_cwd));
    Some(RawSession {
        agent: "cursor".into(), session_id: sid, marker:nocap, turns, custom_title: String::new(),
        cwd: resolved_cwd,
        project_hint: if slug == "empty-window" || cwd_is_container { String::new() } else { slug.rsplit_once("-projects-").map_or(slug, |p| p.1).into() },
    })
}

fn is_pi_symlink(path: &Path) -> bool { fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) }
fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36 && [8, 13, 18, 23].into_iter().all(|i| b[i] == b'-') && b.iter().enumerate().all(|(i, c)| [8, 13, 18, 23].contains(&i) || c.is_ascii_hexdigit())
}

fn read_pi_transcript(path: &Path, format: ActionFormat) -> Option<RawSession> {
    if is_pi_symlink(path) || path.parent().is_some_and(is_pi_symlink) { return None; }
    let fb_day = file_fallback_day(path);
    let mut reader = BufReader::new(open_regular_nofollow(path)?);
    let mut buf = Vec::new();
    let header: Value = loop {
        match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Line(ln)) if !ln.trim().is_empty() => break serde_json::from_str(&ln).ok()?,
            Ok(BoundedLine::Line(_)) => continue,
            _ => return None,
        }
    };
    if header["type"].as_str() != Some("session") { return None; }
    let (sid, cwd) = (header["id"].as_str().unwrap_or("").trim().to_string(), header["cwd"].as_str().unwrap_or("").to_string());
    if !is_valid_uuid(&sid) || is_eval_or_temp_cwd(&cwd) { return None; }
    let forked_at = if header["parentSession"].as_str().is_some_and(|s| !s.trim().is_empty()) {
        Some(DateTime::parse_from_rfc3339(header["timestamp"].as_str().unwrap_or("")).ok()?.with_timezone(&Utc))
    } else { None };
    let (mut by_id, mut pos_by_id, mut ordered_ids, mut leaf, mut nocap, mut skipped_oversized) = (HashMap::new(), HashMap::new(), Vec::new(), None, CaptureMark::None, false);
    loop {
        let ln = match read_line_bounded(&mut reader, &mut buf, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => { skipped_oversized = true; continue; }
            Ok(BoundedLine::Line(ln)) => ln,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => { skipped_oversized = true; continue; }
            Err(_) => break,
        };
        if ln.trim().is_empty() { continue; }
        let Ok(row) = serde_json::from_str::<Value>(&ln) else { skipped_oversized = true; continue; };
        if row["message"]["role"]=="user" && ln.contains('#'){
            if let Some(c)=row["message"].get("content"){nocap.parse(&extract_content_texts(c,&["text"]));}
            if nocap==CaptureMark::User {break;}
        }
        if let (Some(k), true) = (row["id"].as_str().filter(|s| !s.is_empty()), row.as_object().is_some_and(|o| o.contains_key("parentId"))) {
            let key = k.to_string();
            leaf = Some(key.clone());
            if !by_id.contains_key(&key) {
                pos_by_id.insert(key.clone(), ordered_ids.len());
                ordered_ids.push(key.clone());
            }
            by_id.insert(key, row);
        }
    }
    if nocap.blocked() { return Some(RawSession { agent: "pi".into(), project_hint: String::new(), session_id: sid, cwd, custom_title: String::new(), turns: Vec::new(), marker:nocap }); }
    let (mut branch, mut cur_id, mut prev_pos) = (Vec::new(), leaf, ordered_ids.len());
    while let Some(id_k) = cur_id {
        let Some(row) = by_id.remove(&id_k) else {
            if !skipped_oversized { return None; }
            cur_id = ordered_ids[..prev_pos]
                .iter()
                .rev()
                .find(|cand| by_id.contains_key(cand.as_str()))
                .cloned();
            continue;
        };
        if let Some(&pos) = pos_by_id.get(&id_k) { prev_pos = pos; }
        cur_id = row["parentId"].as_str().filter(|s| !s.is_empty()).map(String::from);
        branch.push(row);
    }
    branch.reverse();
    let (mut turns, mut cur) = (Vec::new(), None::<RawTurn>);
    for row in branch {
        if row["type"].as_str() != Some("message") { continue; }
        let Some(msg) = row["message"].as_object() else { continue; };
        match msg.get("role").and_then(|x| x.as_str()).unwrap_or("") {
            "user" => {
                if let Some(ref prev) = cur { if !prev.answer.is_empty() { turns.push(cur.take().unwrap()); } }
                let ts = row["timestamp"].as_str().unwrap_or("").to_string();
                let Ok(dt) = DateTime::parse_from_rfc3339(&ts) else { cur = None; continue; };
                if forked_at.is_some_and(|f| dt.with_timezone(&Utc) < f) { cur = None; continue; }
                let Some(c) = msg.get("content") else { continue; };
                let (asks, boundary) = nocap.parse(&extract_content_texts(c,&["text"]));
                if boundary { cur = None; }
                let ask = asks.join("\n");
                let tr = ask.trim();
                if tr.is_empty() || tr.starts_with("<skill name=") || (tr.starts_with("Background subagent job ") && tr.lines().next().unwrap_or("").contains(" finished")) { continue; }
                if let Some(ref mut t) = cur { t.ask.push('\n'); t.ask.push_str(tr); }
                else { let (day, hm) = parse_ts_local(&ts, fb_day); cur = Some(RawTurn { ts, day, hm, ask: tr.into(), answer: String::new(), actions: Vec::new(), outcomes:Vec::new(), complete: true, prior_answers: Vec::new() }); }
            }
            "assistant" => if let Some(ref mut t) = cur {
                if let Some(arr) = msg.get("content").and_then(Value::as_array) {
                    for item in arr {
                        if matches!(item.get("type").and_then(Value::as_str), Some("toolCall" | "tool_use")) {
                            let tname = item.get("name").and_then(Value::as_str).unwrap_or("");
                            let raw_args = item.get("arguments").or_else(|| item.get("input")).map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            }).unwrap_or_default();
                            push_turn_action(&mut t.actions, summarize_tool_action(tname, &raw_args, format), format);
                        }
                    }
                }
                if msg.get("stopReason").and_then(|x| x.as_str()) == Some("stop") {
                    if let Some(c) = msg.get("content") { t.answer = extract_content_texts(c, &["text"]).join("\n").trim().into(); }
                } else { t.answer.clear(); }
            },
            _ => {}
        }
    }
    if let Some(p) = cur { if !p.answer.is_empty() && !p.ask.is_empty() { turns.push(p); } }
    if turns.is_empty() { None } else { Some(RawSession { agent: "pi".into(), project_hint: String::new(), session_id: sid, cwd, custom_title: String::new(), turns, marker:nocap }) }
}

fn turn_fingerprint(t: &RawTurn) -> String {
    let mut h = Sha1::new();
    h.update((if t.ts.is_empty() { &t.hm } else { &t.ts }).as_bytes()); h.update(b"|");
    h.update(t.ask.chars().take(120).collect::<String>().as_bytes());
    hex::encode(h.finalize())[..12].into()
}

// Existing manifests use the short fingerprint. Use the full question for deduplication.
fn turn_identity(t: &RawTurn) -> String {
    let at = if t.ts.is_empty() { &t.hm } else { &t.ts };
    crate::config::sha256_hex(format!("{at}\0{}", t.ask).as_bytes())
}

fn captured_text(text: &str) -> String {
    redact(text.trim()).replace("\r\n", "\n")
}

fn extract_existing_digest_and_supplements(raw: &str) -> (String, usize, String, String, bool) {
    let (meta, body) = split_frontmatter(raw);
    let covers = meta.get("digest_turns").and_then(|s| s.parse().ok()).unwrap_or(0);
    let sup_by = meta.get("superseded_by").cloned().unwrap_or_default();
    let secret = crate::redact::is_marked_secret(&meta);
    // Preserve legacy summaries and every unowned section, including unknown headings.
    let (mut digest, mut manual) = (String::new(), String::new());
    let mut section = "preamble";
    for line in body.lines() {
        if line.starts_with("## ") {
            let heading = line.trim_end();
            if ["## 定了什么", "## What was decided", "## 现在有效的"].iter().any(|h| heading.starts_with(h)) {
                section = "digest";
                continue;
            }
            if ["## 摘录", "## Excerpt"].iter().any(|h| heading.strip_prefix(h)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(['（', '(', ' ']))) {
                section = "excerpt";
                continue;
            }
            section = "manual";
        }
        if section == "digest" {
            digest.push_str(line);
            digest.push('\n');
        } else if section == "manual" || (section == "preamble" && !line.starts_with("# ")) {
            manual.push_str(line);
            manual.push('\n');
        }
    }
    (digest.trim().into(), covers, manual.trim().into(), sup_by, secret)
}

#[derive(Default)]
struct ImportProgress {
    live: bool,
    live_generation: Option<String>,
    grant: Option<ImportState>,
    through: BTreeMap<NaiveDate,usize>,
    sources: Vec<admission::Source>,
    request_id: Option<String>,
    model_lease: Option<crate::config::FileGuard>,
    explicit_model: bool,
    days: BTreeMap<String, Value>,
    index_checks: Vec<(PathBuf, usize, String)>,
    request_ms: u64,
    publish_ms: u64,
    requests: usize,
    limit: usize,
    sessions: usize,
    chars: usize,
    preserved: usize,
    kept_out: usize,
    removed_kept_out: usize,
    recovery: Option<Vec<RawTurn>>,
    rejected_items: usize,
    rejected_actions: usize,
    conflicts: usize,
    completed: usize,
    eligible: usize,
    unknown: bool,
    cli_only: bool,
    prior_unknown: usize,
    prior_received: usize,
    retryable_failure: bool,
    deferred: bool,
    // Set only between a validated model response and its publication checkpoint.
    received_revision: Option<String>,
    retry_after_receipt: bool,
    queued_run: bool,
    legacy_queue: bool,
    authorized_turns: Option<Vec<RawTurn>>,
    checked_excerpt: Option<(PathBuf, String)>,
    review_offset: Option<usize>,
    candidates: usize,
    new_items: usize,
    planning: bool,
    exclusions: Vec<String>,
    requested_exclusions: Vec<String>,
}

impl ImportProgress {
    fn note_error(&mut self, error: &str) {
        self.unknown |= crate::llm::outcome_unknown(error);
        self.deferred |=
            error.starts_with("skipped:") || error.starts_with("deferred:") || error.starts_with("all model channels failed:");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DistillMode { Off, LlmOnly, LlmOrLocal, LocalOnly }

fn session_reflect_mode(allow_model: bool) -> DistillMode {
    match env::var("LMEMORY_SESSION_REFLECT").unwrap_or_default().trim().to_lowercase().as_str() {
        "0" | "off" | "false" | "none" => DistillMode::Off,
        _ if !allow_model => DistillMode::LocalOnly,
        "local" | "offline" => DistillMode::LocalOnly,
        _ => DistillMode::LlmOrLocal,
    }
}

fn slice_needs_distill(sess: &RawSession, day: NaiveDate, dturns: &[RawTurn], existing: &ExistingPages, reprocess: bool) -> bool {
    let mut eligible=dturns.iter().filter(|t|t.eligible());
    let total_actions:usize=eligible.clone().map(|t|t.actions.len()).sum();
    let n=eligible.clone().count();
    (n>=2 || total_actions>=2 || eligible.any(|t| crate::extract::has_durable_evidence(&t.ask))) && (reprocess || existing.get(&(sess.agent.clone(),sess.session_id.clone(), day.format("%Y-%m-%d").to_string())).into_iter().flatten()
        .filter_map(|p| fs::read_to_string(p).ok()).filter_map(|s| split_frontmatter(&s).0.get("digest_turns")?.parse::<usize>().ok())
        .max().unwrap_or(0) < n)
}

fn coverage_text(en: bool, covered: usize, total: usize, no_change: bool) -> String {
    if covered > total {
        return if en { "coverage unverified" } else { "覆盖待核" }.into();
    }
    if covered == total && no_change {
        return if en { format!("checked {covered}/{total}, no new findings") }
            else { format!("已检查 {covered}/{total}，无新增") };
    }
    if en { format!("distilled {covered}/{total}, {} pending", total - covered) }
    else { format!("已提炼 {covered}/{total}，{} 轮待处理", total - covered) }
}

fn render_excerpt_page(en: bool, eligible: Option<usize>, agent: &str, sid: &str, day: NaiveDate, project: &str, proj_root: &str, title: &str, turns: &[RawTurn], first_fp: &str, digest_body: &str, digest_covers: usize, sup_by: &str, p_idx: usize, tot_p: usize, turn_start: Option<usize>) -> String {
    let day_s = day.format("%Y-%m-%d").to_string();
    let full_t = if tot_p > 1 { format!("{title} (part {p_idx}/{tot_p})") } else { title.into() };
    let preview = digest_body.lines().map(str::trim).find(|l| l.starts_with("- ") && !review::unverified(l))
        .map(|s| s.trim_start_matches("- ").trim());
    let how = if digest_covers > 0 || !digest_body.is_empty() {
        let progress = if digest_covers == 0 || eligible.is_none_or(|n| digest_covers > n) {
            if en { "coverage unverified".to_owned() } else { "覆盖待核".to_owned() }
        } else {
            coverage_text(en, digest_covers, eligible.unwrap_or_default(), preview.is_none())
        };
        clean_trunc(&format!("{progress} · {}", preview.unwrap_or(&full_t)), 100)
    } else if p_idx > 1 {
        clean_trunc(&full_t, 80)
    } else if en {
        clean_trunc(&format!("session excerpt ({} turns, not distilled yet): {full_t}", eligible.unwrap_or(turns.len())), 80)
    } else {
        clean_trunc(&format!("会话摘录（{} 轮，还没提炼）：{full_t}", eligible.unwrap_or(turns.len())), 80)
    };
    let mut fm = vec!["---".into(), format!("title: \"{}\"", full_t.replace('"', "'")), "type: session-excerpt".into(), format!("source: {MARK_SOURCE}"),
        "excerpt_format: role-lines-v2".into(), format!("status: {}", if sup_by.is_empty() { "imported" } else { "superseded" }), format!("date: {day_s}")];
    if agent == "cursor" && turns.iter().any(|t| t.ts.is_empty()) { fm.push("undated_turns: file-mtime".into()); }
    fm.extend([format!("agent: {agent}"), format!("session: {sid}")]);
    if !project.is_empty() { fm.push(format!("project: \"{}\"", project.replace('"', "'"))); }
    if !proj_root.is_empty() { fm.push(format!("project_root: \"{}\"", proj_root.replace('"', "'"))); }
    fm.push(format!("turns: {}", turns.len()));
    if !first_fp.is_empty() { fm.push(format!("first_turn: {first_fp}")); }
    if !proj_root.is_empty() && turns.iter().any(|t|!t.actions.is_empty()) {fm.push("project_evidence: true".into());fm.push("scope: project".into());}
    if digest_covers > 0 { fm.push(format!("digest_turns: {digest_covers}")); }
    if !sup_by.is_empty() { fm.push(format!("superseded_by: \"{}\"", sup_by.replace('"', "'"))); }
    fm.push(format!("how: \"{}\"", how.replace('"', "'")));
    let mut body = vec![format!("# {full_t}"), String::new()];
    if !digest_body.is_empty() {
        body.extend([if en { "## What was decided / what changed" } else { "## 定了什么、改了什么（模型提炼）" }.into(), String::new(), digest_body.into(), String::new()]);
    }
    let pl = if project.is_empty() { "general" } else { project };
    body.extend([if en { format!("## Excerpt ({day_s} · {pl} · {agent} · {} turns)", turns.len()) } else { format!("## 摘录（{day_s} · {pl} · {agent} · {} 轮）", turns.len()) }, String::new()]);
    let mut evidence = Vec::with_capacity(turns.len());
    for t in turns {
        let (ask, answer) = (captured_text(&t.ask), captured_text(&t.answer));
        let (ac, anc) = if turn_start.is_some() {
            let mut proof=TurnEvidence::capture(&t.ts, &ask, &answer);
            proof.interrupted = !t.eligible();
            evidence.push(proof);
            (ask.replace('\n', "\n  "), answer.replace('\n', "\n  "))
        } else {
            // Reproduce the previous writer only when verifying its existing pages.
            (format_role_lines(&ask), format_role_lines(&answer))
        };
        if en { body.push(format!("- **Q** ({}): {ac}", t.hm)); if !anc.trim().is_empty() { body.push(format!("  **A**: {anc}")); } }
        else { body.push(format!("- **问**（{}）：{ac}", t.hm)); if !anc.trim().is_empty() { body.push(format!("  **答**：{anc}")); } }
        // Unindented lines keep evidence out of the user's question and assistant answer.
        for a in &t.actions {
            if !a.starts_with("cmd: ") || a.contains(['\n','\r']) || a.contains("<<") {continue}
            let safe=redact_secrets_always(&a.split_whitespace().collect::<Vec<_>>().join(" "));
            if !crate::redact::contains_raw_secret(&safe) { body.push(format!("- **Tool**: {safe}")); }
        }
        body.push(String::new());
    }
    if let Some(first) = turn_start {
        fm.push(format!("turn_start: {first}"));
        fm.push(format!("turn_evidence: {}", serde_json::json!(evidence)));
    }
    fm.push("---".into());
    format!("{}\n\n{}\n", fm.join("\n"), body.join("\n").trim_end())
}

pub(crate) fn short_sid_tag(agent: &str, sid: &str) -> String {
    if matches!(agent, "opencode" | "gemini-cli") { return crate::config::sha256_hex(sid.as_bytes())[..24].to_string(); }
    if agent == "codex" {
        if let Some(u) = sid.as_bytes().windows(36).filter_map(|w| std::str::from_utf8(w).ok()).filter(|c| is_valid_uuid(c)).last() { return u.into(); }
    }
    sid.chars().take(8).collect()
}

fn input_is_shorter(raw: &str, by_time: &HashMap<&str, Vec<&RawTurn>>, count: usize) -> bool {
    let (meta, _) = split_frontmatter(raw);
    // The indexed comparison in evidence_intact already checks these roles in order.
    if meta.contains_key("turn_evidence") { return false; }
    let rec: usize = meta.get("turns").and_then(|s| s.parse().ok()).unwrap_or(0);
    if rec > count { return true; }
    // Manually restored questions are not expected in the host transcript.
    let generated = raw.split_once("\n## 补录原对话").map_or(raw, |(prefix, _)| prefix);
    let norm = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    rec > 0 && parse_page_turns(&meta, generated).into_iter().filter(|t| !t.is_digest_bullet && !t.hm.is_empty()).any(|et| {
        !by_time.get(et.hm.as_str()).is_some_and(|cands| cands.iter().any(|nt| {
            norm(&captured_text(&nt.ask)) == norm(&et.ask_raw)
                && (norm(&captured_text(&nt.answer)).starts_with(&norm(&et.ans_raw))
                    || nt.prior_answers.iter().any(|prev| norm(&captured_text(prev)).starts_with(&norm(&et.ans_raw))))
        }))
    })
}

// An inserted turn must not silently move an earlier citation to another speaker.
pub(crate) fn evidence_intact(raw: &str, incoming: Option<&[RawTurn]>, allow_append: bool) -> bool {
    let (meta, _) = split_frontmatter(raw);
    if !meta.contains_key("turn_evidence") && !meta.contains_key("turn_start") { return true; }
    let Some(first) = meta.get("turn_start").and_then(|n| n.parse::<usize>().ok()).and_then(|n| n.checked_sub(1)) else { return false };
    let Some(rows) = turn_evidence(&meta) else { return false };
    if rows.is_empty() || meta.get("turns").and_then(|n| n.parse().ok()) != Some(rows.len()) { return false; }
    let generated = raw.split_once("\n## 补录原对话").map_or(raw, |(s,_)| s);
    let parsed = crate::markdown::archived_turns(&meta, generated);
    let mut turns = parsed.iter().filter(|t| !t.is_digest_bullet);
    for (idx, row) in rows.iter().enumerate() {
        let Some(turn) = turns.next() else {return false};
        if let Some(ts) = &row.timestamp {
            let Ok(date) = DateTime::parse_from_rfc3339(ts) else {return false};
            let local = date.with_timezone(&Local);
            if local.format("%H:%M").to_string() != turn.hm
                || meta.get("date") != Some(&local.date_naive().to_string()) {return false;}
        }
        if let Some(all) = incoming {
            let Some(next) = first.checked_add(idx).and_then(|pos| all.get(pos)) else {return false};
            let answer = captured_text(&next.answer);
            let supersedes_prior = allow_append
                && next.prior_answers.iter().any(|prev| {
                    let p = captured_text(prev);
                    p == turn.ans_raw || p.starts_with(&turn.ans_raw)
                });
            if turn.hm != next.hm || row.timestamp.as_ref().is_some_and(|at| *at != next.ts)
                || captured_text(&next.ask) != turn.ask_raw
                || !(answer == turn.ans_raw || (allow_append && answer.starts_with(&turn.ans_raw)) || supersedes_prior) {return false;}
        }
    }
    turns.next().is_none()
}

fn publish_excerpt_parts(paths:&[PathBuf], bodies:&[String], prior:&HashMap<PathBuf,String>)->Result<(),String>{
    // Write the first (coverage) page last. Concurrent edits are never replaced,
    // even after a successful preflight for a different part.
    for (p,body) in paths.iter().zip(bodies).rev(){
        let old=prior.get(p);
        if old==Some(body){continue;}
        let expected=old.map(|text|crate::config::sha256_hex(text.as_bytes()));
        crate::config::install_file(p,expected.as_deref(),body.as_bytes(),0o600).map_err(|e|format!("{}: {e}",p.display()))?;
    }
    Ok(())
}

// During inference another worker may append a turn. Only rebase over a
// machine-owned, byte-identical evidence prefix. Never rewrite the newer tail.
fn append_only_excerpt(before:&str, latest:&str, en:bool)->bool {
    let fields=|raw:&str|{
        let mut meta=split_frontmatter(raw).0;
        for k in ["turns","how","title","digest_revision"] {meta.remove(k);}
        meta
    };
    let heading=if en {"\n## Excerpt ("} else {"\n## 摘录（"};
    let marker=if en {"\n- **Q**"} else {"\n- **问**"};
    let Some((_,old))=before.split_once(heading) else {return false};
    let Some((_,current))=latest.split_once(heading) else {return false};
    let Some((_,old))=old.split_once(marker) else {return false};
    let Some((_,current))=current.split_once(marker) else {return false};
    let mut a=fields(before);
    let mut b=fields(latest);
    if a.contains_key("turn_evidence") {
        let (Some(prior),Some(next))=(turn_evidence(&a),turn_evidence(&b)) else {return false};
        if !next.starts_with(&prior) || !evidence_intact(latest, None, false) {return false;}
        a.remove("turn_evidence");
        b.remove("turn_evidence");
    }
    if !a.contains_key("project_evidence") && b.get("project_evidence").is_some_and(|s|s=="true")
        && b.get("scope").is_some_and(|s|s=="project") && a.get("project_root").is_some_and(|r|!r.is_empty()) {
        b.remove("project_evidence");
        if !a.contains_key("scope") {b.remove("scope");}
    }
    let old=old.split_once("\n## ").map_or(old,|(body,_)|body);
    let current=current.split_once("\n## ").map_or(current,|(body,_)|body);
    a==b && extract_existing_digest_and_supplements(before)==extract_existing_digest_and_supplements(latest)
        && current.strip_prefix(old.trim_end()).is_some_and(|extra|extra.trim().is_empty() || extra.trim_start().starts_with(marker.trim_start()))
}

fn append_checkpoint(latest:&str, rendered:&str,en:bool)->Result<String,String>{
    let heading=if en {"\n## Excerpt ("}else{"\n## 摘录（"};
    let (head,tail)=latest.split_once(heading).ok_or("missing latest excerpt")?;
    let (digest,_)=rendered.split_once(heading).ok_or("missing reviewed excerpt")?;
    let (prefix,title) = head.split_once("\n# ").ok_or("missing latest title")?;
    let title=title.lines().next().ok_or("missing title")?;
    let extra=digest.split_once("\n# ").and_then(|(_,body)|body.split_once('\n')).map_or("",|(_,body)|body);
    let changes=rendered.lines().take_while(|l|!l.starts_with("# ")).filter_map(|l| {
        let (key,value)=l.split_once(": ")?;
        matches!(key,"digest_turns"|"digest_revision"|"how").then(||(key,value.to_owned()))
    }).collect::<Vec<_>>();
    Ok(crate::ops::set_frontmatter_fields(&format!("{prefix}\n# {title}\n{extra}{heading}{tail}"),&changes))
}

fn excerpt_chars(t: &RawTurn) -> usize {
    t.ask.chars().count() + t.answer.chars().count() + t.actions.iter().map(|a|a.chars().count()+16).sum::<usize>() + 40
}

fn resolve_session_project_turns(sess: &RawSession, turns: &[RawTurn]) -> (String, String) {
    let (mut proj, mut proot) = if sess.cwd.is_empty() { (String::new(), String::new()) } else { crate::ops::resolve_proj_pair(Some(&sess.cwd), None) };
    let had_container_cwd = !sess.cwd.is_empty() && proj.is_empty();
    if !had_container_cwd && proj.is_empty() && !sess.project_hint.trim().is_empty() && !crate::config::is_container_dir_name(&sess.project_hint) {
        proj = sess.project_hint.clone();
    }
    if proj.is_empty() {
        let mut slices: Vec<(&str, usize)> = Vec::new();
        for t in turns {
            for a in &t.actions { slices.push((a.as_str(), 3)); }
            if !t.ask.is_empty() { slices.push((t.ask.as_str(), 2)); }
            if !t.answer.is_empty() { slices.push((t.answer.as_str(), 1)); }
        }
        if let Some((ip, ir)) = crate::config::infer_project_from_paths(&sess.cwd, &slices) {
            proj = ip;
            proot = ir;
        }
    }
    (proj, proot)
}

pub(crate) fn resolve_session_project(sess: &RawSession) -> (String, String) {
    resolve_session_project_turns(sess, &sess.turns)
}

fn write_session_day_pages(vault: &Path, folder: &Path, en: bool, sess: &RawSession, day: NaiveDate, dturns: &[RawTurn], existing: &ExistingPages, mode: DistillMode, cli_opt: Option<&str>, model_opt: Option<&str>, dry_run: bool, budget: &mut ImportProgress) -> Result<(usize, bool, bool, usize, usize), String> {
    budget.received_revision = None;
    budget.request_id = None;
    if dturns.is_empty() { return Ok((0, false, false, 0, 0)); }
    let policy_at_start=read_import_state()?;
    if budget.grant.as_ref().is_some_and(|expected|expected!=&policy_at_start) {
        return Err("authorization changed before processing this session day".into());
    }
    let local_evidence=live::restricted(vault,sess) || policy_at_start.local_only(&sess.agent);
    let (day_s, sid_tag) = (day.format("%Y-%m-%d").to_string(), short_sid_tag(&sess.agent, &sess.session_id));
    let prior = existing.get(&(sess.agent.clone(),sess.session_id.clone(), day_s.clone())).cloned().unwrap_or_default();
    let mut prior_contents = HashMap::new();
    let mut lifecycle = None;
    let today = crate::ops::effective_today().to_string();
    let mut inactive = false;
    let (mut db, mut dc, mut supps, mut sup_by, mut prot) = (String::new(), 0, Vec::new(), String::new(), false);
    let title = if sess.custom_title.is_empty() { &dturns[0].ask } else { &sess.custom_title };
    let title_slug = safe_title_slug(&redact(title), 40);
    let mut private_excerpt = crate::redact::is_outbound_secret_page(title, &BTreeMap::new());
    let mut by_t: HashMap<&str, Vec<&RawTurn>> = HashMap::new();
    let (proj, proot) = resolve_session_project_turns(sess, dturns);
    if matches_exclusion(&proot, &budget.exclusions) { return Ok((0, false, false, 0, 0)); }
    if !prior.is_empty() { for t in dturns { by_t.entry(&t.hm).or_default().push(t); } }
    for p in &prior {
        let raw = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let meta = split_frontmatter(&raw).0;
        if !matches!(meta.get("source").map(String::as_str), Some(MARK_SOURCE | "krouter-import"))
            || meta.get("session") != Some(&sess.session_id) || meta.get("date") != Some(&day_s)
            || meta.get("agent").is_some_and(|a| a != &sess.agent)
            || meta.get("type").is_some_and(|t| t != "session-excerpt") {
            return Err(format!("excerpt ownership changed: {}", p.display()));
        }
        let fields: Vec<_> = ["status", "valid_from", "invalid_at", "superseded_by"].into_iter()
            .filter_map(|key| meta.get(key).map(|value| (key, value.clone()))).collect();
        if lifecycle.as_ref().is_some_and(|prev| prev != &fields) {
            return Err(format!("conflicting status or validity across excerpt parts: {}", p.display()));
        }
        lifecycle = Some(fields);
        inactive |= !crate::markdown::in_force(&meta, &today)
            || meta.get("superseded_by").is_some_and(|s| !s.is_empty());
        let (dg, cov, man, sb, sec) = extract_existing_digest_and_supplements(&raw);
        if cov > dc { dc = cov; }
        if !dg.is_empty() {
            if !db.is_empty() && db != dg { return Err(format!("conflicting summaries: {}", p.display())); }
            db = dg;
        }
        if !man.is_empty() && !supps.contains(&man) { supps.push(man); }
        if sup_by.is_empty() { sup_by = sb; }
        prot |= sec;
        private_excerpt |= sec || crate::redact::is_outbound_secret_page(
            &p.to_string_lossy(), &split_frontmatter(&raw).0,
        );
        prior_contents.insert(p.clone(), raw);
    }
    if inactive { return Ok((0, false, false, 0, 0)); }
    for (p, raw) in &prior_contents {
        if !evidence_intact(raw, Some(dturns), true) || input_is_shorter(raw, &by_t, dturns.len()) {
            if !dry_run && sess.agent == "cursor" {
                let meta = split_frontmatter(raw).0;
                let mut changes = Vec::new();
                for (key, value) in [("project", &proj), ("project_root", &proot)] {
                    if !value.is_empty() && meta.get(key) != Some(value) {
                        changes.push((key, format!("\"{}\"", value.replace('"', "'"))));
                    }
                }
                if dturns.iter().any(|t| t.ts.is_empty()) && !meta.contains_key("undated_turns") {
                    changes.push(("undated_turns", "file-mtime".into()));
                }
                if !changes.is_empty() {
                    let _day=acquire_named_lock(&format!("publish-{}",queue::key(sess,day))).map_err(|e|e.to_string())?;
                    let _policy=privacy::policy_lock()?;
                    if read_import_state()?!=policy_at_start || crate::capture::session_opt_out_status(&sess.agent,&sess.session_id)? {return Err("permission changed".into());}
                    crate::config::install_file(p,Some(&crate::config::sha256_hex(raw.as_bytes())),crate::ops::set_frontmatter_fields(raw, &changes).as_bytes(),0o600).map_err(|e|e.to_string())?;
                }
            }
            budget.preserved += 1;
            eprintln!("kept complete existing excerpt: source does not cover all recorded turns in {}", p.display());
            return Ok((0, false, false, 0, 0));
        }
    }
    // A legacy manifest authorizes its original actions only. The excerpt still
    // uses the current evidence, including tool results recorded since then.
    let authorized = budget.authorized_turns.take();
    // Retained historical interruptions stay readable on the page, never in the model prefix.
    let source=authorized.as_deref().unwrap_or(dturns);
    let positions:Vec<usize>=source.iter().enumerate().filter_map(|(i,t)|t.eligible().then_some(i)).collect();
    let filtered:Vec<_>=if positions.len()==source.len() {Vec::new()}else{positions.iter().map(|i|source[*i].clone()).collect()};
    let model_turns=if positions.len()==source.len(){source}else{filtered.as_slice()};
    let eligible=model_turns.len();
    let verified_coverage = dc<=eligible && (dc>0 || db.is_empty()) && prior_contents.values().all(|raw|{
        let meta=split_frontmatter(raw).0;
        if meta.get("coverage_pending").is_some_and(|s|s=="true"){return false;}
        if !meta.contains_key("digest_turns"){return true;}
        if meta.get("digest_turns").and_then(|v|v.parse::<usize>().ok())!=Some(dc){return false;}
        if let Some(sig)=meta.get("digest_revision"){
            *sig==queue::revision(sess,&model_turns[..dc])
        } else {
            dc<=dturns.len() && dturns[..dc].iter().all(RawTurn::eligible) &&
                meta.contains_key("turn_evidence") && evidence_intact(raw,Some(dturns),false)
        }
    });

    let limit=budget.through.get(&day).copied().unwrap_or(eligible);
    if limit>eligible{return Err("unverified backfill boundary".into());}
    let approved=model_turns;
    let model_turns=&approved[..limit];
    let original_digest = (db.clone(), dc);
    // A review has its own cursor. Keep the old summary and live cursor through failures.
    let start = budget.review_offset.unwrap_or(dc);
    let mut reviewed = start;
    let mut request = None;
    let mut received_at = None;
    let (mut dist_fail, mut ext_guards, mut ext_skills) = (false, Vec::new(), Vec::new());
    let mut uncertain_turns = Vec::new();
    let total_actions: usize = model_turns.iter().map(|t| t.actions.len()).sum();
    let min_turns = if mode == DistillMode::LlmOnly && total_actions < 2 && model_turns.len()==1
        && !crate::extract::has_durable_evidence(&model_turns[0].ask) { 2 } else { 1 };
    if verified_coverage && (mode != DistillMode::Off || budget.planning) && !private_excerpt && model_turns.len() >= min_turns && start < model_turns.len() {
        let mut bullets: Vec<String> = db.lines().map(String::from).collect();
        let all_refs: Vec<_> = model_turns.iter().map(|t| crate::extract::RawTurnRef { hm: &t.hm, ask: &t.ask, answer: &t.answer, actions: &t.actions }).collect();
        let skip_sop = crate::extract::is_scheduled_sop_template_session(&all_refs);
        if !skip_sop { budget.eligible += 1; }
        if !skip_sop && !dry_run && mode != DistillMode::Off {
            uncertain_turns.extend(model_turns.iter().enumerate().skip(start)
                .filter(|(_, t)| crate::extract::uncertain_rule(&t.ask)).map(|(i, _)| i));
        }
        let collect_local = |guards: &mut Vec<DistillGuardrail>, start_dc: usize| {
            for it in crate::extract::extract_from_turns_local(&proj, &all_refs, start_dc) {
                if it.kind == "guardrail" {
                    guards.push(DistillGuardrail::from_item(it, 0));
                }
            }
        };
        let can_call = !local_evidence && !skip_sop && budget.sessions < budget.limit && matches!(mode, DistillMode::LlmOnly | DistillMode::LlmOrLocal);
        let id = queue::key(sess,day);
        let revision = queue::revision(sess, model_turns);
        let review = budget.queued_run && !budget.legacy_queue && budget.review_offset.is_some();
        let unpublished = if can_call { queue::received(vault, &id)? } else { None };
        if unpublished.is_some() {
            // Keep capturing locally, but a paid reply awaiting publication
            // must consume neither a preview slot nor a new request.
            budget.prior_received += 1;
            if !dry_run { budget.received_revision = unpublished; }
            dist_fail = true;
        } else if can_call && queue::blocks_submission(vault, &id, &revision, start, review, &policy_at_start.queue_id)? {
            // Keep saving new local evidence, without sending the unresolved prefix again.
            dist_fail=true;
            budget.prior_unknown += 1;
            if !dry_run && mode==DistillMode::LlmOrLocal {collect_local(&mut ext_guards,dc);}
        } else if can_call && !budget.unknown && !budget.deferred {
            budget.sessions += 1;
            budget.chars += model_turns[start..].iter().map(|t| t.ask.chars().count() + t.answer.chars().count()).sum::<usize>();
            if !dry_run {
                let ctx_bullets: Vec<String> = if start == 0 || bullets.is_empty() || budget.review_offset.is_some() {
                    Vec::new()
                } else {
                    bullets.iter().filter(|b| !review::unverified(b)).cloned().collect()
                };
                let _waiting=if !budget.live && !capture_disabled_by_env(){
                    let waiting=crate::config::try_acquire_named_lock("history-turn").map_err(|e|e.to_string())?
                        .ok_or("deferred: another batch is dispatching")?;
                    live::offer_turn(vault)?;
                    Some(waiting)
                }else{None};
                let _lane=admission::session_channel(vault, budget.live)?;
                let generation=read_import_state()?.queue_id;
                let lease = crate::config::try_acquire_named_lock(&format!("history-{id}")).map_err(|e|e.to_string())?
                    .ok_or("deferred: session day already owned")?;
                if live::restricted(vault,sess) || generation != policy_at_start.queue_id
                    || queue::blocks_submission_with_lock(vault, &id, &revision, start, review, &generation, true)? {
                    return Err("restricted or unresolved model request".into());
                }
                if let Some(received) = queue::received_with_lock(vault, &id, true)? {
                    budget.prior_received += 1;
                    budget.received_revision = Some(received);
                    // Skip this day, not the rest of a multi-day live session.
                    return Ok((0, false, true, 0, 0));
                }
                if let Some((path, digest)) = &budget.checked_excerpt {
                    let _publish = acquire_named_lock(&format!("publish-{id}")).map_err(|e| e.to_string())?;
                    if path.is_symlink() || crate::config::sha256_hex(&fs::read(path).map_err(|e|e.to_string())?) != *digest {
                        return Err("history excerpt changed before submission".into());
                    }
                }
                let request_id=crate::config::sha256_hex(format!("{id}/{generation}/{revision}/{start}/{:?}/{}",Utc::now().timestamp_nanos_opt(),std::process::id()).as_bytes());
                budget.request_id=Some(request_id.clone());
                budget.cli_only=crate::llm::cli_only_configured(Some(vault), cli_opt);
                let token = {
                    let _policy=privacy::policy_lock()?;
                    if read_import_state()?!=policy_at_start || crate::capture::session_opt_out_status(&sess.agent,&sess.session_id)?
                        || budget.sources.is_empty() || !budget.sources.iter().all(admission::Source::unchanged) {
                        return Err("deferred: input or grant changed".into());
                    }
                    queue::record(vault,&id,&generation,"running",budget)?
                };
                budget.unknown=false;
                budget.deferred=false;
                let existing_guardrails = crate::ops::active_guardrails_context_for_prompt(vault, &proot, 20);
                let requests = crate::llm::request_timing();
                let permit=admission::Permit::Session(admission::Session{vault,state:&policy_at_start,session:sess,sources:&budget.sources,
                    job:&id,token:&token,request:&request_id,once:budget.explicit_model,live_generation:budget.live_generation.as_deref()});
                let response = crate::extract::reflect_from_turns_llm(vault, &sess.agent, &proj, &all_refs[start..], &ctx_bullets, &existing_guardrails, &proot, cli_opt, model_opt,Some(&permit));
                let (calls, millis) = crate::llm::request_timing();
                if calls > requests.0 {
                    budget.requests += calls - requests.0;
                    budget.request_ms += millis - requests.1;
                    received_at = Some(std::time::Instant::now());
                }
                // A malformed model reply may already have been billed. Preserve the
                // barrier without advancing the checkpoint past its failed segment.
                let error = match &response {
                    Ok(r) => r.failed_error.as_deref(),
                    Err(e) => Some(e.as_str()),
                };
                let paid_touched = admission::paid_api_touched(&request_id).unwrap_or(true);
                budget.cli_only = !paid_touched;
                if paid_touched && (error.is_none() || error == Some(crate::extract::INVALID_REFLECTION)) {
                    budget.received_revision = Some(revision);
                    queue::acknowledge(vault, &id, &generation, &token, budget)?;
                }
                match response {
                    Ok(res) => {
                        budget.rejected_items += res.rejected_items;
                        budget.rejected_actions += res.rejected_actions;
                        uncertain_turns.extend(res.review_turns.iter().map(|n| start + *n - 1));
                        uncertain_turns.sort_unstable();
                        uncertain_turns.dedup();
                        for mut it in res.items {
                            if it.kind == "guardrail" {
                                ext_guards.push(DistillGuardrail::from_item(it, start));
                            } else {
                                it.turn_idx = positions.get(start + it.turn_idx.saturating_sub(1)).ok_or("invalid turn reference")? + 1;
                                if review::add_item(&mut bullets, &it) { budget.new_items += 1; }
                            }
                        }
                        ext_skills = res.skill_actions;
                        db = bullets.join("\n");
                        reviewed = (start + res.covered_turns).min(model_turns.len());
                        dc = dc.max(reviewed);
                        if let Some(err) = res.failed_error {
                            budget.note_error(&err);
                            dist_fail = true;
                            eprintln!("distill {} {sid_tag} (partial {reviewed}/{}): {}", sess.agent, model_turns.len(), err.chars().take(180).collect::<String>());
                            if mode == DistillMode::LlmOrLocal && dc < model_turns.len() {
                                collect_local(&mut ext_guards, dc);
                            }
                        }
                    }
                    Err(e) => {
                        budget.note_error(&e);
                        dist_fail = true; eprintln!("distill {} {sid_tag}: {}", sess.agent, e.chars().take(180).collect::<String>());
                        if mode == DistillMode::LlmOrLocal { collect_local(&mut ext_guards, dc); }
                    }
                }
                if budget.queued_run {budget.model_lease=Some(lease);}
                else {request=Some((id,generation,lease));}
            }
        } else if !dry_run && !skip_sop && mode == DistillMode::LocalOnly {
            collect_local(&mut ext_guards, dc);
        }
    }
    let first_fp = turn_fingerprint(&dturns[0]);
    let (mut chunks, mut chunk_start, mut cur_c) = (Vec::new(), 0usize, 0usize);
    for (i, t) in dturns.iter().enumerate() {
        let est = excerpt_chars(t);
        if i > chunk_start && cur_c + est > PAGE_MAX_CHARS { chunks.push(&dturns[chunk_start..i]); chunk_start = i; cur_c = 0; }
        cur_c += est;
    }
    chunks.push(&dturns[chunk_start..]);
    if dry_run { return Ok((chunks.len(), false, false, 0, 0)); }

    let _publish=acquire_named_lock(&format!("publish-{}",queue::key(sess,day))).map_err(|e|e.to_string())?;
    let _policy=privacy::policy_reader()?;
    let current=read_import_state()?;
    if let Some(g)=budget.live_generation.as_deref(){
        if !live::current_review(vault,sess,g)? {return Err("live target or authorization changed".into());}
    }
    if (budget.request_id.is_some() && (current!=policy_at_start || !budget.sources.iter().all(admission::Source::unchanged) || live::restricted(vault,sess)))
        || policy_at_start.at!=current.at || policy_at_start.consent!=current.consent || current.distill!=policy_at_start.distill
        || policy_at_start.queue_id!=current.queue_id || !current.applies_to(vault)
        || current.consent && !current.includes(&sess.agent) || matches_exclusion(&sess.cwd,&current.exclude_roots)
        || current.local_only(&sess.agent)!=policy_at_start.local_only(&sess.agent)
        || crate::capture::session_opted_out(&sess.agent,&sess.session_id) {return Err("capture policy changed during import".into())}
    if budget.request_id.is_some() && prior.is_empty() && index_existing_imported_pages(folder).contains_key(&(sess.agent.clone(),sess.session_id.clone(),day_s.clone())) {
        return Err("newer excerpt published during import".into())
    }
    let tot_p = chunks.len();
    let mut wpaths = Vec::with_capacity(tot_p);
    for pno in 1..=tot_p {
        let main_n = format!("{day_s}｜{title_slug}（{sid_tag}）.md");
        let fname = if tot_p == 1 || (pno == 1 && folder.join(&main_n).is_file()) { main_n } else { format!("{day_s}｜{title_slug}（{sid_tag}-p{pno}）.md") };
        let mut target = folder.join(&fname);
        // Titles change as host wrappers are removed. Keep links and review IDs stable.
        let part = format!("-p{pno}）.md");
        if let Some(p) = prior.iter().find(|p| p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
            n.ends_with(&part) || (pno == 1 && n.strip_suffix("）.md")
                .and_then(|s| s.rsplit_once("-p")).and_then(|(_, x)| x.parse::<usize>().ok()).is_none())
        })) {
            target = p.clone();
        } else if target.exists() && sid_tag != sess.session_id && sess.session_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            target = folder.join(fname.replace(&format!("（{sid_tag}"), &format!("（{}", sess.session_id)));
        }
        if !prior_contents.contains_key(&target) && target.is_file() && !target.is_symlink() {
            let archived = fs::read_to_string(&target).map_err(|e| e.to_string())?;
            let m = split_frontmatter(&archived).0;
            if m.get("source").is_some_and(|s| matches!(s.as_str(), MARK_SOURCE | "krouter-import"))
                && m.get("type").is_some_and(|s| s == "session-excerpt")
                && m.get("agent") == Some(&sess.agent) && m.get("session") == Some(&sess.session_id)
                && m.get("date") == Some(&day_s) && review::machine_archive(&m)
            {
                target = folder.join(format!("{day_s}｜{title_slug}（{}-p{pno}）.md", queue::key(sess, day)));
            }
        }
        if target.is_symlink() { return Err("linked excerpt target".into()); }
        if target.try_exists().map_err(|e| e.to_string())? {
            if !prior_contents.contains_key(&target) { return Err(format!("unrecognized excerpt target: {}", target.display())); }
            let m = split_frontmatter(&fs::read_to_string(&target).map_err(|e| format!("{}: {e}", target.display()))?).0;
            if !matches!(m.get("source").map(String::as_str), Some(MARK_SOURCE | "krouter-import")) || m.get("session") != Some(&sess.session_id) {
                return Err(format!("excerpt path already belongs to another page: {}", target.display()));
            }
        }
        wpaths.push(target);
    }
    let render = |idx: usize, ck: &[RawTurn], digest: &str, coverage: usize| {
        let pno = idx + 1;
        let first = 1 + chunks[..idx].iter().map(|part| part.len()).sum::<usize>();
        let mut pt = render_excerpt_page(en, verified_coverage.then_some(eligible), &sess.agent, if sess.agent == "codex" { &sid_tag } else { &sess.session_id }, day, &proj, &proot, &title_slug, ck,
            if pno == 1 { &first_fp } else { "" }, if pno == 1 { digest } else { "" }, if pno == 1 { coverage } else { 0 }, &sup_by, pno, tot_p, Some(first));
        if pno==1 {
            if !verified_coverage {pt.insert_str(4,"coverage_pending: true\n");}
            else if coverage>0 {pt.insert_str(4,&format!("digest_revision: {}\n",queue::revision(sess,&approved[..coverage])));}
        }
        if let Some(fields) = &lifecycle { pt = crate::ops::set_frontmatter_fields(&pt, fields); }
        if local_evidence {pt.insert_str(4,"local_only: true\n");}
        if prot { pt.insert_str(4, "secret: true\n"); }
        if pno == 1 && !supps.is_empty() { pt.push('\n'); pt.push_str(&redact(&supps.join("\n\n"))); pt.push('\n'); }
        pt
    };
    // Keep the previous checkpoint until all derived writes have succeeded.
    let mut bodies: Vec<_> = chunks.iter().enumerate().map(|(i, ck)| render(i, ck, &original_digest.0, original_digest.1)).collect();
    // Old jobs can add a checkpoint, never repaginate or replace newer evidence.
    let mut rebased=budget.legacy_queue;
    for (path, old) in &prior_contents {
        let now=fs::read_to_string(path).map_err(|e|e.to_string())?;
        if now!=*old {
            if budget.request_id.is_some() && append_only_excerpt(old,&now,en) {
                rebased=true;
            } else {
                return Err(format!("excerpt edited during import: {}",path.display()));
            }
        }
    }
    if rebased {
        for (body,path) in bodies.iter_mut().zip(&wpaths) {
            *body=fs::read_to_string(path).map_err(|e|e.to_string())?;
            if prior_contents.get(path).is_none_or(|old|old!=body && !append_only_excerpt(old,body,en)) {
                return Err("incompatible excerpt update".into());
            }
        }
    }
    let changed = !rebased && wpaths.iter().zip(&bodies).any(|(p, b)| prior_contents.get(p) != Some(b));
    if changed {
        if !bodies.iter().all(|body| evidence_intact(body, Some(dturns), false)) {
            return Err("rendered excerpt does not match its source evidence".into());
        }
        publish_excerpt_parts(&wpaths,&bodies,&prior_contents)?;
        for (path, expected) in wpaths.iter().zip(&bodies) {
            if fs::read_to_string(path).as_ref().ok() != Some(expected) {
                return Err(format!("excerpt readback failed: {}", path.display()));
            }
        }
    }
    let mut published = if changed { wpaths.len() } else { 0 };
    for op in prior {
        if !rebased && !wpaths.contains(&op) {
            let expected=crate::config::sha256_hex(prior_contents.get(&op).ok_or("unknown excerpt version")?.as_bytes());
            crate::config::remove_verified(&op,&expected).map_err(|e|format!("{}: {e}",op.display()))?;
        }
    }

    let srel = wpaths.first().and_then(|p| p.strip_prefix(vault).ok()).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let slink = (!srel.is_empty()).then(|| format!("[[{}]]", srel.strip_suffix(".md").unwrap_or(&srel)));
    let mut gw = 0usize;
    for i in uncertain_turns {
        let i=*positions.get(i).ok_or("candidate outside verified turns")?;
        let mut local = i;
        let part = chunks.iter().position(|chunk| {
            if local < chunk.len() { return true; }
            local -= chunk.len();
            false
        }).ok_or("candidate evidence outside session")?;
        let rel = wpaths[part].strip_prefix(vault).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        let turn = &dturns[i];
        let at = if turn.hm == "--:--" { day_s.clone() } else { format!("{day_s}T{}", turn.hm) };
        crate::extract::queue_rule_review(vault, &rel, local + 1, &turn.ask, &at, "uncertain_intent")?;
        budget.candidates += 1;
    }
    if !ext_guards.is_empty() {
        let src_kind = if matches!(mode, DistillMode::LlmOrLocal | DistillMode::LocalOnly) { "lmemory-session-reflect" } else { "lmemory-distill" };
        fn non_e(s: &str) -> Option<&str> { let t = s.trim(); (!t.is_empty()).then_some(t) }
        for g in &ext_guards {
            let Some(&idx) = g.turn.checked_sub(1).and_then(|i|positions.get(i)) else {
                budget.rejected_items += 1;
                continue;
            };
            let origin=&dturns[idx];
            let time = if origin.hm == "--:--" { day_s.clone() } else { format!("{day_s}T{}", origin.hm) };
            let mut local_turn = idx+1;
            let part = chunks.iter().position(|chunk| {
                if local_turn <= chunk.len() { return true; }
                local_turn -= chunk.len(); false
            }).ok_or("guardrail evidence outside session")?;
            let rel = wpaths[part].strip_prefix(vault).map_err(|e|e.to_string())?.to_string_lossy().replace('\\', "/");
            if crate::extract::has_rule_review(vault, &rel, local_turn, &origin.ask)? { continue; }
            if proot.is_empty() && g.scope != "global" {
                crate::extract::queue_rule_review(vault, &rel, local_turn, &origin.ask, &time, "missing_project_root")?;
                budget.candidates += 1;
                continue;
            }
            let origin_link = format!("[[{}]]",rel.strip_suffix(".md").unwrap_or(&rel));
            let result = crate::ops::upsert_guardrail(vault, &crate::ops::GuardrailInput {
                evidence_at: Some(&time), evidence_turn: Some(local_turn), evidence_topic: g.topic.as_deref(),
                new_text: g.rule.trim(), old_text: non_e(&g.wrong), when: non_e(&g.when), scope: non_e(&g.scope),
                project: non_e(&proj), project_root: non_e(&proot), category: non_e(&g.category),
                source: Some(src_kind), source_ref: Some(&origin_link), commit_git: false, ..Default::default()
            })?;
            if result.mode == "candidate" { budget.conflicts += 1; } else if result.changed { gw += 1; }
        }
    }
    let mut sk_mut = 0usize;
    let mut touched_skill_rels: Vec<String> = Vec::new();
    if !ext_skills.is_empty() {
        let srep = crate::ops::apply_dated_skill_actions(vault, &ext_skills, &proj, &proot, slink.as_deref(), true, Some(&day_s));
        if srep.failed > 0 { return Err(format!("{} skill actions failed", srep.failed)); }
        sk_mut = srep.created + srep.updated + srep.merged + srep.retired;
        touched_skill_rels = srep.touched;
    }
    let all_turn_refs: Vec<_> = model_turns.iter().map(|t| crate::extract::RawTurnRef { hm: &t.hm, ask: &t.ask, answer: &t.answer, actions: &t.actions }).collect();
    crate::ops::record_skill_mentions_from_turns(vault, &sess.session_id, &proot, &all_turn_refs, &touched_skill_rels, slink.as_deref())?;
    let mut promoted_n = 0usize;
    if sk_mut > 0 {
        let (promoted, _) = crate::ops::skill_lifecycle_step(vault);
        promoted_n = promoted.len();
    }
    if gw > 0 || sk_mut > 0 || promoted_n > 0 {
        crate::ops::sync_auto_skills_to_hosts(vault, None)?;
    }
    if dc != original_digest.1 || db != original_digest.0 {
        if fs::read_to_string(&wpaths[0]).map_err(|e| e.to_string())? != bodies[0] {
            return Err("excerpt edited before checkpoint, retry import".into());
        }
        let rendered=render(0,chunks[0],&db,dc);
        let checkpoint=if rebased {append_checkpoint(&bodies[0],&rendered,en)?} else {rendered};
        if !evidence_intact(&checkpoint, None, false) {return Err("invalid excerpt evidence before checkpoint".into());}
        let expected=crate::config::sha256_hex(bodies[0].as_bytes());
        crate::config::install_file(&wpaths[0],Some(&expected),checkpoint.as_bytes(),0o600).map_err(|e|e.to_string())?;
        if fs::read(&wpaths[0]).map_err(|e|e.to_string())?!=checkpoint.as_bytes(){return Err("digest verification failed".into());}
        bodies[0]=checkpoint;
        published = published.max(1);
    }
    if reviewed == limit && reviewed > start { budget.completed += 1; }
    if budget.queued_run && budget.review_offset.is_some() { budget.review_offset = Some(reviewed); }
    let dist_now = reviewed > start && (db != original_digest.0 || gw + sk_mut + promoted_n > 0);
    if let Some((id,generation,_lease)) = request.filter(|_|!budget.queued_run) {
        let status=if budget.unknown {"unknown"} else if budget.deferred {"deferred"}
            else if dist_fail && budget.received_revision.is_some() {"received"} else if dist_fail {"failed"}
            else if dist_now {"complete"} else {"empty"};
        queue::record(vault,&id,&generation,status,budget)?;
        if status != "received" { budget.received_revision = None; }
    }
    if let Some(start) = received_at {
        budget.publish_ms += start.elapsed().as_millis() as u64;
    }
    if budget.live && !rebased {
        let known = verified_coverage;
        let mut state = serde_json::json!({"eligible":eligible, "covered":known.then_some(dc),
            "pending":known.then(||eligible-dc), "no_new":known && dc > 0 && db.is_empty()});
        if !known { state["status"] = Value::from("coverage_unverified"); }
        budget.days.insert(day_s, state);
        for (path,body) in wpaths.iter().zip(&bodies) {
            // The index also contains manual supplements. Model eligibility is counted above.
            let expected=crate::markdown::parse_page_turns(&split_frontmatter(body).0,body).into_iter().filter(|t|!t.is_digest_bullet).count();
            budget.index_checks.push((path.clone(),expected,crate::config::sha256_hex(body.as_bytes())));
        }
    }
    drop(_policy);
    drop(_publish);
    if published>0 && !dry_run && !sess.marker.blocked() && !is_excluded_eval_session(sess) {
        crate::assist::after_import(vault, &proot, &wpaths);
    }
    Ok((published, dist_now, dist_fail, gw, sk_mut))
}

type ExistingPages = HashMap<(String, String, String), Vec<PathBuf>>;
fn index_existing_imported_pages(folder: &Path) -> ExistingPages {
    let mut map=ExistingPages::new();
    for p in fs::read_dir(folder).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md")) {
        if let Ok(raw) = fs::read_to_string(&p) {
            let m = split_frontmatter(&raw).0;
            if review::machine_archive(&m) {
                // A real request later that day gets a new page. Keep the archived page intact.
                continue;
            }
            if matches!(m.get("source").map(String::as_str).unwrap_or(""), MARK_SOURCE | "krouter-import") {
                if let (Some(sid), Some(day)) = (m.get("session"), m.get("date")) { map.entry((canonical_agent(m.get("agent").map_or("",String::as_str)).to_owned(),sid.clone(),day.clone())).or_default().push(p); }
            }
        }
    }
    map
}

pub fn import_single_file_reflect(vault: &Path, file: &Path, agent_hint: Option<&str>, cid_hint: Option<&str>, cwd_hint: Option<&str>) -> Result<(usize, bool, usize, bool), String> {
    let st = read_import_state()?;
    if !st.applies_to(vault) || agent_hint.is_some_and(|a| !st.includes(a)) { return Ok((0, false, 0, false)); }
    let saved_cli = st.cli.trim();
    let cli_o = (!saved_cli.is_empty()).then_some(saved_cli);
    let mode = session_reflect_mode(st.allows_model());
    let (pages, dist, dist_fail, gw, _) = import_single_file_unlocked(vault, file, agent_hint, cid_hint, cwd_hint, mode, cli_o, None, false, false, &mut ImportProgress { grant:Some(st.clone()),limit: usize::MAX, exclusions: st.exclude_roots, ..Default::default() })?;
    Ok((pages, dist, gw, dist_fail))
}

pub(crate) fn import_single_file_local(vault: &Path, file: &Path, agent_hint: Option<&str>, cid_hint: Option<&str>, cwd_hint: Option<&str>) -> Result<(usize, bool, usize), String> {
    let st=read_import_state()?;
    let (pages, dist, _, gw, _) = import_single_file_unlocked(vault, file, agent_hint, cid_hint, cwd_hint, DistillMode::Off, None, None, false, false, &mut ImportProgress { grant:Some(st.clone()),exclusions: st.exclude_roots, ..Default::default() })?;
    Ok((pages, dist, gw))
}

fn source_agent<'a>(file:&Path, hint:Option<&'a str>)->&'a str {
    if let Some(a)=hint { return canonical_agent(a); }
    let name=file.file_name().and_then(|s|s.to_str()).unwrap_or("");
    let has=|dir:&str|file.components().any(|c|c.as_os_str()==dir);
    if has("antigravity")||has("antigravity-cli")||matches!(name,"transcript.jsonl"|"transcript_full.jsonl") {"antigravity"}
    else if has(".codex")||name.starts_with("rollout-")||name.ends_with(".jsonl.zst") {"codex"}
    else if has(".cursor") {"cursor"} else if has(".pi") {"pi"} else {"claude-code"}
}
fn read_transcript_for_hint(file: &Path, agent_hint: Option<&str>) -> Option<RawSession> {
    let agent=source_agent(file,agent_hint);
    if privacy::blocked_source(agent,file).ok()? {return None;}
    match agent {
        "antigravity"=>read_antigravity_transcript(file),
        "codex"=>read_codex_transcript(file),
        "cursor"=>read_cursor_transcript(file),
        "pi"=>read_pi_transcript(file,ActionFormat::Current),
        "claude-code"=>read_claude_transcript(file,ActionFormat::Current),
        _=>None,
    }
}

pub(crate) fn inspect_session_for_throttle(file: &Path, agent_hint: Option<&str>) -> Option<(Vec<String>, usize)> {
    read_transcript_for_hint(file, agent_hint).map(|s| {
        let actions: usize = s.turns.iter().map(|t| t.actions.len()).sum();
        let asks: Vec<String> = s.turns.into_iter().map(|t| t.ask).collect();
        (asks, actions)
    })
}

fn import_single_file_unlocked(vault: &Path, file: &Path, agent_hint: Option<&str>, cid_hint: Option<&str>, cwd_hint: Option<&str>, mode: DistillMode, cli_opt: Option<&str>, model_opt: Option<&str>, dry_run: bool, sync_embed: bool, budget: &mut ImportProgress) -> Result<(usize, bool, bool, usize, usize), String> {
    budget.sources.clear();
    budget.recovery=None;
    let agent=source_agent(file,agent_hint);
    if cid_hint.is_some_and(|sid|crate::capture::session_opted_out(agent,sid))
        || privacy::blocked_source(agent,file)? || cwd_hint.is_some_and(|c|matches_exclusion(c,&budget.exclusions))
        || budget.grant.as_ref().is_some_and(|s|!s.applies_to(vault)||(s.consent&&!s.includes(agent))) {
        return Ok((0,false,false,0,0));
    }
    let agent_hint=Some(agent);
    if matches!(mode,DistillMode::LlmOnly|DistillMode::LlmOrLocal) && !dry_run {
        let actual=if agent=="antigravity" && file.with_file_name("transcript_full.jsonl").is_file(){file.with_file_name("transcript_full.jsonl")}else{file.to_path_buf()};
        budget.sources.push(admission::Source::capture(&actual)?);
    }
    if let Some(agent @ ("gemini-cli"|"opencode")) = agent_hint {
        let mut out = (0, false, false, 0, 0);
        let rows = if agent == "opencode" && cid_hint.is_some() { sources::read_opencode(file, cid_hint)? } else { sources::read(agent, file)? };
        for row in rows {
            let (pages,ok,failed,guards,skills) = import_parsed_session(vault,row,cwd_hint,mode,cli_opt,model_opt,dry_run,sync_embed,budget)?;
            out.0+=pages; out.1|=ok; out.2|=failed; out.3+=guards; out.4+=skills;
        }
        return Ok(out);
    }
    let mut sess = if agent_hint==Some("antigravity") && cid_hint.is_some() {
        read_agy(file,true,ActionFormat::Current)
    } else {read_transcript_for_hint(file, agent_hint)}.ok_or_else(|| "no eligible turns in transcript".to_string())?;
    if matches!(sess.agent.as_str(),"codex"|"antigravity") {
        budget.recovery=Some(sess.turns.clone());
        sess.turns.retain(RawTurn::eligible);
    }
    if let Some(c) = cid_hint.filter(|s| !s.is_empty()) {
        if c!=sess.session_id && (sess.marker.blocked() || matches!(sess.agent.as_str(),"codex"|"antigravity")) {return Err("source session identity changed".into());}
        sess.session_id = c.into();
    }
    if let Some(c) = cwd_hint.filter(|s| !s.is_empty() && sess.cwd.is_empty()) { sess.cwd = c.into(); }
    import_parsed_session(vault, sess, cwd_hint, mode, cli_opt, model_opt, dry_run, sync_embed, budget)
}

/// Recover only completed turns from the last local Codex session. No
/// reflection, inference or opt-out removal is performed by this path.
pub(crate) fn recover_codex(vault: &Path, file: &Path, sid: &str, root: &str) -> Result<bool, String> {
    let st = read_import_state()?;
    if !st.consent || !st.includes("codex") || !st.applies_to(vault) || capture_disabled_by_env() || !is_valid_uuid(sid) || matches_exclusion(root, &st.exclude_roots)
        || !crate::assist::enabled_for(vault, root) { return Ok(false); }
    if crate::capture::session_opt_out_status("codex",sid)? || !eligible_codex_file(file, sid, root)? { return Ok(true); }
    let Some((sess, settled, all)) = read_codex_turns(file, true) else { return Ok(false); };
    if sess.marker==CaptureMark::Skip{return Ok(true);}
    if sess.marker==CaptureMark::User {let p=privacy::request(vault,"codex",sid,root,"user_marker")?; privacy::resume(vault,&p)?;return Ok(true);}
    if sess.session_id != sid || sess.cwd.is_empty() || project_root(&sess.cwd) != root
        || is_excluded_eval_session(&sess) { return Ok(true); }
    if st!=read_import_state()? || !crate::assist::enabled_for(vault, root) {return Ok(false);}
    let mut budget = ImportProgress { grant:Some(st.clone()),recovery: Some(all), exclusions: st.exclude_roots, ..Default::default() };
    import_parsed_session(vault, sess, Some(root), DistillMode::Off, None, None, false, false, &mut budget)?;
    Ok(settled && budget.preserved == 0)
}

// Recovery can mark an old page that contains *only* interrupted turns. No
// new interruption is persisted, and existing role text remains readable locally.
fn retain_recorded(sess:&RawSession,all:&[RawTurn],existing:&ExistingPages,days:&mut BTreeMap<NaiveDate,Vec<RawTurn>>,
                   in_scope:impl Fn(NaiveDate)->bool)->Result<(),String>{
    let mut candidates=BTreeMap::<NaiveDate,Vec<&RawTurn>>::new();
    for t in all.iter().filter(|t|!t.eligible() && in_scope(t.day)){
        candidates.entry(t.day).or_default().push(t);
    }
    let key=|hm:&str,q:&str,a:&str|{
        let norm=|s:&str|s.split_whitespace().collect::<Vec<_>>().join(" ");
        (hm.to_owned(),norm(q),norm(a))
    };
    for (day,items) in candidates {
        let Some(paths)=existing.get(&(sess.agent.clone(),sess.session_id.clone(),day.to_string())) else{continue};
        let mut recorded=HashSet::new();
        for path in paths{
            let raw=fs::read_to_string(path).map_err(|e|e.to_string())?;
            let text=raw.split_once("\n## 补录原对话").map_or(raw.as_str(),|x|x.0);
            for t in crate::markdown::archived_turns(&split_frontmatter(text).0,text).iter().filter(|t|!t.is_digest_bullet){
                recorded.insert(key(&t.hm,&t.ask_raw,&t.ans_raw));
            }
        }
        let complete:HashSet<_>=days.get(&day).into_iter().flatten().map(turn_identity).collect();
        for t in items{
            if !complete.contains(&turn_identity(t)) && recorded.remove(&key(&t.hm,&captured_text(&t.ask),&captured_text(&t.answer))){
                days.entry(day).or_default().push(t.clone());
            }
        }
        if let Some(rows)=days.get_mut(&day){rows.sort_by(|a,b|a.ts.cmp(&b.ts));}
    }
    Ok(())
}

fn import_parsed_session(vault: &Path, sess: RawSession, cwd_hint: Option<&str>, mode: DistillMode, cli_opt: Option<&str>, model_opt: Option<&str>, dry_run: bool, sync_embed: bool, budget: &mut ImportProgress) -> Result<(usize, bool, bool, usize, usize), String> {
    let folder = zones::path(vault, FOLDER_DEFAULT);
    let st = read_import_state()?;
    if (st.consent && !st.includes(&sess.agent)) || !st.applies_to(vault) { return Ok((0, false, false, 0, 0)); }
    let existing = index_existing_imported_pages(&folder);
    if !sess.marker.blocked() && is_excluded_eval_session(&sess) { return Ok((0, false, false, 0, 0)); }
    if skip_session(vault, &sess, sess.marker, budget, dry_run)?
        || cwd_hint.is_some_and(|cwd| matches_exclusion(cwd, &budget.exclusions)) {
        return Ok((0, false, false, 0, 0));
    }
    let en = zones::lang(vault) == "en";
    let mut by_day: BTreeMap<NaiveDate, Vec<RawTurn>> = BTreeMap::new();
    let since=st.since_for(&sess.agent)?;
    let mode=if st.local_only(&sess.agent) && mode!=DistillMode::Off { DistillMode::LocalOnly } else {mode};
    for t in &sess.turns {
        if since.is_some_and(|at| !DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt|dt>=at)) { continue; }
        by_day.entry(t.day).or_default().push(t.clone());
    }
    if let Some(all)=budget.recovery.as_ref().filter(|_|since.is_none()){
        retain_recorded(&sess,all,&existing,&mut by_day,|d|budget.through.is_empty()||budget.through.contains_key(&d))?;
    }
    let (mut pages_tot, mut dist_any, mut dist_fail_any, mut gw_tot, mut sk_tot) = (0usize, false, false, 0usize, 0usize);
    let mut unpublished = None;
    let mut retryable_failure = false;
    let mut days = by_day.into_iter().peekable();
    while let Some((day, dt)) = days.next() {
        let blocked = budget.prior_unknown;
        budget.retry_after_receipt = retryable_failure || days.peek().is_some();
        let (pw, dn, df, gw, sk) = write_session_day_pages(vault, &folder, en, &sess, day, &dt, &existing, mode, cli_opt, model_opt, dry_run, budget)?;
        if budget.received_revision.is_some() {
            unpublished = budget.received_revision.take();
        } else {
            retryable_failure |= df && budget.prior_unknown == blocked && !budget.unknown;
        }
        pages_tot += pw; dist_any |= dn; dist_fail_any |= df; gw_tot += gw; sk_tot += sk;
    }
    if !dry_run && (gw_tot > 0 || sk_tot > 0 || dist_any) {
        let mut con = crate::index::connect(&crate::index::cache_path(vault)).map_err(|e| e.to_string())?;
        crate::index::refresh_with_embed(vault, &mut con, false, sync_embed).map_err(|e| e.to_string())?;
    }
    budget.retryable_failure |= retryable_failure;
    if unpublished.is_some() && !budget.unknown && !retryable_failure {
        budget.received_revision = unpublished;
        return Err("model response already received, publication not confirmed".into());
    }
    Ok((pages_tot, dist_any, dist_fail_any, gw_tot, sk_tot))
}

pub(crate) fn codex_session_roots() -> Vec<PathBuf> {
    let active = env::var("LMEMORY_CODEX_SESSIONS").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home_dir().join(".codex/sessions"));
    let arch = active.with_file_name("archived_sessions");
    if arch == active { vec![active] } else { vec![active, arch] }
}

fn normalize_turns(agent: &str, mut all_t: Vec<RawTurn>) -> Vec<RawTurn> {
    if matches!(agent, "cursor" | "opencode" | "gemini-cli") {
        return all_t;
    }
    all_t.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.hm.cmp(&b.hm)));
    let (mut dt, mut ibk): (Vec<RawTurn>, HashMap<String, usize>) = (Vec::new(), HashMap::new());
    for t in all_t {
        let dk = turn_identity(&t);
        if let Some(&pos) = ibk.get(&dk) {
            if (t.complete && !dt[pos].complete) || (t.complete==dt[pos].complete && t.answer.chars().count() >= dt[pos].answer.chars().count()) {
                dt[pos].complete=t.complete;
                if !t.actions.is_empty() {
                    for act in t.actions {
                        if !dt[pos].actions.contains(&act) {
                            dt[pos].actions.push(act);
                        }
                    }
                }
                dt[pos].answer = t.answer;
                if t.hm != "--:--" {
                    dt[pos].hm = t.hm;
                }
                if !t.ts.is_empty() {
                    dt[pos].ts = t.ts;
                }
            }
        } else {
            ibk.insert(dk, dt.len());
            dt.push(t);
        }
    }
    dt
}

const CHANNELS: &[&str] = &["claude-code", "codex", "pi", "cursor", "antigravity", "opencode", "gemini-cli"];

#[derive(Default, Serialize)]
struct ChannelReport {
    files: usize,
    unreadable: usize,
    no_eligible_session: usize,
    parsed: usize,
    excluded: usize,
    days: usize,
    pages: usize,
    eligible: usize,
    pending: usize,
    completed: usize,
    empty: usize,
    failed: usize,
}

fn read_source(agent: &str, path: &Path, format: ActionFormat) -> Result<Vec<RawSession>, String> {
    if privacy::blocked_source(agent,path)? {return Ok(vec![]);}
    if matches!(agent, "opencode" | "gemini-cli") {
        return sources::read(agent, path);
    }
    fs::File::open(path).map_err(|e| e.to_string())?;
    let source = match agent {
        "codex" => read_codex_checked(path,format)?,
        "antigravity" => read_agy(path,false,format),
        "cursor" => read_cursor_transcript(path),
        "pi" => read_pi_transcript(path,format),
        "claude-code" => read_claude_transcript(path,format),
        _ => return Err("unsupported history agent".into()),
    };
    Ok(source.into_iter().collect())
}

pub(crate) fn read_transcript_for_index(agent: &str, path: &Path) -> Result<Vec<RawSession>, String> {
    let source = match agent {
        "codex" => read_codex_tolerant(path),
        "antigravity" => read_agy_tolerant(path),
        "claude-code" => read_claude_transcript(path, ActionFormat::Current),
        "cursor" => read_cursor_transcript(path),
        "pi" => read_pi_transcript(path, ActionFormat::Current),
        "gemini-cli" => return sources::read_gemini_tolerant(path),
        "opencode" => return sources::read_opencode(path, None),
        _ => return Err("unsupported history agent".into()),
    };
    Ok(source.into_iter().collect())
}

pub(crate) fn discover_all_transcript_files() -> Vec<(&'static str, PathBuf)> {
    let (h, mut out) = (home_dir(), Vec::new());
    let env_dir = |k: &str, def: PathBuf| env::var(k).ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or(def);
    let claude_r = env_dir("LMEMORY_CLAUDE_PROJECTS", h.join(".claude/projects"));
    if claude_r.is_dir() {
        out.extend(WalkDir::new(claude_r).into_iter().flatten().filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl") && !e.path().components().any(|c| c.as_os_str() == "subagents")).map(|e| ("claude-code", e.into_path())));
    }
    for root in codex_session_roots() {
        out.extend(WalkDir::new(root).into_iter().flatten().filter(|e| e.file_type().is_file() && !e.path().components().any(|c| c.as_os_str() == "subagents") && { let n = e.file_name().to_string_lossy(); n.ends_with(".jsonl") || n.ends_with(".jsonl.zst") }).map(|e| ("codex", e.into_path())));
    }
    let cursor_r = env_dir("LMEMORY_CURSOR_PROJECTS", h.join(".cursor/projects"));
    if cursor_r.is_dir() {
        out.extend(WalkDir::new(cursor_r).into_iter().flatten().filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl") && e.path().components().any(|c| c.as_os_str() == "agent-transcripts")
            && !e.path().components().any(|c| c.as_os_str() == "subagents")).map(|e| ("cursor", e.into_path())));
    }
    let agy_roots: Vec<PathBuf> = match env::var("LMEMORY_ANTIGRAVITY_BRAIN") {
        Ok(c) if c.trim().is_empty() => Vec::new(), Ok(c) => vec![expand_tilde(&c)],
        Err(_) => vec![h.join(".gemini/antigravity/brain"), h.join(".gemini/antigravity-cli/brain")],
    };
    let self_conv = env::var("ANTIGRAVITY_CONVERSATION_ID").unwrap_or_default();
    for ar in agy_roots {
        for entry in fs::read_dir(&ar).ok().into_iter().flatten().flatten() {
            if !self_conv.is_empty() && entry.file_name().to_string_lossy() == self_conv { continue; }
            let logs = entry.path().join(".system_generated/logs");
            if let Some(p) = [logs.join("transcript_full.jsonl"), logs.join("transcript.jsonl")]
                .into_iter()
                .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) && p.ancestors().take(4).all(|a| fs::symlink_metadata(a).is_ok_and(|m| !m.file_type().is_symlink())))
            {
                out.push(("antigravity", p));
            }
        }
    }
    let pi_r = env::var("LMEMORY_PI_SESSIONS").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| env_dir("PI_CODING_AGENT_DIR", h.join(".pi/agent")).join("sessions"));
    if pi_r.is_dir() && !is_pi_symlink(&pi_r) {
        for pd in fs::read_dir(&pi_r).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| !is_pi_symlink(p) && p.is_dir()) {
            for f in fs::read_dir(&pd).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| !is_pi_symlink(p) && p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("jsonl")) {
                out.push(("pi", f));
            }
        }
    }
    out.extend(sources::discover());
    out
}

pub fn cli_import(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    if args.iter().any(|s|matches!(s.as_str(),"--help"|"-h")) {
        println!("lmemory import [--all | --days N | --intraday | --nightly] [--agents LIST] [--exclude-root PATH] [--file PATH]
  --local | --distill [--cli auto|CLI|api:NAME] [--distill-max N]   Select local or model processing
  --consent | --revoke    Save or revoke ongoing permission
  --queue                 With --consent --all --distill, queue selected history after local import
  --reprocess             With --queue, review eligible turns again even if previously covered
  --review-history        Audit and repair local imported evidence without calling a model
  --queue-status          Inspect counts and unresolved requests
  --reconcile-queue       Check legacy queued inputs locally without model calls
  --resume | --worker     Process one batch or continue across batches
  --dry-run               Preview without writing or calling a model");
        return 0;
    }
    let mut summary = Value::Null;
    let rc = import_sessions(vault_opt, args, &mut summary);
    if !summary.is_null() { println!("{summary}"); }
    rc
}

fn skip_session(v:&Path,sess:&RawSession,original:CaptureMark,budget:&mut ImportProgress,dry:bool)->Result<bool,String>{
    let excluded=matches_exclusion(&sess.cwd,&budget.exclusions)
        || (matches!(sess.agent.as_str(),"opencode"|"gemini-cli") && sess.cwd.is_empty() && !budget.exclusions.is_empty());
    let requested=matches_exclusion(&sess.cwd,&budget.requested_exclusions);
    let blocked=crate::capture::session_opt_out_status(&sess.agent,&sess.session_id)?;
    if !original.blocked() && !blocked && !excluded && !requested {return Ok(false);}
    budget.kept_out+=1;
    if !dry && (original==CaptureMark::User || requested) {
        let path=privacy::request(v,&sess.agent,&sess.session_id,&sess.cwd,if original==CaptureMark::User {"user_marker"}else{"exclude_root"})?;
        budget.removed_kept_out+=privacy::resume(v,&path)?;
    }
    Ok(true)
}

fn exclusion_only_args(args: &[String]) -> bool {
    let mut i = 0;
    let mut saw_excl = false;
    while i < args.len() {
        match args[i].as_str() {
            "--exclude-root" if i + 1 < args.len() => {
                saw_excl = true;
                i += 2;
            }
            "--vault" if i + 1 < args.len() => {
                i += 2;
            }
            "--json" | "--dry-run" => {
                i += 1;
            }
            _ => return false,
        }
    }
    saw_excl
}

pub(crate) fn import_sessions(vault_opt: Option<&Path>, args: &[String], summary: &mut Value) -> i32 {
    if args.iter().any(|s| s == "--review-history") {
        if args.iter().any(|s| !matches!(s.as_str(), "--review-history" | "--dry-run" | "--json")) {
            eprintln!("--review-history is a local operation. Use --vault before import.");
            return 2;
        }
        let Some(vault) = vault_opt.map(Path::to_path_buf).or_else(|| crate::config::vault_path(None)) else {
            eprintln!("set LMEMORY_VAULT or pass --vault"); return 2;
        };
        return match review::run(&vault, args.iter().any(|s| s == "--dry-run")) {
            Ok(report) => { *summary = report; 0 }
            Err(error) => { eprintln!("history review: {error}"); 1 }
        };
    }
    if args.first().is_some_and(|a|a=="--confirm-unexecuted") {
        if !(args.len()==3 || args.len()==4 && args[3]=="--dry-run") {return 2;}
        let Some(v)=vault_opt.map(Path::to_path_buf).or_else(||crate::config::vault_path(None)) else{return 2;};
        let dry=args.len()==4;
        return match queue::confirm_unexecuted(&v,&args[1],&args[2],dry) {
            Ok(())=>{ *summary=serde_json::json!({"import":if dry {"dry-run"} else {"confirmed_unexecuted"}}); 0 }
            Err(e)=>{ eprintln!("{e}");1 }
        };
    }
    let mut if_not_revoked = false;
    let mut enqueue = false;
    let mut reprocess = false;
    let mut queue_op = None;
    let (mut vault, mut days, mut all_h, mut yest, mut dist, mut dry, mut cons, mut rev, mut night, mut intra, mut local_o) =
        (vault_opt.map(Path::to_path_buf), 7i64, false, false, false, false, false, false, false, false, false);
    let (mut ov_opt, mut excl_r, mut exp_f, mut ag_flt, mut dmax, mut undo_r, mut cli_o, mut mod_o, mut i) =
        (None, Vec::new(), Vec::new(), Vec::new(), 40usize, None, None, None, 0usize);
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--days" if i + 1 < args.len() => { days = args[i + 1].parse().unwrap_or(7); if days <= 0 { all_h = true; } i += 2; }
            "--all" | "--all-history" => { all_h = true; i += 1; }
            "--agent" | "--agents" if i + 1 < args.len() => {
                for p in args[i + 1].split(',') {
                    let n = canonical_agent(&p.trim().to_lowercase()).to_owned();
                    if !CHANNELS.contains(&n.as_str()) { eprintln!("unrecognized history channel"); return 2; }
                    if !n.is_empty() && !ag_flt.contains(&n) { ag_flt.push(n); }
                }
                i += 2;
            }
            "--yesterday" => { yest = true; i += 1; }
            "--distill" => { dist = true; i += 1; }
            "--dry-run" => { dry = true; i += 1; }
            "--consent" => { cons = true; i += 1; }
            "--if-not-revoked" => { if_not_revoked = true; i += 1; }
            "--queue" => { enqueue = true; i += 1; }
            "--reprocess" => { reprocess = true; i += 1; }
            "--worker" | "--resume" | "--queue-status" | "--reconcile-queue" => {
                if queue_op.replace(args[i].as_str()).is_some() { eprintln!("conflicting queue actions"); return 2; }
                i += 1;
            }
            "--revoke" => { rev = true; i += 1; }
            "--nightly" => { night = true; yest = true; i += 1; }
            "--intraday" => { intra = true; days = 2; i += 1; }
            "--local" => { local_o = true; i += 1; }
            "--overlap" if i + 1 < args.len() => { ov_opt = Some(args[i + 1].clone()); i += 2; }
            "--exclude-root" if i + 1 < args.len() => {
                let root = expand_tilde(args[i + 1].trim());
                if root.as_os_str().is_empty() { eprintln!("empty exclusion"); return 2; }
                let normalized = fs::canonicalize(&root).unwrap_or(root);
                if !normalized.is_absolute() { eprintln!("use an absolute exclusion path"); return 2; }
                excl_r.push(normalized.to_string_lossy().into_owned());
                i += 2;
            }
            "--file" if i + 1 < args.len() => { exp_f.push(expand_tilde(&args[i + 1])); i += 2; }
            "--distill-max" if i + 1 < args.len() => { let Ok(p) = args[i + 1].parse::<usize>() else { eprintln!("invalid --distill-max"); return 2; }; dmax = if p == 0 { usize::MAX } else { p }; i += 2; }
            "--undo" if i + 1 < args.len() => { undo_r = Some(args[i + 1].clone()); i += 2; }
            "--cli" if i + 1 < args.len() => { cli_o = Some(args[i + 1].clone()); i += 2; }
            "--model" if i + 1 < args.len() => { mod_o = Some(args[i + 1].clone()); i += 2; }
            "--json" => i+=1,
            _ => {eprintln!("invalid or incomplete import option"); return 2;},
        }
    }
    if cli_o.as_deref().is_some_and(|c| !crate::llm::valid_selector(c)) { eprintln!("invalid model selector"); return 2; }
    if reprocess && !enqueue {
        eprintln!("--reprocess requires --queue"); return 2;
    }
    if let Some(op) = queue_op {
        if rev || cons || enqueue || dist || local_o || cli_o.is_some() || mod_o.is_some() || !exp_f.is_empty()
            || !ag_flt.is_empty() || !excl_r.is_empty() || night || intra || all_h || undo_r.is_some() {
            eprintln!("queue actions use the saved authorization only"); return 2;
        }
        let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { return 2; };
        return queue::command(&v, op, dry, None, summary);
    }
    if enqueue && (if_not_revoked || !dist || !cons || !all_h || !exp_f.is_empty() || rev || local_o || intra || night || yest || mod_o.is_some() || undo_r.is_some()) {
        eprintln!("--queue requires --consent --all --distill and a persistent model selector"); return 2;
    }
    let _lock = if dry { None } else {
        match acquire_named_lock("import") {
            Ok(g) => Some(g),
            Err(e) => { eprintln!("cannot lock import: {e}"); return 1; }
        }
    };
    let mut st = match read_import_state() { Ok(s) => s, Err(e) => { eprintln!("{e}"); return 1; } };
    let mut previous=st.clone();
    if rev {
        st.consent = false;
        st.at = Utc::now().to_rfc3339();
        st.distill = false;
        st.queue_id.clear();
        if !dry { if let Err(e) = save_import_state(&st) { eprintln!("revoke failed: {e}"); return 1; } }
        if !dry {
            if let Some(v)=vault.clone().or_else(||crate::config::vault_path(None)).filter(|p|p.is_dir() && st.applies_to(p)) {
                if let Err(e)=crate::ops::retract_guardrails(&v){eprintln!("permission revoked, managed rule retraction pending: {e}");return 1;}
            }
        }
        *summary = serde_json::json!({"import": if dry { "dry-run" } else { "revoked" }});
        return 0;
    }
    if if_not_revoked && !st.consent && !st.is_exclusion_only() {
        match state_dir().join("import.json").try_exists() {
            Ok(true) => {
                *summary = serde_json::json!({"import":"off","reason":"revoked"});
                return 0;
            }
            Ok(false) => {}
            Err(e) => { eprintln!("cannot verify previous import consent: {e}"); return 1; }
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { eprintln!("set LMEMORY_VAULT or pass --vault"); return 2; };
    if let Some(rid) = undo_r {
        if dry { *summary = serde_json::json!({"import":"dry-run","undo":rid}); return 0; }
        return match crate::ops::undo_run(&v, &rid) {
            Ok(m) => {
                if let Err(e) = crate::ops::sync_auto_skills_to_hosts(&v, None) { eprintln!("undo succeeded, skill sync failed: {e}"); return 1; }
                println!("{m}"); 0
            }
            Err(e) => { eprintln!("{e}"); 1 }
        };
    }
    for r in &excl_r { if !r.is_empty() && !st.exclude_roots.contains(r) { st.exclude_roots.push(r.clone()); } }
    if st.consent && !cons && ag_flt.iter().any(|a|!st.includes(a)) && (dist || !exp_f.is_empty() || night || intra) {
        eprintln!("source is outside the saved channel selection"); return 2;
    }
    if !excl_r.is_empty() && !dry {
        let may_remove_vault = (previous.consent && st.applies_to(&v)) || cons;
        if may_remove_vault {
            if let Err(e)=privacy::mark_projects(&v,&mut st,&excl_r){eprintln!("project removal refused: {e}");return 1;}
        }
        if !cons || enqueue || (if_not_revoked && st.consent) {
            if let Err(e)=save_import_state(&st){eprintln!("cannot save exclusions: {e}");return 1;}
            previous=st.clone();
        }
        if may_remove_vault {
            if let Err(e)=privacy::register_projects(&v,&st){eprintln!("project removal pending: {e}");return 1;}
        }
    }
    if exclusion_only_args(args) && !cons && !st.consent {
        drop(_lock);
        *summary = serde_json::json!({
            "import": if dry { "dry-run" } else { "done" },
            "reason": "exclusions_only",
            "exclude_roots": st.exclude_roots.len(),
            "pages": 0
        });
        return 0;
    }
    let keep_existing = if_not_revoked && st.consent;
    if keep_existing && st.extra.get("past_imported") == Some(&Value::Bool(false)) {
        *summary = serde_json::json!({"import":"done","reason":"capture_only","pages":0}); return 0;
    }
    if cons && !keep_existing {
        st.consent = true; st.distill = dist && !local_o;
        if !ag_flt.is_empty() { st.agents = ag_flt.clone(); }
        else if st.agents.is_empty() { st.agents = CHANNELS.iter().map(|s| s.to_string()).collect(); }
        st.history_scope = crate::config::vault_lock_key(&v);
        st.extra.insert("past_imported".into(), Value::Bool(true));
        st.queue_id.clear();
        if enqueue { st.queue_id = format!("{}-{}", Utc::now().timestamp_nanos_opt().unwrap_or_default(), std::process::id()); }
        if let Some(ref ov) = ov_opt { st.overlap = ov.clone(); }
        if let Some(ref c) = cli_o { st.cli = c.trim().to_string(); }
        if enqueue && st.cli.trim().is_empty() { st.cli="auto".into(); }
        st.at = Utc::now().to_rfc3339();
        if !dry && !enqueue { if let Err(e) = save_import_state(&st) { eprintln!("consent failed: {e}"); return 1; } }
    }
    if !st.applies_to(&v) {
        *summary = serde_json::json!({"import":"off","reason":"vault_mismatch"}); return 0;
    }
    let grant=if !dry && cons && !keep_existing && !enqueue {st.clone()}else{previous.clone()};
    drop(_lock);
    if !cons && !st.consent && !previous.at.is_empty() {
        *summary=serde_json::json!({"import":"off","reason":"revoked"});return 0;
    }
    if (night || intra) && !st.consent { *summary = serde_json::json!({"import": "off", "reason": "no consent recorded"}); return 0; }
    if (night || intra) && !local_o { dist = st.allows_model(); }
    let saved_cli = st.cli.trim();
    if st.allows_model() && !saved_cli.is_empty() && (saved_cli != "auto" || cli_o.is_none()) { cli_o = Some(saved_cli.to_string()); }
    if local_o { dist = false; }
    let (pending_removals,removed_kept_out)=if dry {(0,0)} else {match privacy::recover(&v){
        Ok(errors)=>errors,Err(error)=>{eprintln!("cannot verify pending removals: {error}");return 1;}
    }};
    let mut budget = ImportProgress { removed_kept_out,grant:Some(grant),limit: dmax, review_offset: reprocess.then_some(0), exclusions: st.exclude_roots.clone(), requested_exclusions: excl_r, ..Default::default() };
    let no_prior_policy = match state_dir().join("import.json").try_exists() {
        Ok(false) => true,
        Ok(true) => read_import_state().is_ok_and(|p| p.is_exclusion_only()),
        Err(_) => false,
    };
    budget.explicit_model=dist && !night && !intra && !st.consent && st.at.is_empty() && no_prior_policy;
    if !exp_f.is_empty() {
        let mode = if local_o { DistillMode::Off } else { session_reflect_mode(dist || st.allows_model()) };
        if !local_o && cli_o.is_none() && !saved_cli.is_empty() { cli_o = Some(saved_cli.to_string()); }
        let a_hint = ag_flt.first().map(String::as_str);
        let (mut updated, mut skipped, mut failed, mut dist_ok, mut dist_err, mut gw_tot, mut sk_tot) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        failed+=pending_removals;
        let sync_embed = !dry && mode == DistillMode::LlmOrLocal && !crate::embed::remote_embedding_configured();
        for f in &exp_f {
            match import_single_file_unlocked(&v, f, a_hint, None, None, mode, cli_o.as_deref(), mod_o.as_deref(), dry, sync_embed, &mut budget) {
                Ok((pw, dn, df, gw, sk)) => {
                    if pw > 0 || dn || gw + sk > 0 { updated += 1; } else if !df { skipped += 1; }
                    dist_ok += usize::from(dn); dist_err += usize::from(df); gw_tot += gw; sk_tot += sk;
                }
                Err(r) => { failed += 1; eprintln!("import {}: {r}", f.display()); }
            }
        }
        *summary = serde_json::json!({"import": if dry { "dry-run" } else if failed + dist_err > 0 { "partial" } else { "done" },
            "files": exp_f.len(), "updated": updated, "skipped": skipped, "failed_sessions": failed,
            "distilled": dist_ok, "distill_failed": dist_err, "guardrails": gw_tot, "skills": sk_tot,
            "prior_received":budget.prior_received,"prior_unknown":budget.prior_unknown,"preserved_incomplete":budget.preserved,
            "estimated_sessions": budget.sessions, "chars": budget.chars, "chars_basis": "transcript_only"});
        return i32::from(failed + dist_err > 0);
    }
    let today = Local::now().date_naive();
    let (from_d, thru_d) = if yest { let y = today - chrono::Duration::days(1); (y, y) } else if all_h { (NaiveDate::from_ymd_opt(1970, 1, 1).unwrap(), today) } else { (today - chrono::Duration::days((days - 1).max(0)), today) };
    emit_progress("scanning transcripts...");
    let permitted=|agent:&str| {
        let selected=ag_flt.is_empty() || ag_flt.iter().any(|s|s==agent);
        let automatic=st.consent || night || intra || keep_existing;
        selected && (!automatic || st.includes(agent))
    };
    let mut channels:BTreeMap<String,ChannelReport>=CHANNELS.iter().filter(|k|permitted(k))
        .map(|s|(s.to_string(),ChannelReport::default())).collect();
    let cands:Vec<_>=discover_all_transcript_files().into_iter().filter(|(k,_)|permitted(k)).collect();
    let mut inputs:HashMap<(String,String),Vec<String>>=HashMap::new();
    let mut raw_s=Vec::new();
    let mut fail_s=pending_removals;
    let mut sources_by_session:HashMap<(String,String),Vec<admission::Source>>=HashMap::new();
    let stamps:Vec<_>=cands.iter().map(|(agent,path)|if dist && !dry && !enqueue && privacy::blocked_source(agent,path)==Ok(false) {
        Some(admission::Source::capture(path))
    } else {None}).collect();
    let parsed:Vec<_>=cands.par_iter().map(|(k,p)| read_source(k,p,ActionFormat::Current)).collect();
    for (((agent,path),result),stamp) in cands.iter().zip(parsed).zip(stamps) {
        let report=channels.entry(agent.to_string()).or_default();
        report.files+=1;
        match result {
            Err(e)=>{ report.unreadable+=1; fail_s+=1; eprintln!("cannot read {agent} history: {e}"); }
            Ok(rows)=>{
                if rows.is_empty() { report.no_eligible_session+=1; }
                report.parsed+=rows.len();
                for row in rows {
                    if let Some(stamp)=&stamp {
                        match stamp {
                            Ok(stamp)=>sources_by_session.entry((row.agent.clone(),row.session_id.clone())).or_default().push(stamp.clone()),
                            Err(e)=>{fail_s+=1; eprintln!("unverified source: {e}"); continue;}
                        }
                    }
                    if enqueue {inputs.entry((row.agent.clone(),row.session_id.clone())).or_default().push(queue::source_id(path));}
                    raw_s.push(row);
                }
            }
        }
    }
    emit_progress(&format!("scanned {} transcript files, parsed {} sessions", cands.len(), raw_s.len()));
    let (folder, en) = (zones::path(&v, FOLDER_DEFAULT), zones::lang(&v) == "en");
    let existing = index_existing_imported_pages(&folder);
    let mut opted_out=HashMap::new();
    for s in raw_s.iter().filter(|s|s.marker.blocked()){
        let m=opted_out.entry((s.agent.clone(),s.session_id.clone())).or_insert(CaptureMark::None);
        *m=(*m).max(s.marker);
    }
    let mut merged: BTreeMap<(String, String, NaiveDate), (RawSession, Vec<RawTurn>)> = BTreeMap::new();
    for sess in raw_s {
        let ex_i=opted_out.get(&(sess.agent.clone(),sess.session_id.clone())).copied().unwrap_or_default();
        let stats=channels.entry(sess.agent.clone()).or_default();
        if !ex_i.blocked() && is_excluded_eval_session(&sess) {
            stats.excluded+=1;
            if matches_exclusion(&sess.cwd,&budget.exclusions) {budget.kept_out+=1;}
            continue;
        }
        match skip_session(&v, &sess, ex_i, &mut budget, dry) {
            Ok(true) => {stats.excluded+=1;continue;}
            Ok(false) => {}
            Err(e) => { fail_s += 1; eprintln!("session exclusion check failed: {e}"); continue; }
        }
        let cutoff = match st.since_for(&sess.agent) { Ok(at)=>at, Err(e)=>{eprintln!("{e}");return 1;} };
        let mut by_d: BTreeMap<NaiveDate, Vec<RawTurn>> = BTreeMap::new();
        for t in &sess.turns {
            if !t.eligible() {continue;}
            if cutoff.is_some_and(|at| !DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt|dt>=at)) {continue;}
            if t.day >= from_d && t.day <= thru_d { by_d.entry(t.day).or_default().push(t.clone()); }
        }
        if cutoff.is_none() && matches!(sess.agent.as_str(),"codex"|"antigravity"){
            if let Err(e)=retain_recorded(&sess,&sess.turns,&existing,&mut by_d,|d|d>=from_d&&d<=thru_d){
                fail_s+=1;eprintln!("cannot verify archived roles: {e}");continue;
            }
        }
        for (day, dt) in by_d {
            if dt.is_empty() { continue; }
            let k = (sess.agent.clone(), sess.session_id.clone(), day);
            merged.entry(k).and_modify(|(es, et)| {
                if es.cwd.is_empty() && !sess.cwd.is_empty() { es.cwd = sess.cwd.clone(); }
                if es.custom_title.is_empty() && !sess.custom_title.is_empty() { es.custom_title = sess.custom_title.clone(); }
                et.extend(dt.iter().cloned());
            }).or_insert_with(|| (sess.clone(), dt));
        }
    }
    let mut mslices = Vec::new();
    for ((_, _, day), (sess, all_t)) in merged {
        let dt=normalize_turns(&sess.agent,all_t);
        if !dt.is_empty() { mslices.push((sess, day, dt)); }
    }
    mslices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.len().cmp(&a.2.len())).then_with(|| a.0.session_id.cmp(&b.0.session_id)));
    let (mut seen_tk, mut deduped): (HashMap<_, HashSet<String>>, _) = (HashMap::new(), Vec::new());
    for (sess, day, dt) in mslices {
        if matches!(sess.agent.as_str(), "codex" | "cursor" | "opencode" | "gemini-cli") { deduped.push((sess, day, dt)); continue; }
        let ss = seen_tk.entry((sess.agent.clone(), sess.cwd.clone(), day, turn_identity(&dt[0]))).or_default();
        let ut: Vec<_> = dt.into_iter().filter(|t| ss.insert(turn_identity(t))).collect();
        if !ut.is_empty() { deduped.push((sess, day, ut)); }
    }
    let (mut pw_tot, mut turns_tot, mut dist_ok, mut dist_err, mut guard_c) = (0, 0, 0, 0, 0);
    let mut jobs=Vec::new();
    let mut skills=0usize;
    let mut ag_cnt: BTreeMap<String, usize> = BTreeMap::new();
    let plan_distill = dist || (dry && !night && !intra && !local_o);
    budget.planning = plan_distill;
    let needs_d: Vec<bool> = deduped.iter().map(|(s, d, dt)| plan_distill && !st.local_only(&s.agent) && slice_needs_distill(s, *d, dt, &existing, reprocess)).collect();
    let pend = needs_d.iter().filter(|&&b| b).count().min(dmax);
    emit_progress(&format!("importing {} sessions (pending distill: {pend})", deduped.len()));
    for (idx, (sess, day, dt)) in deduped.iter().enumerate() {
        turns_tot += dt.iter().filter(|t|t.eligible()).count(); *ag_cnt.entry(sess.agent.clone()).or_insert(0) += 1;
        let stats=channels.entry(sess.agent.clone()).or_default();
        stats.days+=1;
        let (before,done)=(budget.eligible,budget.completed);
        budget.sources=sources_by_session.get(&(sess.agent.clone(),sess.session_id.clone())).cloned().unwrap_or_default();
        let allow_d = !enqueue && !budget.unknown && !budget.deferred && budget.sessions < dmax && needs_d[idx];
        if allow_d && !dry { let d_att = budget.sessions + 1; emit_progress(&format!("distilling {d_att}/{pend} ({} {day})...", sess.agent)); }
        match write_session_day_pages(&v, &folder, en, sess, *day, dt, &existing, if allow_d { DistillMode::LlmOnly } else { DistillMode::Off }, cli_o.as_deref(), mod_o.as_deref(), dry, &mut budget) {
            Ok((pw, dok, derr, gw, sk)) => {
                stats.pages+=pw; skills+=sk;
                if derr {stats.failed+=1;}
                if needs_d[idx] && budget.eligible>before {
                    stats.eligible+=1;
                    if budget.completed>done {
                        stats.completed+=1;
                        if !dok {stats.empty+=1;}
                    } else {
                        stats.pending+=1;
                        if enqueue {
                            let paths=inputs.get(&(sess.agent.clone(),sess.session_id.clone())).cloned().unwrap_or_default();
                            let eligible:Vec<_>=dt.iter().filter(|t|t.eligible()).cloned().collect();
                            jobs.push(queue::Job::new(sess,*day,&eligible,paths,reprocess));
                            budget.chars+=eligible.iter().map(|t|t.ask.chars().count()+t.answer.chars().count()).sum::<usize>();
                        }
                    }
                }
                pw_tot += pw; guard_c += gw;
                if dok { dist_ok += 1; }
                if derr { dist_err += 1; }
            }
            Err(r) => { stats.failed+=1; eprintln!("import {} {}: {r}", sess.agent, sess.session_id); fail_s += 1; }
        }
    }
    let pending:usize=channels.values().map(|r|r.pending).sum();
    if enqueue && !dry && fail_s+dist_err==0 {
        let _publish=match acquire_named_lock("import"){Ok(g)=>g,Err(e)=>{eprintln!("cannot lock schedule: {e}");return 1;}};
        if read_import_state().as_ref()!=Ok(&previous){eprintln!("authorization changed while building queue");return 1;}
        if let Err(e)=queue::publish(&v,&st,dmax,jobs).and_then(|()|save_import_state(&st)) {
            eprintln!("cannot publish history queue: {e}");return 1;
        }
    }
    let outcome=if dry {"dry-run"} else if fail_s+dist_err>0 {"partial"} else if enqueue && pending>0 {"queued"}
        else if dist && pending>0 {"limited"} else {"done"};
    *summary=serde_json::json!({"import":outcome,"from":from_d.to_string(),"through":thru_d.to_string(),
        "sessions":deduped.len(),"pages":pw_tot,"preserved_incomplete":budget.preserved,"failed_sessions":fail_s,
        "turns":turns_tot,"agents":ag_cnt,"channels":channels,"kept_out":budget.kept_out,"removed_kept_out":budget.removed_kept_out,"distilled":dist_ok,"distill_failed":dist_err,
        "request_ms":budget.request_ms,"requests":budget.requests,"publish_ms":budget.publish_ms,
        "pending":pending,"completed":budget.completed,"prior_unknown":budget.prior_unknown,"prior_received":budget.prior_received,
        "guardrails":guard_c,"skills":skills,"conflicts":budget.conflicts,
        "reprocess":reprocess,"new_items":budget.new_items,"review_candidates":budget.candidates,
        "rejected_items":budget.rejected_items,"rejected_actions":budget.rejected_actions,
        "estimated_sessions":if enqueue {pending} else {budget.sessions},"chars":budget.chars,"chars_basis":"transcript_only"});
    if (night || intra) && !budget.deferred && !budget.unknown && !local_o && !st.queue_id.is_empty() && st.allows_model() {
        let mut result=Value::Null;
        let rc=queue::command(&v,"--resume",dry,cli_o.as_deref(),&mut result);
        if rc!=0 {
            summary["current_import"]=Value::String(outcome.into());
            summary["import"]=Value::String("partial".into());
        }
        summary["history_queue"]=result;
        if rc!=0 { return rc; }
    }
    i32::from(fail_s+dist_err != 0)

}

pub fn cli_import_claude_mem(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    import_claude_mem_report(vault_opt, args, |row| println!("{row}"))
}

pub(crate) fn import_claude_mem_report(vault_opt: Option<&Path>, args: &[String], emit: impl FnOnce(Value)) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut db_p = env::var("LMEMORY_CLAUDE_MEM_DB").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home_dir().join(".claude-mem/claude-mem.db"));
    let (mut dry, mut cons, mut rev, mut night, mut i) = (false, false, false, false, 0);
    while i < args.len() {
        match args[i].as_str() { "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; } "--db" if i + 1 < args.len() => { db_p = expand_tilde(&args[i + 1]); i += 2; } "--dry-run" => { dry = true; i += 1; } "--consent" => { cons = true; i += 1; } "--revoke" => { rev = true; i += 1; } "--nightly" => { night = true; i += 1; } _ => i += 1 }
    }
    let st_p = state_dir().join("import-claude-mem.json");
    let _lock = if dry { None } else {
        match acquire_named_lock("import-claude-mem") {
            Ok(g) => Some(g),
            Err(e) => { eprintln!("cannot lock claude-mem import: {e}"); return 1; }
        }
    };
    if !dry && (rev || cons) {
        let consent = serde_json::json!({"consent": !rev});
        if let Err(e) = write_verified(&st_p, consent.to_string().as_bytes()) {
            eprintln!("claude-mem consent update failed: {e}"); return 1;
        }
    }
    if rev {
        emit(serde_json::json!({"claude_mem": if dry { "dry-run" } else { "revoked" }})); return 0;
    }
    if night && (!fs::read_to_string(&st_p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).is_some_and(|v| v["consent"].as_bool() == Some(true)) || !db_p.is_file()) {
        emit(serde_json::json!({"claude_mem": "off"})); return 0;
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { return 2; };
    if !db_p.is_file() { emit(serde_json::json!({"claude_mem": "missing", "db": db_p.display().to_string()})); return 0; }
    let read = || -> rusqlite::Result<BTreeMap<String, Vec<String>>> {
        let con = Connection::open_with_flags(&db_p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut st = con.prepare("SELECT project, coalesce(title,''), coalesce(narrative,''), created_at FROM observations WHERE type IN ('decision','change','feature','bugfix','refactor') ORDER BY id DESC LIMIT 120")?;
        let mut by_p: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
        for row in rows {
            let (proj, title, narr, at) = row?;
            let p = if proj.trim().is_empty() { "general".into() } else { safe_title_slug(&proj, 32) };
            by_p.entry(p).or_default().push(format!("- ({}) **{}**: {}", at.chars().take(10).collect::<String>(), redact(&title), clean_trunc(&narr, 240)));
        }
        Ok(by_p)
    };
    let by_p = match read() { Ok(rows) => rows, Err(e) => { eprintln!("claude-mem read failed: {e}"); return 1; } };
    let count: usize = by_p.values().map(Vec::len).sum();
    if !dry {
        let out_d = zones::path(&v, "02 经验与方法/从 claude-mem 导入");
        for (proj, bullets) in &by_p {
            let path = out_d.join(format!("{proj} 的决定（claude-mem）.md"));
            match fs::read_to_string(&path) {
                Ok(raw) if split_frontmatter(&raw).0.get("source").is_some_and(|s| s == "lmemory-claude-mem") => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => { eprintln!("cannot safely update {}", path.display()); return 1; }
            }
            let body = format!("---\ntitle: \"{proj} 的决定（claude-mem）\"\ntype: method\nstatus: candidate\nsource: lmemory-claude-mem\n---\n\n# {proj} 的决定（claude-mem）\n\n{}\n", bullets.join("\n"));
            if let Err(e) = write_verified(&path, body.as_bytes()) { eprintln!("claude-mem write failed: {e}"); return 1; }
        }
    }
    emit(serde_json::json!({"claude_mem": if dry { "dry-run" } else { "done" }, "observations": count, "projects":by_p.len()})); 0
}

pub fn cli_pi_backfill(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut merged = vec!["--agents".to_string(), "pi".into()];
    if !args.iter().any(|a| matches!(a.as_str(), "--days" | "--yesterday" | "--all" | "--all-history")) { merged.push("--all".into()); }
    merged.extend(args.iter().cloned());
    cli_import(vault_opt, &merged)
}

#[cfg(test)]
pub(crate) fn force_init_regexes() { for re in [&*NO_CAPTURE_RE, &*UNSAFE_FNAME_RE, &*CURSOR_QUERY_RE, &*EXT_TOOL_CALL_RE, &*EXEC_JS_CMD_RE, &*JS_GET_APP_RE, &*URL_RE, &*EGO_OP_RE, &*EGO_LABEL_RE] { let _ = re.as_str(); } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_pi_transcript_v3_tree_and_filters() {
        let dir = env::temp_dir().join(format!("lmemory-pi-test-{}", std::process::id()));
        let proj = dir.join("--Users-libo-projects-demo--");
        let _ = fs::remove_dir_all(&dir); fs::create_dir_all(&proj).unwrap();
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
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let sess = read_pi_transcript(&fpath,ActionFormat::Current).expect("should parse pi session");
        assert_eq!((sess.agent.as_str(), sess.session_id.as_str(), sess.cwd.as_str(), sess.turns.len()), ("pi", sid, "/work/demo", 1));
        assert_eq!((sess.turns[0].ask.as_str(), sess.turns[0].answer.as_str()), ("第一步怎么做", "这是最终回答"));

        let tmp_f = proj.join("tmp_eval.jsonl");
        let tmp_rows = [
            serde_json::json!({"type":"session","version":3,"id":"019fd764-d007-7f55-ab9f-a7c6a21febb9","timestamp":"2026-08-06T14:05:36.135Z","cwd":"/var/folders/xx/T/openbot-profile-123"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-06T14:06:00.000Z","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-06T14:06:10.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}),
        ];
        fs::write(&tmp_f, tmp_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        assert!(read_pi_transcript(&tmp_f,ActionFormat::Current).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn automated_questions_end_a_turn_before_filtering() {
        let mut nocap = false;
        let (asks, boundary) = import_questions(&["<USER_REQUEST>【Matrix】session title\nWrite a short title for a chat session.</USER_REQUEST>"], &mut nocap);
        assert!(boundary && asks.is_empty() && !nocap);
        let (asks, boundary) = import_questions(&["【Matrix】session title\nWrite a short title for a chat session. #nocapture"], &mut nocap);
        assert!(nocap && boundary && asks.is_empty());
    }

    #[test]
    fn test_antigravity_single_turn_eval_filtered() {
        let dir = env::temp_dir().join(format!("lmemory-agy-eval-{}", std::process::id()));
        let logs = dir.join("11111111-2222-3333-4444-555555555555/.system_generated/logs");
        let _ = fs::remove_dir_all(&dir); fs::create_dir_all(&logs).unwrap();
        let f = logs.join("transcript_full.jsonl");
        let rows = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-11-30T10:00:00Z","content":"你是客观严谨的评测裁判，请打分"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"OK"}),
        ];
        fs::write(&f, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        assert!(read_antigravity_transcript(&f).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_cli_import_all_history_pi_and_agents_filter() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-import-all-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (pi_proj, vault, state) = (base.join("pi-sessions/--Users-libo-projects-demo--"), base.join("vault"), base.join("state"));
        fs::create_dir_all(&pi_proj).unwrap(); fs::create_dir_all(&vault).unwrap(); fs::create_dir_all(&state).unwrap();
        let fpath = pi_proj.join("old.jsonl");
        let rows = [
            serde_json::json!({"type":"session","version":3,"id":"019fd764-d007-7f55-ab9f-a7c6a21febb1","timestamp":"2026-08-01T10:00:00.000Z","cwd":"/work/demo"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-01T10:01:00.000Z","message":{"role":"user","content":[{"type":"text","text":"历史问题 A"}]}}),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-01T10:01:05.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"历史回答 A"}]}}),
        ];
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        for (k, val) in [("LMEMORY_PI_SESSIONS", base.join("pi-sessions").to_string_lossy().into_owned()), ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CLAUDE_PROJECTS", base.join("empty-claude").to_string_lossy().into_owned()), ("LMEMORY_CODEX_SESSIONS", base.join("empty-codex").to_string_lossy().into_owned()),
            ("LMEMORY_CURSOR_PROJECTS", base.join("empty-cursor").to_string_lossy().into_owned()), ("LMEMORY_ANTIGRAVITY_BRAIN", String::new())] {
            _env.set(k, val);
        }
        assert_eq!(cli_import(Some(&vault), &["--all".into(), "--agents".into(), "pi".into(), "--local".into()]), 0);
        let written: Vec<_> = fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(written.len(), 1); assert!(written[0].starts_with("2026-08-01｜"));
        let _ = fs::remove_dir_all(&base);
    }

    fn spawn_stub_openai(replies: Vec<(u16, String)>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::thread::JoinHandle<()>) {
        let (url, hits, _reqs, handle) = spawn_stub_openai_with_log(replies);
        (url, hits, handle)
    }

    fn spawn_stub_openai_with_log(replies: Vec<(u16, String)>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>, std::sync::Arc<std::sync::Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};
        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let reqs_c = Arc::clone(&reqs);
        let total = replies.len().max(1);
        let handle = std::thread::spawn(move || {
            for idx in 0..total {
                let Ok(mut req) = srv.recv() else { break; };
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                reqs_c.lock().unwrap().push(body);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let (code, content) = replies.get(idx).cloned().unwrap_or((500, "unexpected extra call".into()));
                let resp = if code == 200 {
                    serde_json::json!({"choices":[{"message":{"content": content}}]}).to_string()
                } else {
                    content
                };
                let r = tiny_http::Response::from_string(resp)
                    .with_status_code(code)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
                let _ = req.respond(r);
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), hits, reqs, handle)
    }

    fn setup_stub_env(e: &mut crate::tests::TestEnvGuard, base: &Path, state: &Path, cache: &Path, api_url: String) {
        let empty_keys = base.join("empty.env");
        fs::write(&empty_keys, "").unwrap();
        for &(k, _, _, _) in crate::llm::CHAT_SPECS {
            e.remove(k);
        }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_SKILL_SYNC_DIRS"] {
            e.remove(k);
        }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("LMEMORY_API_MAX", "30".into()),
            ("OPENAI_BASE_URL", api_url),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_NO_QUERY_LOG", "1".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            e.set(k, v);
        }
        save_import_state(&ImportState { consent: true, distill: true, ..Default::default() }).unwrap();
    }

    #[test]
    fn post_session_llm_reflection_scopes_idempotency_and_recall() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-reflect-llm-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"));
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(vault.join("90 系统文件/Agent记忆")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&sess_dir).unwrap();
        fs::write(vault.join("90 系统文件/Agent记忆/纠错与取代记录.md"), "---\ntitle: 纠错与取代记录\nstatus: active\n---\n\n# 纠错与取代记录\n").unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        fs::write(
            vault.join(format!("05 时间日志/会话摘录/{today}｜纠正候选.md")),
            format!("---\ntitle: \"{today} 纠正候选\"\ntype: correction-candidates\nstatus: provisional\ndate: {today}\n---\n\n- （10:00）改错了！修改 ProjectA 路由时不要删除 fallback 分支，先跑单测 — 项目 ProjectA，会话 `codex:11111111`，命中「改错了」，待下次蒸馏判定\n"),
        ).unwrap();

        let ts1 = format!("{today}T02:00:00Z");
        let ts2 = format!("{today}T02:01:00Z");
        let ts3 = format!("{today}T02:02:00Z");
        let codex_file = sess_dir.join("rollout-projecta.jsonl");
        let rows_pa = [
            serde_json::json!({"type":"session_meta","payload":{"id":"11111111-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/ProjectA"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"把 ProjectA 的路由回退修一下"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"我直接删掉了 fallback 分支。"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"改错了！修改 ProjectA 路由时不要删除 fallback 分支，先跑路由单测再交付"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"好的，我已恢复 fallback 分支。"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts3,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"另外给你一个更好的工程建议：以后任意项目改完核心模块后统一先跑定向回归再回答"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts3,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"收到，以后会先跑定向回归再汇报。"}]}}),
        ];
        fs::write(&codex_file, rows_pa.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let chat_file = sess_dir.join("rollout-chitchat.jsonl");
        let raw_secret = "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop";
        let rows_chat = [
            serde_json::json!({"type":"session_meta","payload":{"id":"22222222-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/ProjectA"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"早上好，今天天气怎么样"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"早上好，今天适合推进开发！"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"谢谢，喝杯咖啡开工"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("好的，随时叫我。{raw_secret}")}]}}),
        ];
        fs::write(&chat_file, rows_chat.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let reply_pa = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "project", "entity": "projecta_router", "slot": "fallback_rule", "value": "修改 ProjectA 路由时不要删除 fallback 分支，并先跑路由单测再交付", "old_value": "直接删除了 fallback 分支", "when": "修改 ProjectA 路由回退", "category": "wrong_edit", "ts": "10:01"},
                {"kind": "guardrail", "scope": "global", "entity": "verification", "slot": "targeted_regression", "value": "改完核心模块后统一先跑定向回归测试再向用户汇报", "old_value": "修改后未跑定向回归就直接汇报完成", "when": "所有项目核心代码修改交付前", "category": "better_practice", "ts": "10:02"},
                {"kind": "decision", "scope": "project", "entity": "projecta", "slot": "route_fallback", "value": "保留 fallback 分支", "old_value": "", "ts": "10:01"}
            ]
        }).to_string();
        let reply_chat = r#"{"items":[]}"#.to_string();
        let (api_url, hits, requests, _srv) = spawn_stub_openai_with_log(vec![(200, reply_pa), (200, reply_chat)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        _env.set("LMEMORY_REDACT", "0");

        let local_vault = base.join("local-vault");
        fs::create_dir(&local_vault).unwrap();
        save_import_state(&ImportState { consent: true, ..Default::default() }).unwrap();
        let (pages, _, _, failed) = import_single_file_reflect(&local_vault, &codex_file, Some("codex"), None, None).unwrap();
        assert!(pages > 0 && !failed);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "capture consent is not model consent");
        let explicit_vault = base.join("explicit-vault");
        fs::create_dir(&explicit_vault).unwrap();
        assert_eq!(cli_import(Some(&explicit_vault), &["--file".into(), codex_file.to_string_lossy().into_owned()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "explicit file import without --distill stays local");
        assert_eq!(crate::ops::cli_guardrails(Some(&local_vault), &["extract".into(), "--all".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "manual rule extraction also defaults to local");
        assert_eq!(cli_import(Some(&explicit_vault), &["--file".into(), codex_file.to_string_lossy().into_owned(), "--consent".into(), "--distill".into(), "--dry-run".into()]), 0);
        assert!(!load_import_state().allows_model(), "preview cannot enable future model calls");
        save_import_state(&ImportState { consent: true, distill: true, ..Default::default() }).unwrap();
        let excerpt = fs::read_dir(local_vault.join("05 时间日志/会话摘录")).unwrap().next().unwrap().unwrap().path();
        let marked = fs::read_to_string(&excerpt).unwrap().replacen("---\n", "---\nsecret: true # local only\n", 1);
        fs::write(&excerpt, marked).unwrap();
        let (_, _, _, failed) = import_single_file_reflect(&local_vault, &codex_file, Some("codex"), None, None).unwrap();
        assert!(!failed);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "marked private excerpts never use model reflection");

        let (_, dist1, gw1, dist_fail1) = import_single_file_reflect(&vault, &codex_file, Some("codex"), None, None).unwrap();
        assert!(dist1 && !dist_fail1 && gw1 == 2, "expected distill + 2 guardrails, got dist={dist1} gw={gw1} fail={dist_fail1}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second invocation on identical session must NOT re-call LLM or duplicate guardrails
        let (_, dist1b, gw1b, _) = import_single_file_reflect(&vault, &codex_file, Some("codex"), None, None).unwrap();
        assert!(!dist1b && gw1b == 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Chitchat session writes 0 guardrails and is also idempotent on repeat run
        let (_, _, gw_chat, _) = import_single_file_reflect(&vault, &chat_file, Some("codex"), None, None).unwrap();
        assert_eq!(gw_chat, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let _ = import_single_file_reflect(&vault, &chat_file, Some("codex"), None, None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let requests = requests.lock().unwrap();
        assert!(requests[1].contains("OPENAI_API_KEY=<redacted>"));
        assert!(!requests[1].contains(raw_secret));
        assert!(fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten()
            .any(|entry| fs::read_to_string(entry.path()).is_ok_and(|raw| raw.contains(raw_secret))));

        let global_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/防错规则/通用")).unwrap().flatten().collect();
        let proj_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/防错规则/项目/ProjectA")).unwrap().flatten().collect();
        assert_eq!(global_files.len(), 1);
        assert_eq!(proj_files.len(), 1);
        let g_txt = fs::read_to_string(global_files[0].path()).unwrap();
        let p_txt = fs::read_to_string(proj_files[0].path()).unwrap();
        assert!(g_txt.contains("status: active") && g_txt.contains("scope: global") && g_txt.contains("better_practice"));
        assert!(p_txt.contains("status: active") && p_txt.contains("scope: project") && p_txt.contains("wrong_edit"));
        let cand_txt = fs::read_to_string(vault.join(format!("05 时间日志/会话摘录/{today}｜纠正候选.md"))).unwrap();
        assert!(cand_txt.contains("待下次蒸馏判定") && !cand_txt.contains("判定：成立"), "legacy candidates must remain unbound: {cand_txt}");

        // Scope isolation & immediate recall in subsequent SessionStart and lmemory_ask
        let st_a = crate::capture::start_text(&vault, "/Users/dev/repos/ProjectA", "default");
        let st_b = crate::capture::start_text(&vault, "/Users/dev/repos/ProjectB", "default");
        assert!(st_a.contains("不要删除 fallback 分支") && st_a.contains("定向回归"), "st_a={st_a}");
        assert!(st_b.contains("定向回归") && !st_b.contains("ProjectA 路由"), "st_b={st_b}");

        let mut rcon = crate::index::connect(&crate::index::cache_path(&vault)).unwrap();
        let ctx_a = crate::recall::RecallProjectCtx::from_arg("/Users/dev/repos/ProjectA");
        let rec_p = crate::recall::recall_with_models(&vault, &mut rcon, "修改 ProjectA 路由 fallback 时怎么避免出错", "", (4, 4), 3, true, true, ctx_a.as_ref(), false);
        assert!(rec_p.hits.first().is_some_and(|h| h.rel.contains("ProjectA") && h.how.contains("fallback")), "rec_p={:?}", rec_p.hits);
        let rec_g = crate::recall::recall(&vault, &mut rcon, "改完核心模块后有什么通用最佳实践规则", "", 4, 3, true, true);
        assert!(rec_g.hits.first().is_some_and(|h| h.rel.contains("通用") && h.how.contains("定向回归")), "rec_g={:?}", rec_g.hits);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn post_session_local_fallback_better_practice_and_idempotency() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-reflect-fb-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(2)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"));
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&sess_dir).unwrap();

        let (api_url, _hits, _srv) = spawn_stub_openai(vec![
            (200, "Sorry, I cannot output JSON here.".into()),
            (200, r#"{"error":"rate limit"}"#.into()),
            (500, "upstream down".into()),
            (500, "upstream down".into()),
        ]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);

        // Non-JSON and non-schema JSON (missing "items" array) must return Err so callers do not mark turns as reflected
        let probe_turns = [crate::extract::RawTurnRef { hm: "10:00", ask: "test", answer: "ok", actions: &[] }];
        assert!(crate::extract::reflect_from_turns_llm(&vault, "codex", "ProjFb", &probe_turns, &[], "", "", None, None,None).is_err());
        assert!(crate::extract::reflect_from_turns_llm(&vault, "codex", "ProjFb", &probe_turns, &[], "", "", None, None,None).is_err());

        // Resumed-session local fallback from start_idx = 1 sees turn 0 context without re-emitting turn 0
        let resumed_turns = [
            crate::extract::RawTurnRef { hm: "09:58", ask: "修复 ProjFb 缓存配置", answer: "直接修改了默认配置文件", actions: &[] },
            crate::extract::RawTurnRef { hm: "09:59", ask: "改错了！不要修改默认配置文件", answer: "收到", actions: &[] },
        ];
        let resumed_ext = crate::extract::extract_from_turns_local("ProjFb", &resumed_turns, 1);
        assert_eq!(resumed_ext.len(), 1);
        assert_eq!(resumed_ext[0].when, "修复 ProjFb 缓存配置");
        assert_eq!(resumed_ext[0].old_value, "直接修改了默认配置文件");

        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts = format!("{today}T03:00:00Z");
        let fpath = sess_dir.join("rollout-fallback.jsonl");
        let rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"33333333-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/ProjFb"}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"建议以后在任何项目发版前先执行 smoke_check 脚本"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"明白"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"That's wrong, don't ever edit generated protobuf files in ProjFb directly."}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed."}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"今天天气真不错，谢谢"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"不客气"}]}}),
        ];
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let (_, dist_ok, gw, dist_fail) = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert!(!dist_ok && dist_fail && gw == 2, "expected local fallback gw=2, got dist={dist_ok} gw={gw} fail={dist_fail}");
        // digest_turns must NOT advance on LLM failure
        let exc = fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten().next().unwrap().path();
        assert!(!fs::read_to_string(&exc).unwrap().contains("digest_turns:"));

        // Repeat fallback run must remain idempotent (no extra files, occurrences stays 1)
        let mut receipt=Value::Null;
        // An active but empty plan must show unresolved live captures outside its initial jobs.
        _env.set("LMEMORY_PI_SESSIONS", &cache);
        let args=["--all","--agents","pi,codex","--consent","--distill","--queue"].map(String::from);
        _env.set("LMEMORY_CODEX_SESSIONS", &cache);
        assert_eq!(import_sessions(Some(&vault), &args, &mut receipt),0);
        assert_eq!(receipt["pending"],0);
        assert_eq!(import_sessions(Some(&vault), &["--queue-status".into()], &mut receipt),0);
        assert_eq!(receipt["unknown"],1);
        let (_, model, _, blocked) = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert!(!model && blocked);
        let proj_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/防错规则/项目/ProjFb")).unwrap().flatten().collect();
        let global_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/防错规则/通用")).map(|rd| rd.flatten().collect()).unwrap_or_default();
        assert_eq!(proj_files.len() + global_files.len(), 2);
        for e in proj_files.into_iter().chain(global_files) {
            assert!(fs::read_to_string(e.path()).unwrap().contains("occurrences: 1"));
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_skill_lifecycle_create_update_merge_retire_and_host_sync_isolation() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-autoskill-life-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(3)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir, host_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"), base.join("host_skills"));
        for d in [&vault.join("05 时间日志/会话摘录"), &vault.join("02 经验与方法/技能"), &state, &cache, &sess_dir, &host_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(host_dir.join("my-manual-skill")).unwrap();
        fs::write(host_dir.join("my-manual-skill/SKILL.md"), "---\nname: my-manual-skill\n---\nmanual content\n").unwrap();
        fs::write(vault.join("02 经验与方法/技能/技能｜手工保留技能.md"), "---\ntitle: \"技能｜手工保留技能\"\ntype: lmemory-skill\nstatus: active\nskill_id: SMANUAL\nuse_when: \"manual only\"\n---\n\n# 技能｜手工保留技能\n\n## 做法\n\n1. keep me\n").unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts1 = format!("{today}T04:00:00Z");
        let ts2 = format!("{today}T04:05:00Z");
        let ts3 = format!("{today}T04:10:00Z");
        let fpath = sess_dir.join("rollout-skills.jsonl");
        let write_turns = |count: usize| {
            let mut rows = vec![serde_json::json!({"type":"session_meta","payload":{"id":"44444444-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/DemoSvc"}})];
            if count >= 1 {
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"把发布冒烟和清理旧技能的流程梳理出来"}]}}));
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已验证完整发布冒烟步骤并形成通用核对规则。"}]}}));
            }
            if count >= 2 {
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"草稿技能补充一条避坑：先切出仓库目录再跑冒烟，并转正"}]}}));
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已补充避坑并转正。"}]}}));
            }
            if count >= 3 {
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts3,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"把草稿辅助技能合并到主冒烟技能，并退役旧的临时排错技能，不要动手工技能"}]}}));
                rows.push(serde_json::json!({"type":"response_item","timestamp":ts3,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已完成合并和退役。"}]}}));
            }
            fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        };

        let reply1 = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "global", "entity": "smoke", "slot": "isolate", "value": "外网冒烟测试必须隔离 HOME 目录后再运行", "old_value": "", "when": "发布包冒烟", "category": "better_practice", "ts": "12:00"}
            ],
            "skill_actions": [
                {"action": "create", "slug": "lmemory-auto-npm-smoke", "name": "外网 npm 冒烟", "scope": "global", "use_when": "发版后验证 npm 包可安装", "steps": ["切出包含 package.json 的目录", "在隔离 HOME 临时目录执行 npx 冒烟"], "pitfalls": ["同目录触发本地包解析"], "verify_cmd": "npx --yes pkg --help", "confidence": "high"},
                {"action": "create", "slug": "lmemory-auto-draft-helper", "name": "临时排错草稿", "scope": "global", "use_when": "辅助检查打包日志", "steps": ["检查打包产物列表", "对比版本号"], "pitfalls": [], "verify_cmd": "", "confidence": "medium"}
            ]
        }).to_string();
        let reply2 = serde_json::json!({
            "items": [],
            "skill_actions": [
                {"action": "update", "skill_id": "lmemory-auto-draft-helper", "pitfalls": ["切出仓库目录后再执行"], "reason": "补充切出目录避坑", "promote": true}
            ]
        }).to_string();
        let reply3 = serde_json::json!({
            "items": [],
            "skill_actions": [
                {"action": "merge", "keep_id": "lmemory-auto-npm-smoke", "drop_ids": ["lmemory-auto-draft-helper"], "reason": "合并为一条完整冒烟流程"},
                {"action": "retire", "skill_id": "SMANUAL", "reason": "误操作尝试退役手工技能"}
            ]
        }).to_string();
        let actions = |raw:&str| serde_json::from_value::<Vec<crate::extract::SkillAction>>(
            serde_json::from_str::<Value>(raw).unwrap()["skill_actions"].clone()).unwrap();
        let (updates, merges)=(actions(&reply2), actions(&reply3));
        let (api_url, hits, reqs, _srv) = spawn_stub_openai_with_log(vec![(200, reply1), (200, reply2), (200, reply3)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "1");
        _env.set("LMEMORY_SKILL_SYNC_DIRS", host_dir.to_string_lossy().into_owned());

        write_turns(1);
        let (_, dist1, gw1, _) = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert!(dist1 && gw1 == 0, "The user did not prescribe the model's HOME rule");
        assert!(!host_dir.join("lmemory-auto-npm-smoke/SKILL.md").exists());
        assert!(!host_dir.join("lmemory-auto-global-guardrails/SKILL.md").exists());
        assert!(crate::ops::list_guardrails(&vault,"all","").is_empty());
        // Keep coverage of promotion, update, merge and host sync via their explicit management paths.
        assert_eq!(crate::ops::promote_skill(&vault,"lmemory-auto-npm-smoke").unwrap()["changed"],true);
        assert!(host_dir.join("lmemory-auto-npm-smoke/SKILL.md").is_file());
        assert!(!host_dir.join("lmemory-auto-draft-helper").exists(), "medium draft skill must NOT sync to host dir");
        assert!(host_dir.join("my-manual-skill/SKILL.md").is_file(), "manual skill must remain intact");

        write_turns(2);
        let _ = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let req2_body = reqs.lock().unwrap()[1].clone();
        assert!(req2_body.contains("lmemory-auto-npm-smoke") && req2_body.contains("lmemory-auto-draft-helper"), "prompt missing existing skills: {req2_body}");
        assert!(!host_dir.join("lmemory-auto-draft-helper").exists(), "unbound update must stay a draft");
        assert_eq!(crate::ops::apply_skill_actions(&vault,&updates,"","",None,false).updated,1);
        crate::ops::sync_auto_skills_to_hosts(&vault,None).unwrap();
        assert!(host_dir.join("lmemory-auto-draft-helper/SKILL.md").is_file(), "promoted skill should sync to host dir");
        let draft_page = fs::read_to_string(vault.join("02 经验与方法/技能/技能｜临时排错草稿.md")).unwrap();
        assert!(draft_page.contains("status: active") && draft_page.contains("version: 2") && draft_page.contains("切出仓库目录后再执行"), "draft_page={draft_page}");

        write_turns(3);
        let _ = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(host_dir.join("lmemory-auto-draft-helper/SKILL.md").is_file(), "no implicit destructive merge");
        assert_eq!(crate::ops::apply_skill_actions(&vault,&merges,"","",None,false).merged,1);
        crate::ops::sync_auto_skills_to_hosts(&vault,None).unwrap();
        assert!(host_dir.join("lmemory-auto-npm-smoke/SKILL.md").is_file());
        assert!(!host_dir.join("lmemory-auto-draft-helper").exists(), "merged/superseded skill must be deleted from host dir");
        assert!(host_dir.join("my-manual-skill/SKILL.md").is_file(), "manual host skill must NEVER be deleted");
        let manual_v = fs::read_to_string(vault.join("02 经验与方法/技能/技能｜手工保留技能.md")).unwrap();
        assert!(manual_v.contains("status: active"), "manual vault skill must NEVER be retired: {manual_v}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sop_template_filter_and_global_scope_path_hard_downgrade() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-sop-guard-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(4)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"));
        for d in [&vault.join("05 时间日志/会话摘录"), &state, &cache, &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts = format!("{today}T05:00:00Z");

        let sop_prompt = "请严格按以下防限流闭环流程执行本轮 X（Twitter）工作日白天双轨智能回复任务：启动前第一步必须运行 node /Users/dev/projects/demo-blogger/scripts/reply-guard.mjs，若 should_skip_run 为 true 则跳过本轮。所有文案必须调用 x-blogger SKILL.md 规范，严禁触碰政治、军事或未证实爆料，严禁点赞与转发。";
        let sop_file = sess_dir.join("rollout-sop.jsonl");
        let sop_rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"55555555-2222-3333-4444-555555555555","cwd":"/Users/dev/projects"}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":sop_prompt}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已完成本轮检查，should_skip_run 为 true。"}]}}),
        ];
        fs::write(&sop_file, sop_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let leak_file = sess_dir.join("rollout-leak.jsonl");
        let leak_rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"66666666-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/ProjectX"}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"禁止直接改 /Users/dev/projects/DemoRepo/src/ops.rs 的锁顺序"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"明白"}]}}),
        ];
        fs::write(&leak_file, leak_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let reply_leak = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "global", "entity": "lock", "slot": "ops_lock", "value": "禁止直接改 /Users/dev/projects/DemoRepo/src/ops.rs 的锁顺序", "old_value": "", "when": "修改 src/ops.rs 锁顺序", "category": "wrong_edit", "ts": "13:00"},
                {"kind": "guardrail", "scope": "global", "entity": "smoke", "slot": "s1", "value": "必须点开原帖通读正文与已有前排高赞评论区，绝不凭列表摘要盲回或复读热评", "old_value": "", "when": "写评论前", "category": "process_rule", "ts": "13:01"}
            ],
            "skill_actions": [
                {"action": "create", "slug": "lmemory-auto-ops-check", "name": "检查 ProjectX 构建脚本", "scope": "global", "use_when": "排查 ProjectX 的 src/ops.rs 构建失败", "steps": ["读取 src/ops.rs", "执行 cargo check"], "confidence": "high"}
            ]
        }).to_string();
        let reply_dup2 = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "global", "entity": "smoke", "slot": "s2", "value": "必须点开原帖通读正文及已有前排高赞评论区，绝不凭列表摘要盲回或复读前排热评", "old_value": "", "when": "写评论前", "category": "process_rule", "ts": "13:02"}
            ],
            "skill_actions": []
        }).to_string();
        let leak_file2 = sess_dir.join("rollout-leak2.jsonl");
        let leak_rows2 = [
            serde_json::json!({"type":"session_meta","payload":{"id":"77777777-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/ProjectX"}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"记住评论前要看正文和评论区"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"收到"}]}}),
        ];
        fs::write(&leak_file2, leak_rows2.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let (api_url, hits, _srv) = spawn_stub_openai(vec![(200, reply_leak), (200, reply_dup2)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);

        let (_, dist_sop, gw_sop, _) = import_single_file_reflect(&vault, &sop_file, Some("codex"), None, None).unwrap();
        assert!(!dist_sop && gw_sop == 0 && hits.load(Ordering::SeqCst) == 0);

        let (_, _, gw_leak, _) = import_single_file_reflect(&vault, &leak_file, Some("codex"), None, None).unwrap();
        let (_, _, gw_dup2, _) = import_single_file_reflect(&vault, &leak_file2, Some("codex"), None, None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!((gw_leak,gw_dup2),(1,1));
        let all_rules=crate::ops::list_guardrails(&vault,"all","");
        assert_eq!(all_rules.len(),2,"only the two original user statements can survive: {all_rules:?}");
        assert!(all_rules.iter().all(|r|r.occurrences==1 && !r.rule.contains("高赞")));
        assert!(all_rules.iter().any(|r|r.rule=="记住评论前要看正文和评论区"));
        assert!(all_rules.iter().any(|r|r.project=="ProjectX" && r.scope=="project" && r.rule.contains("锁顺序")));
        let skill_txt = fs::read_to_string(vault.join("02 经验与方法/技能/技能｜检查 ProjectX 构建脚本.md")).unwrap();
        assert!(skill_txt.contains("scope: project") && skill_txt.contains("project: \"ProjectX\""), "skill should downgrade to project: {skill_txt}");

        let (cname, croot) = crate::ops::resolve_proj_pair(Some("/Users/dev/projects"), None);
        assert!(cname.is_empty() && croot.is_empty(), "container dir leaked: {cname:?} {croot:?}");
        assert!(crate::extract::has_project_specific_leak("Check ~/projects/foo", "demo"));
        assert!(!crate::extract::has_project_specific_leak("Always build pipeline checks cleanly", "pi"));
        assert!(crate::extract::has_project_specific_leak("Only run pi command in pi repo", "pi"));
        let other = "/Users/dev/repos/OtherRepo";
        assert!(!crate::ops::auto_skills_context_for_prompt(&vault, other, &skill_txt).0.contains("检查 ProjectX 构建脚本"));
        let retire = crate::extract::SkillAction::Retire { skill_id: "lmemory-auto-ops-check".into(), reason: String::new() };
        assert!(crate::ops::apply_skill_actions(&vault, &[retire], "OtherRepo", other, None, false).touched.is_empty());
        assert!(!crate::extract::has_skill_project_leak("~/.pi/agent/models.json", "ProjectX"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn long_session_multi_segment_propagates_pending_skill_actions() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-long-seg-skill-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(6)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir, host_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"), base.join("host_skills"));
        for d in [&vault.join("05 时间日志/会话摘录"), &vault.join("02 经验与方法/技能"), &state, &cache, &sess_dir, &host_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts1 = format!("{today}T06:00:00Z");
        let ts2 = format!("{today}T06:10:00Z");
        let pad1 = "细节".repeat(2600);
        let pad2 = "验证".repeat(2600);
        let fpath = sess_dir.join("rollout-long-seg.jsonl");
        let rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"88888888-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/LongSvc"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text": format!("整理长对话分段发布流程：{pad1}")}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已完成初版发布步骤整理。"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text": format!("补充避坑：不要跳过校验并转正刚才那套流程：{pad2}")}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已补充避坑并转正。"}]}}),
        ];
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let reply_seg1 = serde_json::json!({
            "items": [],
            "skill_actions": [
                {"action": "create", "slug": "lmemory-auto-invalid-one-step", "name": "无效单步流程", "scope": "global", "use_when": "测试过滤", "steps": ["仅一步"]},
                {"action": "create", "slug": "lmemory-auto-long-compact-flow", "name": "长对话分段发布流程", "scope": "global", "use_when": "发布 LongSvc 版本时按标准核对清单逐步执行", "steps": ["构建 release 二进制并记录校验摘要与版本号", "运行定向回归测试并确认零告警通过"], "pitfalls": [], "verify_cmd": "cargo test --bin lmemory", "confidence": "medium"}
            ]
        }).to_string();
        let reply_seg2 = serde_json::json!({
            "items": [],
            "skill_actions": [
                {"action": "update", "skill_id": "lmemory-auto-long-compact-flow", "pitfalls": ["不要跳过发版校验步骤"], "reason": "压缩后段补充避坑并转正", "promote": true}
            ]
        }).to_string();
        let (api_url, hits, reqs, _srv) = spawn_stub_openai_with_log(vec![(200, reply_seg1), (200, reply_seg2)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "1");
        _env.set("LMEMORY_SKILL_SYNC_DIRS", host_dir.to_string_lossy().into_owned());

        let (_, dist_ok, _, dist_fail) = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert!(dist_ok && !dist_fail);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "turns > 8500 chars should split into 2 segments");
        let req2_body = reqs.lock().unwrap()[1].clone();
        assert!(req2_body.contains("[pending-in-session]") && req2_body.contains("use skill_id=\\\"lmemory-auto-long-compact-flow\\\""), "segment 2 prompt missing pending skill context: {req2_body}");
        assert!(!req2_body.contains("lmemory-auto-invalid-one-step"), "invalid 1-step create must not leak to segment 2: {req2_body}");

        let skill_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/技能")).unwrap().flatten().collect();
        assert_eq!(skill_files.len(), 1, "should keep 1 unified skill without fragmenting");
        let skill_txt = fs::read_to_string(skill_files[0].path()).unwrap();
        assert!(skill_txt.contains("status: draft") && skill_txt.contains("version: 1"), "skill_txt={skill_txt}");
        assert!(skill_txt.contains("构建 release 二进制") && !skill_txt.contains("不要跳过发版校验步骤"), "skill_txt={skill_txt}");
        assert!(skill_txt.contains("scope: project"));
        assert!(!host_dir.join("lmemory-auto-long-compact-flow").exists());

        // Verify empty slug with Chinese-only name normalizes deterministically across segments
        let mut zh_act = crate::extract::SkillAction::Create {
            slug: String::new(), name: "纯中文发布检查".into(), scope: "project".into(),
            use_when: "发版前核对".into(), steps: vec!["第一步".into(), "第二步".into()],
            pitfalls: Vec::new(), verify_cmd: String::new(), confidence: "medium".into(),
        };
        if let crate::extract::SkillAction::Create { ref mut slug, ref name, ref use_when, .. } = zh_act {
            let fb_id = format!("S{}", &crate::config::sha256_hex(format!("{}|{}", name.trim(), use_when.trim()).as_bytes())[..4]);
            *slug = crate::ops::normalize_auto_slug(slug, name, &fb_id);
            assert!(slug.starts_with("lmemory-auto-s") && slug.len() > "lmemory-auto-".len(), "slug={slug}");
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn action_trace_extraction_sanitization_and_single_turn_heavy_ops() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-action-trace-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(11)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir, host_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"), base.join("host_skills"));
        for d in [&vault.join("05 时间日志/会话摘录"), &vault.join("02 经验与方法/技能"), &state, &cache, &sess_dir, &host_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts1 = format!("{today}T09:00:00Z");

        // 1-turn Codex session with desktop GUI (`js`), `ego-browser`, and DB config command containing a raw password
        let f_codex = sess_dir.join("rollout-single-heavy.jsonl");
        let codex_rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"99999999-1111-2222-3333-444444444444","cwd":"/Users/dev/repos/InquirySvc"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"用 DBeaver 和浏览器查一下最新状态"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"custom_tool_call","name":"mcp__codex-cu__js","input": serde_json::json!({"title":"查看 DBeaver 连接","code":"let app = await cua.getApp(\"DBeaver\"); await app.paste('Article RO');"}).to_string()}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"custom_tool_call","name":"exec","input":"const r = await tools.exec_command({cmd:\"ego-browser nodejs <<'EOF'\\nconst task = await taskSpace(\\\"查看推广\\\"); await page.goto(\\\"https://gamemp.weixin.qq.com/\\\"); await page.click('text=\\\"渠道分析\\\"',{label:\\\"查看渠道\\\"});\\nEOF\"});"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"custom_tool_call","name":"exec","input":"const r = await tools.exec_command({cmd:\"python3 update_ds.py --file ~/Library/DBeaverData/data-sources.json password=RawSecret999\"});"}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"已完成核查。"}]}}),
        ];
        fs::write(&f_codex, codex_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sess = read_codex_transcript(&f_codex).expect("should parse heavy single-turn codex");
        assert_eq!(sess.turns.len(), 1);
        assert_eq!(sess.turns[0].actions.len(), 3, "actions={:?}", sess.turns[0].actions);
        assert!(sess.turns[0].actions[0].contains("gui[DBeaver]: 查看 DBeaver 连接"));
        assert!(sess.turns[0].actions[1].contains("browser[ego-browser]:") && sess.turns[0].actions[1].contains("gamemp.weixin.qq.com") && sess.turns[0].actions[1].contains("text=\"渠道分析\""), "actions[1]={}", sess.turns[0].actions[1]);
        assert!(sess.turns[0].actions[2].contains("password=<redacted>") && !sess.turns[0].actions[2].contains("RawSecret999"));
        assert!(summarize_tool_action("exec", r#"tools.exec_command({cmd:"rg -n foo src; git rev-parse --short HEAD"})"#,ActionFormat::Current).is_none());
        assert!(slice_needs_distill(&sess, sess.turns[0].day, &sess.turns, &HashMap::new(), false));

        // Verify Pi toolCall (on stopReason=toolUse) & Antigravity tool_calls extraction
        let f_pi = sess_dir.join("pi-tools.jsonl");
        let pi_rows = [
            serde_json::json!({"type":"session","version":3,"id":"019fd764-d007-7f55-ab9f-a7c6a21febc0","timestamp":"2026-12-07T10:00:00Z","cwd":"/work/demo"}),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-07T10:01:00Z","message":{"role":"user","content":[{"type":"text","text":"操作浏览器"}]}}),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-12-07T10:01:05Z","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"toolCall","name":"browser_navigate","arguments":{"url":"https://example.com/admin"}}]}}),
            serde_json::json!({"type":"message","id":"a2","parentId":"a1","timestamp":"2026-12-07T10:01:10Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"完成"}]}}),
        ];
        fs::write(&f_pi, pi_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let pi_sess = read_pi_transcript(&f_pi,ActionFormat::Current).expect("should parse pi tools");
        assert!(pi_sess.turns[0].actions.iter().any(|a| a.contains("browser[browser_navigate]") && a.contains("example.com/admin")));

        // Verify reflection injects Actions:, sanitizes raw password in skill output, preserves <DB_PASSWORD> and global desktop paths
        let reply = serde_json::json!({
            "items": [],
            "skill_actions": [
                {
                    "action": "create",
                    "slug": "lmemory-auto-dbeaver-desktop-guide",
                    "name": "DBeaver 配置与通道连接指南",
                    "scope": "global",
                    "use_when": "使用 DBeaver 配置连接和允许公钥获取时",
                    "steps": [
                        "打开 ~/Library/DBeaverData/data-sources.json 核对 allowPublicKeyRetrieval=true 与 password=RawSecret999",
                        "在 DBeaver 填写密码占位符 <DB_PASSWORD> 后执行只读查询"
                    ],
                    "pitfalls": ["保留 stiker_179662691956b525b1a0e417b5 类长 ID 不误杀"],
                    "verify_cmd": "lsof -nP -iTCP:13341",
                    "confidence": "high"
                }
            ]
        }).to_string();
        let (api_url, hits, reqs, _srv) = spawn_stub_openai_with_log(vec![(200, reply)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "1");
        _env.set("LMEMORY_SKILL_SYNC_DIRS", host_dir.to_string_lossy().into_owned());

        let (_, dist_ok, _, dist_fail) = import_single_file_reflect(&vault, &f_codex, Some("codex"), None, None).unwrap();
        assert!(dist_ok && !dist_fail && hits.load(Ordering::SeqCst) == 1);
        let req_body = &reqs.lock().unwrap()[0];
        assert!(req_body.contains("Actions:") && req_body.contains("gui[DBeaver]"), "Actions missing from prompt: {req_body}");
        assert!(!req_body.contains("RawSecret999"), "Raw secret leaked into LLM prompt: {req_body}");

        let sk_path = vault.join("02 经验与方法/技能/技能｜DBeaver 配置与通道连接指南.md");
        let sk_txt = fs::read_to_string(&sk_path).expect("skill should be persisted instead of false-dropped");
        assert!(sk_txt.contains("scope: global"), "desktop app path should remain global: {sk_txt}");
        assert!(sk_txt.contains("password=<redacted>") && sk_txt.contains("<DB_PASSWORD>") && !sk_txt.contains("RawSecret999"), "sk_txt={sk_txt}");
        assert!(sk_txt.contains("status: draft"));
        assert!(!host_dir.join("lmemory-auto-dbeaver-desktop-guide/SKILL.md").exists());
        crate::ops::promote_skill(&vault,"lmemory-auto-dbeaver-desktop-guide").unwrap();
        assert!(host_dir.join("lmemory-auto-dbeaver-desktop-guide/SKILL.md").is_file());

        // Session excerpt markdown must remain clean (no raw action trace dump in excerpt file)
        let excerpt_txt = fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten()
            .map(|e| fs::read_to_string(e.path()).unwrap()).collect::<Vec<_>>().join("\n");
        assert!(!excerpt_txt.contains("browser[ego-browser]"), "excerpt body should stay clean: {excerpt_txt}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn container_cwd_infers_child_project_and_session_citation_keeps_draft_skill() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-container-infer-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(31)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir, host_dir) = (
            base.join("vault"),
            base.join("state"),
            base.join("cache"),
            base.join("sessions"),
            base.join("host_skills"),
        );
        let container_str = "/Users/dev/projects";
        let child_case_str = "/Users/dev/projects/CaseLib";
        for d in [
            &vault.join("05 时间日志/会话摘录"),
            &vault.join("02 经验与方法/技能"),
            &state,
            &cache,
            &sess_dir,
            &host_dir,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        let today = Local::now().format("%Y-%m-%d").to_string();
        let ts1 = format!("{today}T07:00:00Z");
        let ts2 = format!("{today}T07:10:00Z");
        let f1 = sess_dir.join("rollout-c1.jsonl");
        let rows1 = [
            serde_json::json!({"type":"session_meta","payload":{"id":"aaaa1111-2222-3333-4444-555555555555","cwd": container_str}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text": format!("检查 {child_case_str}/scripts/init-run.ts，以后不要回写 Phoenix")}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"custom_tool_call","name":"exec","input": serde_json::json!({"cmd": format!("npx tsx {child_case_str}/scripts/init-run.ts --dry-run")}).to_string()}}),
            serde_json::json!({"type":"response_item","timestamp":ts1,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"已完成干跑检查。"}]}}),
        ];
        fs::write(&f1, rows1.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let reply1 = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "project", "entity": "phoenix", "slot": "ro", "value": "严禁回写 Phoenix 源库", "old_value": "", "when": "初始化或扫描", "category": "process_rule", "ts": "07:00"}
            ],
            "skill_actions": [
                {"action": "create", "slug": "lmemory-auto-case-init-dry-run", "name": "案例库初始化干跑检查", "scope": "project", "use_when": "执行案例库初始化前预检", "steps": ["检查 scripts/init-run.ts 参数", "执行 --dry-run 核对基线"], "pitfalls": [], "verify_cmd": "", "confidence": "medium"}
            ]
        }).to_string();
        let reply2 = serde_json::json!({"items": [], "skill_actions": []}).to_string();

        let (api_url, hits, _srv) = spawn_stub_openai(vec![(200, reply1), (200, reply2)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "1");
        _env.set("LMEMORY_SKILL_SYNC_DIRS", host_dir.to_string_lossy().into_owned());

        let (_, dist1, gw1, _) = import_single_file_reflect(&vault, &f1, Some("codex"), None, None).unwrap();
        assert!(dist1 && gw1 == 1 && hits.load(Ordering::SeqCst) == 1);

        // Must land in real child project "CaseLib", NOT "projects" or "未归类"
        assert!(!vault.join("02 经验与方法/防错规则/项目/projects").exists());
        assert!(!vault.join("02 经验与方法/防错规则/项目/未归类").exists());
        assert!(vault.join("02 经验与方法/防错规则/项目/CaseLib").is_dir());

        let sk_file = vault.join("02 经验与方法/技能/技能｜案例库初始化干跑检查.md");
        let sk_txt = fs::read_to_string(&sk_file).unwrap();
        assert!(sk_txt.contains("project: \"CaseLib\"") && sk_txt.contains("status: draft"), "sk_txt={sk_txt}");
        assert!(!host_dir.join("lmemory-auto-case-init-dry-run").exists(), "draft must not sync before adoption");

        // A citation in a second session is not proof of adoption.
        let f2 = sess_dir.join("rollout-c2.jsonl");
        let rows2 = [
            serde_json::json!({"type":"session_meta","payload":{"id":"bbbb1111-2222-3333-4444-555555555555","cwd": child_case_str}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"按之前的流程跑一下预检"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"按技能 lmemory-auto-case-init-dry-run 完成预检。"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"确认输出一致"}]}}),
            serde_json::json!({"type":"response_item","timestamp":ts2,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"已确认。"}]}}),
        ];
        fs::write(&f2, rows2.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let (_, _, _, _) = import_single_file_reflect(&vault, &f2, Some("codex"), None, None).unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let sk_after = fs::read_to_string(&sk_file).unwrap();
        assert!(sk_after.contains("status: draft"), "a mention must leave the skill in draft: {sk_after}");
        assert!(!host_dir.join("lmemory-auto-case-init-dry-run").exists());
        let visible = |root| crate::ops::skills_listing_for_project(&vault, root)
            .iter().any(|(_, name, status, _)| name == "案例库初始化干跑检查" && status == "draft");
        assert!(visible(child_case_str));
        assert!(!visible(container_str) && !visible(""));
        let slug = "lmemory-auto-case-init-dry-run";
        assert!(crate::ops::show_skill(&vault, slug, false, Some(child_case_str)).is_ok());
        for root in ["", container_str] {
            assert!(crate::ops::show_skill(&vault, slug, false, Some(root)).is_err());
            assert!(crate::ops::adopt_skill(&vault, slug, "MCP", "", Some(root)).is_err());
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_multisegment_distill_preserves_partial_progress_and_resumes_tail() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-partial-distill-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(9)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sess_dir) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("sessions"));
        for d in [&vault.join("05 时间日志/会话摘录"), &vault.join("02 经验与方法/技能"), &vault.join("90 系统文件/Agent记忆"), &state, &cache, &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(vault.join("90 系统文件/Agent记忆/纠错与取代记录.md"), "---\ntitle: 纠错与取代记录\nstatus: active\n---\n\n# 纠错与取代记录\n").unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        let fpath = sess_dir.join("rollout-multiseg.jsonl");
        let pad = "detail_step_check ".repeat(200); // ~3600 chars per turn -> 2 turns (~7200) per 8500-char segment
        let mut rows = vec![serde_json::json!({"type":"session_meta","payload":{"id":"cccc1111-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/GeoApp"}})];
        for idx in 0..6usize {
            let ts = format!("{today}T0{}:00:00Z", idx + 1);
            rows.push(serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text": format!("步骤 {} 请执行网关核查并记录配置 {}", idx + 1, pad)}]}}));
            rows.push(serde_json::json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text": format!("已完成步骤 {} 的核查确认。", idx + 1)}]}}));
        }
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let seg1_reply = serde_json::json!({
            "items": [
                {"kind": "decision", "scope": "project", "entity": "gateway", "slot": "body_limit", "value": "Nginx client_max_body_size 设为 25m", "old_value": "", "ts": "09:00"},
                {"kind": "guardrail", "scope": "project", "entity": "gateway", "slot": "check_cm", "value": "修改网关限制前必须先只读核对 nginx-release-runtime ConfigMap", "old_value": "未核对直接修改", "when": "变更上传限制", "category": "process_rule", "ts": "09:00"}
            ],
            "skill_actions": [
                {"action": "create", "slug": "lmemory-auto-geo-gateway-check", "name": "GEO 网关限制核查", "scope": "project", "use_when": "核查生产网关上传限制时", "steps": ["读取 nginx-release-runtime ConfigMap", "比对 client_max_body_size 与应用上限"], "pitfalls": [], "verify_cmd": "kubectl get cm nginx-release-runtime-config -o yaml", "confidence": "high"}
            ]
        }).to_string();
        let seg2_reply = serde_json::json!({
            "items": [
                {"kind": "decision", "scope": "project", "entity": "db", "slot": "migration", "value": "保留 083_multi_format_intake 迁移版本", "old_value": "", "ts": "09:02"}
            ],
            "skill_actions": []
        }).to_string();
        let seg3_reply = serde_json::json!({
            "items": [
                {"kind": "guardrail", "scope": "project", "entity": "deploy", "slot": "rollback", "value": "发布前必须验证回滚脚本可用", "old_value": "未验证回滚", "when": "上线前检查", "category": "missing_test", "ts": "09:05"}
            ],
            "skill_actions": []
        }).to_string();

        let (api_url, hits, _srv) = spawn_stub_openai(vec![
            (200, seg1_reply),
            (200, seg2_reply),
            (500, "upstream stream error".into()),
            (200, seg3_reply),
        ]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);

        // The exact same fixture exercises the installer -> durable queue -> hook -> resume flow.
        _env.set("LMEMORY_CODEX_SESSIONS",&sess_dir);
        let mut reply=Value::Null;
        let run=|args:&[&str], output:&mut Value| import_sessions(Some(&vault),&args.iter().map(|s|s.to_string()).collect::<Vec<_>>(),output);
        assert_eq!(run(&["--agents","codex","--all","--consent","--distill","--queue","--distill-max","1"],&mut reply),0);
        assert_eq!(reply["import"],"queued");
        assert_eq!(reply["pending"],1);
        assert_eq!(hits.load(Ordering::SeqCst),0);
        assert!(agent_allowed("codex") && !agent_allowed("pi") && !agent_allowed("opencode"));
        assert_eq!(run(&["--queue-status"],&mut reply),0);
        assert_eq!(reply["pending"],1);
        assert_eq!(run(&["--all","--consent","--distill","--dry-run"],&mut reply),0);
        assert_eq!(reply["channels"].as_object().unwrap().len(),1);
        assert_eq!(reply["channels"]["codex"]["days"],1);
        // First run: segments 1 & 2 succeed, segment 3 fails -> partial results MUST persist and dist_fail MUST stay true
        let (_, dist1, gw1, dist_fail1) = import_single_file_reflect(&vault, &fpath, Some("codex"), None, None).unwrap();
        assert!(dist1 && dist_fail1 && gw1 == 0, "partial distill must persist segment 1-2 while keeping dist_fail=true: dist={dist1} gw={gw1} fail={dist_fail1}");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let exc_path = fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten().next().unwrap().path();
        let exc_raw = fs::read_to_string(&exc_path).unwrap();
        assert!(exc_raw.contains("digest_turns: 4"), "expected digest_turns: 4 after 2 of 3 segments succeeded, got:\n{exc_raw}");
        assert!(vault.join("02 经验与方法/技能/技能｜GEO 网关限制核查.md").is_file());

        assert!(crate::ops::list_guardrails(&vault,"all","").is_empty());
        assert_eq!(run(&["--resume"],&mut reply),1);
        assert_eq!(reply["unknown"],1);
        assert_eq!(hits.load(Ordering::SeqCst),3);
        let job=reply["unresolved"][0]["job"].as_str().unwrap().to_owned();
        let rev=reply["unresolved"][0]["revision"].as_str().unwrap().to_owned();
        // Only the pre-existing local HTTP test server has confirmed it did not execute.
        assert_eq!(run(&["--confirm-unexecuted",&job,&rev],&mut reply),0);
        assert_eq!(run(&["--confirm-unexecuted",&job,&rev],&mut reply),1);
        assert_eq!(run(&["--resume"],&mut reply),0);
        assert_eq!(reply["pending"],0);
        assert_eq!(reply["channels"]["codex"]["empty"],1);
        assert_eq!(run(&["--worker"],&mut reply),0);
        assert_eq!(reply["import"],"done");
        assert!(crate::ops::list_guardrails(&vault,"all","").is_empty());
        let before_review = fs::read(&exc_path).unwrap();
        assert_eq!(run(&["--all","--distill","--consent","--queue","--dry-run"],&mut reply),0);
        assert_eq!(reply["pending"],0);
        assert_eq!(run(&["--all","--distill","--consent","--queue","--reprocess","--dry-run"],&mut reply),0);
        assert_eq!(reply["pending"],1, "explicit review includes already covered history");
        assert_eq!(run(&["--queue-status"],&mut reply),0);
        assert_eq!(reply["pending"],0, "preview cannot replace the current plan");
        assert_eq!(run(&["--all","--distill","--consent","--queue","--reprocess"],&mut reply),0);
        assert_eq!(run(&["--queue-status"],&mut reply),0);
        assert_eq!(reply["pending"],1);
        assert_eq!(fs::read(&exc_path).unwrap(),before_review,"requeue preserves prior evidence");
        assert_eq!(run(&["--revoke"],&mut reply),0);
        assert_eq!(run(&["--worker"],&mut reply),0);
        assert_eq!(reply["import"],"off");
        assert_eq!(hits.load(Ordering::SeqCst), 4, "resumed run must only call LLM for the remaining segment");
        let exc_after = fs::read_to_string(&exc_path).unwrap();
        assert!(exc_after.contains("digest_turns: 6"), "expected digest_turns: 6 after full completion, got:\n{exc_after}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_codex_child_transcript_and_live_enqueue_rejected() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-codex-child-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, sessions) = (base.join("vault"), base.join("state"), base.join("sessions"));
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(sessions.join("subagents")).unwrap();
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_CODEX_SESSIONS", sessions.to_string_lossy().into_owned());
        _env.set("LMEMORY_NO_QUERY_LOG", String::new());
        _env.set("LMEMORY_NO_CAPTURE", String::new());
        _env.set("ZEROGROK_CHILD_RUN", String::new());
        save_import_state(&ImportState { consent: true, distill: true, ..Default::default() }).unwrap();

        let parent_sid = "c7597465-0b27-430e-9e7a-0894d1e39bf7";
        let child_sid = "01a2c095-a78d-7223-a32c-f0e71de6210a";

        // 1. Subagent rollout with source.subagent.thread_spawn + parent_thread_id (mirrors real 01a2c095)
        let sub_spawn = sessions.join(format!("rollout-2026-12-29T14-56-02-{child_sid}.jsonl"));
        let sub_spawn_meta = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": child_sid,
                "session_id": parent_sid,
                "parent_thread_id": parent_sid,
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": parent_sid, "depth": 1}}},
                "originator": "mirasim",
                "cwd": "/work/demo"
            }
        });
        fs::write(&sub_spawn, format!("{sub_spawn_meta}\n")).unwrap();
        assert!(is_codex_child_transcript(&sub_spawn, parent_sid));
        assert!(is_codex_child_transcript(&sub_spawn, child_sid));

        // 2. Rollout with parent_thread_id only
        let parent_only = sessions.join("rollout-parent-only.jsonl");
        let parent_only_meta = serde_json::json!({
            "type": "session_meta",
            "payload": {"id": child_sid, "parent_thread_id": parent_sid, "source": "vscode", "cwd": "/work/demo"}
        });
        fs::write(&parent_only, format!("{parent_only_meta}\n")).unwrap();
        assert!(is_codex_child_transcript(&parent_only, child_sid));

        // 3. Rollout with payload.id != sid
        let mismatch_id = sessions.join("rollout-mismatch.jsonl");
        let mismatch_meta = serde_json::json!({
            "type": "session_meta",
            "payload": {"id": child_sid, "source": "vscode", "cwd": "/work/demo"}
        });
        fs::write(&mismatch_id, format!("{mismatch_meta}\n")).unwrap();
        assert!(is_codex_child_transcript(&mismatch_id, parent_sid));

        // 4. Path under subagents/
        let under_subagents = sessions.join("subagents").join(format!("rollout-{parent_sid}.jsonl"));
        assert!(is_codex_child_transcript(&under_subagents, parent_sid));

        // 5. Non-existent rollout file containing a different UUID than sid
        let missing_other_uuid = sessions.join(format!("rollout-2026-12-29T15-00-00-{child_sid}.jsonl"));
        assert!(!missing_other_uuid.exists());
        assert!(is_codex_child_transcript(&missing_other_uuid, parent_sid));

        // 5b. Torn/non-session_meta first line with different UUID falls through to filename UUID check
        let torn_child = sessions.join(format!("rollout-2026-12-29T15-01-00-{child_sid}.jsonl"));
        fs::write(&torn_child, "{not-valid-json\n").unwrap();
        assert!(is_codex_child_transcript(&torn_child, parent_sid));

        // 5c. Symlink carrying parent_sid is rejected to prevent masquerading a child rollout
        #[cfg(unix)]
        {
            let link = sessions.join(format!("rollout-link-{parent_sid}.jsonl"));
            std::os::unix::fs::symlink(&sub_spawn, &link).unwrap();
            assert!(is_codex_child_transcript(&link, parent_sid));
        }

        // 6. Normal main Codex rollout returns false
        let main_file = sessions.join(format!("rollout-2026-12-29T06-15-19-{parent_sid}.jsonl"));
        let main_meta = serde_json::json!({
            "type": "session_meta",
            "payload": {"id": parent_sid, "session_id": parent_sid, "source": "vscode", "originator": "mirasim", "cwd": "/work/demo"}
        });
        fs::write(&main_file, format!("{main_meta}\n")).unwrap();
        assert!(!is_codex_child_transcript(&main_file, parent_sid));

        // 7. live::enqueue() directly rejects child rollout without creating or overwriting parent .source/.json
        let parent_id_hash = crate::config::sha256_hex(format!("codex/{parent_sid}").as_bytes());
        let live_dir = crate::config::vault_state_dir(&vault).join("live");
        assert_eq!(live::enqueue(&vault, "codex", parent_sid, &sub_spawn.to_string_lossy(), "/work/demo", "prompt", "勿一律清空 failureReason").unwrap(), None);
        assert!(!live_dir.join(format!("{parent_id_hash}.source")).exists());
        assert!(!live_dir.join(format!("{parent_id_hash}.json")).exists());

        // Main session enqueue succeeds and records the main rollout path; subsequent child enqueue must not overwrite it.
        assert_eq!(live::enqueue(&vault, "codex", parent_sid, &main_file.to_string_lossy(), "/work/demo", "prompt", "主会话问题").unwrap().as_deref(), Some(parent_id_hash.as_str()));
        let src_before = fs::read_to_string(live_dir.join(format!("{parent_id_hash}.source"))).unwrap();
        let json_before = fs::read_to_string(live_dir.join(format!("{parent_id_hash}.json"))).unwrap();
        assert_eq!(live::enqueue(&vault, "codex", parent_sid, &sub_spawn.to_string_lossy(), "/work/demo", "prompt", "勿一律清空 failureReason").unwrap(), None);
        assert_eq!(fs::read_to_string(live_dir.join(format!("{parent_id_hash}.source"))).unwrap(), src_before);
        assert_eq!(fs::read_to_string(live_dir.join(format!("{parent_id_hash}.json"))).unwrap(), json_before);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_antigravity_multistage_reply_updates_excerpt_without_preserving_lock() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-agy-multistage-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, brain) = (base.join("vault"), base.join("state"), base.join("brain"));
        let sid = "b32751d7-2738-46df-9099-7db6041254fe";
        let logs = brain.join(sid).join(".system_generated/logs");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&logs).unwrap();
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_ANTIGRAVITY_BRAIN", brain.to_string_lossy().into_owned());
        _env.set("LMEMORY_NO_QUERY_LOG", String::new());
        _env.set("LMEMORY_NO_CAPTURE", String::new());
        _env.set("ZEROGROK_CHILD_RUN", String::new());
        save_import_state(&ImportState { consent: true, distill: false, ..Default::default() }).unwrap();

        let tf = logs.join("transcript_full.jsonl");
        let interim_reply = "已锁定前置指纹，正在等待两位独立只读复核者回执。";
        let final_turn1_reply = "本任务以未完成状态交接，所有本地校验已完成。";
        let turn2_reply = "已完成本机二进制替换并执行只读验收。";

        // Stage 1: Turn 1 stops at interim reply (subagent wakeup has not arrived yet)
        let stage1 = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:20:12Z","content":"<USER_REQUEST>\n核验 REQ-17 恢复行为\n</USER_REQUEST>\nCommand Working Directory: /work/Lmemory"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":interim_reply}),
        ];
        fs::write(&tf, stage1.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sess1 = read_agy(&tf, true, ActionFormat::Current).expect("stage1 session");
        let mut p1 = ImportProgress::default();
        import_parsed_session(&vault, sess1, Some("/work/Lmemory"), DistillMode::Off, None, None, false, false, &mut p1).unwrap();
        assert_eq!(p1.preserved, 0);
        let exc_path = fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().flatten().next().unwrap().path();
        let exc_v1 = fs::read_to_string(&exc_path).unwrap();
        assert!(exc_v1.contains(interim_reply));

        // Stage 2: Subagent wakes up inside Turn 1 and replaces reply with non-prefix final_turn1_reply, then Turn 2 completes
        let stage2 = [
            stage1[0].clone(),
            stage1[1].clone(),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":final_turn1_reply}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:32:36Z","content":"<USER_REQUEST>\n测试一轮实际对话并验收\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":turn2_reply}),
        ];
        fs::write(&tf, stage2.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sess2 = read_agy(&tf, true, ActionFormat::Current).expect("stage2 session");
        assert_eq!(sess2.turns[0].answer, final_turn1_reply);
        assert_eq!(sess2.turns[0].prior_answers, vec![interim_reply.to_string()]);

        // Strict evidence_intact(..., false) must reject an old excerpt matching only prior_answers
        assert!(!evidence_intact(&exc_v1, Some(&sess2.turns), false));
        // allow_append=true accepts exact same turn whose archived answer is in prior_answers
        assert!(evidence_intact(&exc_v1, Some(&sess2.turns), true));

        // Negative boundaries: tampered answer never in prior_answers, and ts/hm/ask mismatches under allow_append=true
        let mut tampered = sess2.turns.clone();
        tampered[0].prior_answers = vec!["另一段无关回复".into()];
        assert!(!evidence_intact(&exc_v1, Some(&tampered), true));

        let mut wrong_ts = sess2.turns.clone();
        wrong_ts[0].ts = "2026-12-29T06:21:12Z".into();
        assert!(!evidence_intact(&exc_v1, Some(&wrong_ts), true));

        let mut wrong_hm = sess2.turns.clone();
        wrong_hm[0].hm = "14:21".into();
        assert!(!evidence_intact(&exc_v1, Some(&wrong_hm), true));

        let mut wrong_ask = sess2.turns.clone();
        wrong_ask[0].ask = "被篡改的用户问题".into();
        assert!(!evidence_intact(&exc_v1, Some(&wrong_ask), true));

        // Legacy excerpt without turn_evidence: input_is_shorter recognizes prior_answers
        let legacy_v1 = format!(
            "---\ntitle: \"legacy\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-12-29\nturns: 1\n---\n\n## 摘录（2026-12-29 · Lmemory · antigravity · 1 轮）\n\n- **问**（{}）：{}\n  **答**：{}\n",
            sess2.turns[0].hm, sess2.turns[0].ask, interim_reply
        );
        let mut by_t: HashMap<&str, Vec<&RawTurn>> = HashMap::new();
        for t in &sess2.turns { by_t.entry(t.hm.as_str()).or_default().push(t); }
        assert!(!input_is_shorter(&legacy_v1, &by_t, sess2.turns.len()));

        // Re-importing stage 2 updates excerpt with preserved == 0 and passes strict validation
        let mut p2 = ImportProgress::default();
        import_parsed_session(&vault, sess2.clone(), Some("/work/Lmemory"), DistillMode::Off, None, None, false, false, &mut p2).unwrap();
        assert_eq!(p2.preserved, 0, "multistage reply must not trigger waiting_snapshot preserved lock");
        let exc_v2 = fs::read_to_string(&exc_path).unwrap();
        assert!(exc_v2.contains("turns: 2"), "updated excerpt:\n{exc_v2}");
        assert!(exc_v2.contains(final_turn1_reply));
        assert!(exc_v2.contains(turn2_reply));
        assert!(evidence_intact(&exc_v2, Some(&sess2.turns), false));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_antigravity_stop_settled_with_stale_prompt_hash_and_unsettled_tail() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-agy-stale-ph-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, brain) = (base.join("vault"), base.join("state"), base.join("brain"));
        let excerpts_dir = vault.join("05 时间日志/会话摘录");
        fs::create_dir_all(&excerpts_dir).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&brain).unwrap();
        let brain = fs::canonicalize(&brain).unwrap();
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_ANTIGRAVITY_BRAIN", brain.to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", String::new());
        _env.set("LMEMORY_NO_CAPTURE", String::new());
        _env.set("ZEROGROK_CHILD_RUN", String::new());
        save_import_state(&ImportState { consent: true, distill: false, ..Default::default() }).unwrap();

        let live_dir = crate::config::vault_state_dir(&vault).join("live");
        let cwd = env::current_dir().unwrap().to_string_lossy().into_owned();
        let write_tx = |sid: &str, rows: &[Value]| -> PathBuf {
            let logs = brain.join(sid).join(".system_generated/logs");
            fs::create_dir_all(&logs).unwrap();
            let tf = logs.join("transcript_full.jsonl");
            fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            tf
        };
        let read_json = |p: &Path| -> Value {
            serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
        };

        // 1. Canceled prior turn + missed prompt hook on final completed turn (185c59f1368a repro)
        let sid1 = "185c59f1-368a-4689-b30d-48afb45ff586";
        let rows1_pre = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:34:47Z","content":format!("<USER_REQUEST>\n设计方案\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"已完成初版四套方案。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:43:42Z","content":"<USER_REQUEST>\n这几样式都巨丑\n</USER_REQUEST>"}),
        ];
        let tf1 = write_tx(sid1, &rows1_pre);
        let id1 = live::enqueue(&vault, "antigravity", sid1, &tf1.to_string_lossy(), &cwd, "prompt", "这几样式都巨丑").unwrap().unwrap();
        let mut rows1_post = rows1_pre.to_vec();
        rows1_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"CANCELED","content":""}));
        rows1_post.push(serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:47:14Z","content":"<USER_REQUEST>\n审查 frontend-design-lab\n</USER_REQUEST>"}));
        rows1_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"已完成 frontend-design-lab 审查结论。"}));
        write_tx(sid1, &rows1_post);
        live::enqueue(&vault, "antigravity", sid1, &tf1.to_string_lossy(), &cwd, "stop", "").unwrap();
        assert!(read_json(&live_dir.join(format!("{id1}.source")))["stop_version"].is_string(), "hook_origin must populate stop_version to exercise final_only == true");
        live::drain(&vault, Some(&id1)).unwrap();
        assert!(!live_dir.join(format!("{id1}.json")).exists(), "stale canceled prompt_hash must settle on stop");
        let rec1 = read_json(&live_dir.join(format!("{id1}.receipt")));
        assert_eq!(rec1["status"], "indexed");
        assert_eq!(rec1["turns"], 2);
        assert!(rec1["tail"].is_null(), "unexpected tail: {rec1}");
        let exc1 = fs::read_dir(&excerpts_dir).unwrap().flatten()
            .find(|e| e.file_name().to_string_lossy().contains("185c59f1")).unwrap().path();
        let exc1_text = fs::read_to_string(exc1).unwrap();
        assert!(exc1_text.contains("已完成初版四套方案。") && exc1_text.contains("已完成 frontend-design-lab 审查结论。"));

        // 2. Completed prior turn + missed prompt hook on later completed turn (end event)
        let sid2 = "2f72feb5-f450-43c1-b575-88c0f55eca30";
        let rows2_pre = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:00:00Z","content":format!("<USER_REQUEST>\n零问\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"零答。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:01:00Z","content":"<USER_REQUEST>\n第一问\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"一答。"}),
        ];
        let tf2 = write_tx(sid2, &rows2_pre);
        let id2 = live::enqueue(&vault, "antigravity", sid2, &tf2.to_string_lossy(), &cwd, "prompt", "第一问").unwrap().unwrap();
        let mut rows2_post = rows2_pre.to_vec();
        rows2_post.push(serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T07:02:00Z","content":"<USER_REQUEST>\n第二问\n</USER_REQUEST>"}));
        rows2_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"二答。"}));
        write_tx(sid2, &rows2_post);
        live::enqueue(&vault, "antigravity", sid2, &tf2.to_string_lossy(), &cwd, "end", "").unwrap();
        live::drain(&vault, Some(&id2)).unwrap();
        assert!(!live_dir.join(format!("{id2}.json")).exists(), "stale completed prompt_hash must settle on end");
        let rec2 = read_json(&live_dir.join(format!("{id2}.receipt")));
        assert_eq!(rec2["status"], "indexed");
        assert_eq!(rec2["turns"], 3);
        assert!(rec2["tail"].is_null(), "unexpected tail: {rec2}");

        // 3. Negative: genuinely unsettled tail (bc528ec89a78 repro)
        let sid3 = "598be5a6-aa6a-48f3-92a1-402589ee5a59";
        let tf3 = write_tx(sid3, &[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:23:36Z","content":format!("<USER_REQUEST>\n首问\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"首答。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:24:47Z","content":"<USER_REQUEST>\n曲儿呢\n</USER_REQUEST>"}),
        ]);
        let id3 = live::enqueue(&vault, "antigravity", sid3, &tf3.to_string_lossy(), &cwd, "prompt", "曲儿呢").unwrap().unwrap();
        live::enqueue(&vault, "antigravity", sid3, &tf3.to_string_lossy(), &cwd, "stop", "").unwrap();
        live::drain(&vault, Some(&id3)).unwrap();
        let job3 = read_json(&live_dir.join(format!("{id3}.json")));
        assert_eq!(job3["waiting"], "snapshot");
        assert!(!job3["interrupted"].is_null());
        let rec3 = read_json(&live_dir.join(format!("{id3}.receipt")));
        assert_eq!(rec3["status"], "indexed");
        assert_eq!(rec3["turns"], 1);
        assert_eq!(rec3["tail"], "waiting_for_final");

        // 4. Negative: delayed transcript flush (newest prompt not yet on disk)
        let sid4 = "44444444-4444-4444-8444-444444444444";
        let tf4 = write_tx(sid4, &[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:00:00Z","content":format!("<USER_REQUEST>\n已落盘一问\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"一答。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:01:00Z","content":"<USER_REQUEST>\n已落盘二问\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"二答。"}),
        ]);
        let id4 = live::enqueue(&vault, "antigravity", sid4, &tf4.to_string_lossy(), &cwd, "prompt", "尚未落盘的第三问").unwrap().unwrap();
        live::enqueue(&vault, "antigravity", sid4, &tf4.to_string_lossy(), &cwd, "stop", "").unwrap();
        live::drain(&vault, Some(&id4)).unwrap();
        let job4 = read_json(&live_dir.join(format!("{id4}.json")));
        assert_eq!(job4["waiting"], "snapshot");
        let rec4 = read_json(&live_dir.join(format!("{id4}.receipt")));
        assert_eq!(rec4["tail"], "waiting_for_final");

        // 5. Negative: event == "prompt" with stale prompt_hash does NOT settle
        let sid5 = "55555555-5555-4555-8555-555555555555";
        let rows5_pre = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:10:00Z","content":format!("<USER_REQUEST>\n第一问\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"一答。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:11:00Z","content":"<USER_REQUEST>\n被取消的二问\n</USER_REQUEST>"}),
        ];
        let tf5 = write_tx(sid5, &rows5_pre);
        let id5 = live::enqueue(&vault, "antigravity", sid5, &tf5.to_string_lossy(), &cwd, "prompt", "被取消的二问").unwrap().unwrap();
        let mut rows5_post = rows5_pre.to_vec();
        rows5_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"CANCELED","content":""}));
        rows5_post.push(serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:12:00Z","content":"<USER_REQUEST>\n完成的三问\n</USER_REQUEST>"}));
        rows5_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"三答。"}));
        write_tx(sid5, &rows5_post);
        live::drain(&vault, Some(&id5)).unwrap();
        assert!(live_dir.join(format!("{id5}.json")).exists(), "prompt event with stale prompt_hash must not settle");
        let rec5 = read_json(&live_dir.join(format!("{id5}.receipt")));
        assert_eq!(rec5["tail"], "waiting_for_final");

        // 6. Negative -> Positive (P2 regression): repeated generic prompt on delayed flush
        let sid6 = "66666666-6666-4666-8666-666666666666";
        let rows6_pre = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:20:00Z","content":format!("<USER_REQUEST>\n继续\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"首轮完成。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:21:00Z","content":"<USER_REQUEST>\n做另一件事\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"二轮完成。"}),
        ];
        let tf6 = write_tx(sid6, &rows6_pre);
        let id6 = live::enqueue(&vault, "antigravity", sid6, &tf6.to_string_lossy(), &cwd, "prompt", "继续").unwrap().unwrap();
        live::enqueue(&vault, "antigravity", sid6, &tf6.to_string_lossy(), &cwd, "stop", "").unwrap();
        live::drain(&vault, Some(&id6)).unwrap();
        let job6 = read_json(&live_dir.join(format!("{id6}.json")));
        assert_eq!(job6["waiting"], "snapshot", "repeated prompt must not settle before transcript grows");
        let rec6 = read_json(&live_dir.join(format!("{id6}.receipt")));
        assert_eq!(rec6["tail"], "waiting_for_final");
        let mut rows6_post = rows6_pre.to_vec();
        rows6_post.push(serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:22:00Z","content":"<USER_REQUEST>\n继续\n</USER_REQUEST>"}));
        rows6_post.push(serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"三轮完成。"}));
        write_tx(sid6, &rows6_post);
        live::drain(&vault, Some(&id6)).unwrap();
        assert!(!live_dir.join(format!("{id6}.json")).exists(), "repeated prompt must settle once flushed");
        let rec6_done = read_json(&live_dir.join(format!("{id6}.receipt")));
        assert_eq!(rec6_done["status"], "indexed");
        assert_eq!(rec6_done["turns"], 3);
        assert!(rec6_done["tail"].is_null(), "unexpected tail: {rec6_done}");

        // 7. Legacy compatibility: queued job without prompt_stamp settles on stale prompt_hash
        let sid7 = "77777777-7777-4777-8777-777777777777";
        let tf7 = write_tx(sid7, &[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:30:00Z","content":format!("<USER_REQUEST>\n旧一问\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"旧一答。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:31:00Z","content":"<USER_REQUEST>\n旧取消二问\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"CANCELED","content":""}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T08:32:00Z","content":"<USER_REQUEST>\n旧完成三问\n</USER_REQUEST>"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"旧三答。"}),
        ]);
        let id7 = live::enqueue(&vault, "antigravity", sid7, &tf7.to_string_lossy(), &cwd, "prompt", "旧取消二问").unwrap().unwrap();
        let src7 = live_dir.join(format!("{id7}.source"));
        let mut src7_val = read_json(&src7);
        src7_val.as_object_mut().unwrap().remove("prompt_stamp");
        fs::write(&src7, serde_json::to_vec(&src7_val).unwrap()).unwrap();
        let json7 = live_dir.join(format!("{id7}.json"));
        let mut json7_val = read_json(&json7);
        json7_val.as_object_mut().unwrap().remove("prompt_stamp");
        fs::write(&json7, serde_json::to_vec(&json7_val).unwrap()).unwrap();
        live::enqueue(&vault, "antigravity", sid7, &tf7.to_string_lossy(), &cwd, "stop", "").unwrap();
        live::drain(&vault, Some(&id7)).unwrap();
        assert!(!json7.exists(), "legacy job without prompt_stamp must settle on stop");
        let rec7 = read_json(&live_dir.join(format!("{id7}.receipt")));
        assert_eq!(rec7["status"], "indexed");
        assert_eq!(rec7["turns"], 2);
        assert!(rec7["tail"].is_null(), "unexpected tail: {rec7}");

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_antigravity_unsafe_symlink_transcript_rejected_and_dropped() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-agy-unsafe-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, brain, outside) = (
            base.join("vault"),
            base.join("state"),
            base.join("brain"),
            base.join("outside"),
        );
        let excerpts_dir = vault.join("05 时间日志/会话摘录");
        for d in [&excerpts_dir, &state, &brain, &outside] {
            fs::create_dir_all(d).unwrap();
        }
        let brain = fs::canonicalize(&brain).unwrap();
        let outside = fs::canonicalize(&outside).unwrap();
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_ANTIGRAVITY_BRAIN", brain.to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", String::new());
        _env.set("LMEMORY_NO_CAPTURE", String::new());
        _env.set("ZEROGROK_CHILD_RUN", String::new());
        save_import_state(&ImportState { consent: true, distill: false, ..Default::default() }).unwrap();

        let live_dir = crate::config::vault_state_dir(&vault).join("live");
        let cwd = env::current_dir().unwrap().to_string_lossy().into_owned();
        let sample_rows = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T09:00:00Z","content":format!("<USER_REQUEST>\n越界软链测试\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
            serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"已完成测试响应。"}),
        ];
        let write_tx = |root: &Path, sid: &str| -> PathBuf {
            let logs = root.join(sid).join(".system_generated/logs");
            fs::create_dir_all(&logs).unwrap();
            let tf = logs.join("transcript_full.jsonl");
            fs::write(&tf, sample_rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            tf
        };
        let make_outside_symlink = |sid: &str| -> PathBuf {
            let real_dir = outside.join(sid);
            write_tx(&outside, sid);
            let link = brain.join(sid);
            if link.exists() || link.is_symlink() {
                if link.is_dir() && !link.is_symlink() { fs::remove_dir_all(&link).unwrap(); }
                else { fs::remove_file(&link).unwrap(); }
            }
            std::os::unix::fs::symlink(&real_dir, &link).unwrap();
            link.join(".system_generated/logs/transcript_full.jsonl")
        };
        let id_of = |sid: &str| crate::config::sha256_hex(format!("antigravity/{sid}").as_bytes());

        // 1. enqueue rejects symlink transcript escaping brain root without creating .json/.source
        let sid_enq = "aaaa1101-2222-4333-8444-555555555501";
        let link_tf = make_outside_symlink(sid_enq);
        let id_enq = id_of(sid_enq);
        assert_eq!(
            live::enqueue(&vault, "antigravity", sid_enq, &link_tf.to_string_lossy(), &cwd, "prompt", "越界软链测试").unwrap(),
            None,
            "enqueue must reject out-of-root symlink transcript"
        );
        assert!(!live_dir.join(format!("{id_enq}.json")).exists());
        assert!(!live_dir.join(format!("{id_enq}.source")).exists());

        // 2. Existing .json job whose transcript becomes an out-of-root symlink is dropped without retry
        let sid_stuck = "aaaa1102-2222-4333-8444-555555555502";
        let real_tf2 = write_tx(&brain, sid_stuck);
        let id_stuck = live::enqueue(&vault, "antigravity", sid_stuck, &real_tf2.to_string_lossy(), &cwd, "prompt", "越界软链测试").unwrap().unwrap();
        live::enqueue(&vault, "antigravity", sid_stuck, &real_tf2.to_string_lossy(), &cwd, "stop", "").unwrap();
        make_outside_symlink(sid_stuck);
        live::drain(&vault, Some(&id_stuck)).unwrap();
        assert!(!live_dir.join(format!("{id_stuck}.json")).exists(), "unsafe .json job must be dropped");
        assert!(live::status(&vault)["queue"].get("retry").is_none(), "no retry entries should remain");
        assert!(!fs::read_dir(&excerpts_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("aaaa1102")));

        // 3. Existing .reflect job whose transcript becomes an out-of-root symlink is also dropped
        let sid_ref = "aaaa1103-2222-4333-8444-555555555503";
        let real_tf3 = write_tx(&brain, sid_ref);
        let id_ref = live::enqueue(&vault, "antigravity", sid_ref, &real_tf3.to_string_lossy(), &cwd, "stop", "").unwrap().unwrap();
        let ref_path = live_dir.join(format!("{id_ref}.reflect"));
        fs::rename(live_dir.join(format!("{id_ref}.json")), &ref_path).unwrap();
        make_outside_symlink(sid_ref);
        live::drain(&vault, Some(&id_ref)).unwrap();
        assert!(!ref_path.exists(), "unsafe .reflect job must be dropped");

        // 4. Positive control: normal non-symlink transcript still enqueues and indexes normally
        let sid_ok = "aaaa1104-2222-4333-8444-555555555504";
        let tf_ok = write_tx(&brain, sid_ok);
        let id_ok = live::enqueue(&vault, "antigravity", sid_ok, &tf_ok.to_string_lossy(), &cwd, "prompt", "越界软链测试").unwrap().unwrap();
        live::enqueue(&vault, "antigravity", sid_ok, &tf_ok.to_string_lossy(), &cwd, "stop", "").unwrap();
        live::drain(&vault, Some(&id_ok)).unwrap();
        assert!(!live_dir.join(format!("{id_ok}.json")).exists());
        let rec_ok: Value = serde_json::from_str(&fs::read_to_string(live_dir.join(format!("{id_ok}.receipt"))).unwrap()).unwrap();
        assert_eq!(rec_ok["status"], "indexed");
        assert!(fs::read_dir(&excerpts_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("aaaa1104")));

        // 5. Safety guard: job with active indexing ticket must NOT be silently dropped
        let sid_idx = "aaaa1105-2222-4333-8444-555555555505";
        let real_tf5 = write_tx(&brain, sid_idx);
        let id_idx = live::enqueue(&vault, "antigravity", sid_idx, &real_tf5.to_string_lossy(), &cwd, "stop", "").unwrap().unwrap();
        let idx_path = live_dir.join(format!("{id_idx}.json"));
        let mut idx_val: Value = serde_json::from_str(&fs::read_to_string(&idx_path).unwrap()).unwrap();
        idx_val["indexing"] = serde_json::json!({"files": {}, "state": {}, "ready": false, "settled": false, "review": false});
        fs::write(&idx_path, serde_json::to_vec(&idx_val).unwrap()).unwrap();
        make_outside_symlink(sid_idx);
        assert!(live::drain(&vault, Some(&id_idx)).is_err(), "job with indexing ticket must fail instead of silent drop");
        assert!(idx_path.exists(), "job with indexing ticket must be preserved");

        // 6. Same-brain cross-session symlink (sidA -> sidB) is rejected on enqueue and dropped on drain
        let sid_cross = "aaaa1106-2222-4333-8444-555555555506";
        let cross_dir = brain.join(sid_cross);
        std::os::unix::fs::symlink(brain.join(sid_ok), &cross_dir).unwrap();
        let cross_tf = cross_dir.join(".system_generated/logs/transcript_full.jsonl");
        let id_cross = id_of(sid_cross);
        assert_eq!(
            live::enqueue(&vault, "antigravity", sid_cross, &cross_tf.to_string_lossy(), &cwd, "prompt", "跨会话软链").unwrap(),
            None,
            "enqueue must reject same-brain cross-session symlink"
        );
        let real_cross_json = live_dir.join(format!("{id_cross}.json"));
        let mut stuck_cross = idx_val.clone();
        stuck_cross["sid"] = serde_json::json!(sid_cross);
        stuck_cross["file"] = serde_json::json!(cross_tf);
        stuck_cross.as_object_mut().unwrap().remove("indexing");
        fs::write(&real_cross_json, serde_json::to_vec(&stuck_cross).unwrap()).unwrap();
        live::drain(&vault, Some(&id_cross)).unwrap();
        assert!(!real_cross_json.exists(), "same-brain cross-session symlink job must be dropped");
        assert!(!fs::read_dir(&excerpts_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("aaaa1106")));

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_read_agy_rejects_symlink_transcript_and_sibling_full_swap() {
        let base = env::temp_dir().join(format!("lmemory-read-agy-sym-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (brain, outside) = (base.join("brain"), base.join("outside"));
        fs::create_dir_all(&brain).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let brain = fs::canonicalize(&brain).unwrap();
        let outside = fs::canonicalize(&outside).unwrap();
        let cwd = env::current_dir().unwrap().to_string_lossy().into_owned();
        let mk_rows = |reply: &str| {
            [
                serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T09:00:00Z","content":format!("<USER_REQUEST>\n软链读取测试\n</USER_REQUEST>\nCommand Working Directory: {cwd}")}),
                serde_json::json!({"type":"PLANNER_RESPONSE","status":"DONE","content":reply}),
            ]
            .iter()
            .map(|r| r.to_string())
            .collect::<Vec<_>>()
            .join("\n") + "\n"
        };
        let secret = outside.join("secret.jsonl");
        fs::write(&secret, mk_rows("SECRET_OUTSIDE_TOKEN")).unwrap();

        // 1. Real transcript.jsonl + symlinked sibling transcript_full.jsonl pointing outside
        let logs1 = brain.join("bbbb1101-2222-4333-8444-555555555501/.system_generated/logs");
        fs::create_dir_all(&logs1).unwrap();
        let t1 = logs1.join("transcript.jsonl");
        fs::write(&t1, mk_rows("SHORT_SAFE_REPLY")).unwrap();
        std::os::unix::fs::symlink(&secret, logs1.join("transcript_full.jsonl")).unwrap();
        assert!(read_agy(&t1, false, ActionFormat::Current).is_none(), "must reject symlinked transcript_full.jsonl swap");

        // 2. Direct symlink transcript_full.jsonl
        let logs2 = brain.join("bbbb1102-2222-4333-8444-555555555502/.system_generated/logs");
        fs::create_dir_all(&logs2).unwrap();
        let tf2 = logs2.join("transcript_full.jsonl");
        std::os::unix::fs::symlink(&secret, &tf2).unwrap();
        assert!(read_agy(&tf2, false, ActionFormat::Current).is_none(), "must reject direct symlink transcript_full.jsonl");

        // 3. Symlinked session directory <sid>
        let out_s3 = outside.join("bbbb1103-2222-4333-8444-555555555503");
        let out_logs3 = out_s3.join(".system_generated/logs");
        fs::create_dir_all(&out_logs3).unwrap();
        fs::write(out_logs3.join("transcript_full.jsonl"), mk_rows("SECRET_DIR_TOKEN")).unwrap();
        let link_s3 = brain.join("bbbb1103-2222-4333-8444-555555555503");
        std::os::unix::fs::symlink(&out_s3, &link_s3).unwrap();
        assert!(read_agy(&link_s3.join(".system_generated/logs/transcript_full.jsonl"), false, ActionFormat::Current).is_none(), "must reject symlinked session dir");

        // 4. Positive control: regular transcript.jsonl + regular transcript_full.jsonl upgrades cleanly
        let logs4 = brain.join("bbbb1104-2222-4333-8444-555555555504/.system_generated/logs");
        fs::create_dir_all(&logs4).unwrap();
        let t4 = logs4.join("transcript.jsonl");
        fs::write(&t4, mk_rows("SHORT_V4")).unwrap();
        fs::write(logs4.join("transcript_full.jsonl"), mk_rows("FULL_OK_REPLY")).unwrap();
        let s4 = read_agy(&t4, false, ActionFormat::Current).expect("regular full upgrade must succeed");
        assert!(s4.turns.iter().any(|t| t.answer.contains("FULL_OK_REPLY")));

        // 5. Positive control: regular transcript.jsonl only (no transcript_full.jsonl), using uncanonicalized base path
        let raw_logs5 = base.join("brain/bbbb1105-2222-4333-8444-555555555505/.system_generated/logs");
        fs::create_dir_all(&raw_logs5).unwrap();
        let t5 = raw_logs5.join("transcript.jsonl");
        fs::write(&t5, mk_rows("SHORT_ONLY_OK")).unwrap();
        let s5 = read_agy(&t5, false, ActionFormat::Current).expect("regular transcript.jsonl only must succeed");
        assert!(s5.turns.iter().any(|t| t.answer.contains("SHORT_ONLY_OK")));

        // 6. FIFO transcript must fail immediately via O_NONBLOCK without hanging
        let logs6 = brain.join("bbbb1106-2222-4333-8444-555555555506/.system_generated/logs");
        fs::create_dir_all(&logs6).unwrap();
        let fifo6 = logs6.join("transcript_full.jsonl");
        let fifo_c = std::ffi::CString::new(fifo6.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert!(read_agy(&fifo6, false, ActionFormat::Current).is_none(), "FIFO transcript must return None without blocking");

        // 7. Symlinked logs and .system_generated directories are rejected
        let out_logs7 = outside.join("logs7");
        fs::create_dir_all(&out_logs7).unwrap();
        fs::write(out_logs7.join("transcript_full.jsonl"), mk_rows("SECRET_LOGS")).unwrap();
        let sg7 = brain.join("bbbb1107-2222-4333-8444-555555555507/.system_generated");
        fs::create_dir_all(&sg7).unwrap();
        std::os::unix::fs::symlink(&out_logs7, sg7.join("logs")).unwrap();
        assert!(read_agy(&sg7.join("logs/transcript_full.jsonl"), false, ActionFormat::Current).is_none(), "symlinked logs dir must be rejected");

        let out_sg8 = outside.join("sg8");
        fs::create_dir_all(out_sg8.join("logs")).unwrap();
        fs::write(out_sg8.join("logs/transcript_full.jsonl"), mk_rows("SECRET_SG")).unwrap();
        let s8 = brain.join("bbbb1108-2222-4333-8444-555555555508");
        fs::create_dir_all(&s8).unwrap();
        std::os::unix::fs::symlink(&out_sg8, s8.join(".system_generated")).unwrap();
        assert!(read_agy(&s8.join(".system_generated/logs/transcript_full.jsonl"), false, ActionFormat::Current).is_none(), "symlinked .system_generated dir must be rejected");

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_nightly_import_forwards_cli_override_to_history_queue() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-queue-cli-ov-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, sessions, pi_dir, bin_dir, empty) = (
            base.join("vault"),
            base.join("state"),
            base.join("cache"),
            base.join("sessions"),
            base.join("pi-agent"),
            base.join("bin"),
            base.join("empty"),
        );
        for d in [&vault.join("05 时间日志/会话摘录"), &state, &cache, &sessions, &pi_dir, &bin_dir, &empty] {
            fs::create_dir_all(d).unwrap();
        }
        let day = (Local::now().date_naive() - chrono::Duration::days(10)).format("%Y-%m-%d").to_string();
        let fpath = sessions.join("rollout-old.jsonl");
        let pad = "detail_step_check ".repeat(30);
        let rows = [
            serde_json::json!({"type":"session_meta","payload":{"id":"dddd1111-2222-3333-4444-555555555555","cwd":"/Users/dev/repos/QueueCliTest"}}),
            serde_json::json!({"type":"response_item","timestamp":format!("{day}T09:00:00Z"),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("请核查队列透传参数并记录结果 {pad}")}]}}),
            serde_json::json!({"type":"response_item","timestamp":format!("{day}T09:01:00Z"),"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":format!("已完成队列透传参数核查。{pad}")}]}}),
            serde_json::json!({"type":"response_item","timestamp":format!("{day}T09:02:00Z"),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"请再次确认空白裁剪行为并结束"}]}}),
            serde_json::json!({"type":"response_item","timestamp":format!("{day}T09:03:00Z"),"payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"已确认空白裁剪行为。"}]}}),
        ];
        fs::write(&fpath, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let future_ms = (chrono::Utc::now().timestamp() + 86_400) as u64 * 1000;
        fs::write(pi_dir.join("settings.json"), r#"{"defaultProvider":"openai-codex"}"#).unwrap();
        fs::write(pi_dir.join("auth.json"), format!(r#"{{"openai-codex":{{"type":"oauth","expires":{future_ms}}}}}"#)).unwrap();

        let pi_log = base.join("pi_calls.log");
        let codex_log = base.join("codex_calls.log");
        let pi_bin = bin_dir.join("pi");
        let codex_bin = bin_dir.join("codex");
        fs::write(
            &pi_bin,
            format!(
                "#!/bin/sh\ncase \"$*\" in\n  *--version*|*--help*) echo 'pi 1.0.0'; exit 0 ;;\n  *--print*) echo \"$*\" >> '{}'; echo '{{\"items\":[],\"skill_actions\":[]}}'; exit 0 ;;\nesac\necho 'pi 1.0.0'\nexit 0\n",
                pi_log.display()
            ),
        ).unwrap();
        fs::write(
            &codex_bin,
            format!(
                "#!/bin/sh\ncase \"$*\" in\n  *--version*|*--help*) echo 'codex 1.0.0'; exit 0 ;;\nesac\necho \"$*\" >> '{}'\necho 'codex must not be called' >&2\nexit 9\n",
                codex_log.display()
            ),
        ).unwrap();
        fs::set_permissions(&pi_bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&codex_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let empty_env = base.join("empty.env");
        fs::write(&empty_env, "").unwrap();
        _env.set("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()));
        _env.set("PI_CODING_AGENT_DIR", &pi_dir);
        _env.set("LMEMORY_KEYS_ENV", &empty_env);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_CODEX_SESSIONS", &sessions);
        _env.set("LMEMORY_CLAUDE_PROJECTS", &empty);
        _env.set("LMEMORY_CURSOR_PROJECTS", &empty);
        _env.set("LMEMORY_ANTIGRAVITY_BRAIN", &empty);
        _env.set("LMEMORY_PI_SESSIONS", &empty);
        _env.set("LMEMORY_GEMINI_TMP", &empty);
        _env.set("LMEMORY_OPENCODE_DB", empty.join("opencode.db"));
        _env.set("LMEMORY_API_MAX", "0");
        _env.set("LMEMORY_HOST_CLI", "1");
        _env.set("LMEMORY_HOST_CLI_MAX", "20");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.set("LMEMORY_NO_MODEL_FALLBACK", "1");
        _env.remove("LMEMORY_LEARN_CLI");
        _env.remove("LMEMORY_WRITER");
        _env.set("LMEMORY_PI_MODEL", "nonexistent-provider/probe");

        let mut reply = Value::Null;
        let run = |args: &[&str], out: &mut Value| {
            import_sessions(Some(&vault), &args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(), out)
        };
        assert_eq!(run(&["--agents", "codex", "--all", "--consent", "--distill", "--queue", "--cli", "auto", "--distill-max", "1"], &mut reply), 0, "reply={reply}");
        assert_eq!(reply["import"], "queued", "reply={reply}");
        assert_eq!(reply["pending"], 1);

        let st_path = state.join("import.json");
        let mut st_json: Value = serde_json::from_str(&fs::read_to_string(&st_path).unwrap()).unwrap();
        st_json["cli"] = Value::String(" auto ".into());
        fs::write(&st_path, serde_json::to_vec_pretty(&st_json).unwrap()).unwrap();

        assert_eq!(run(&["--nightly", "--cli", "pi"], &mut reply), 0, "reply={reply}");
        assert_eq!(reply["history_queue"]["import"], "done", "reply={reply}");
        assert_eq!(reply["history_queue"]["pending"], 0, "reply={reply}");
        assert!(pi_log.exists() && !fs::read_to_string(&pi_log).unwrap().trim().is_empty());
        assert!(!codex_log.exists(), "codex must not be called when --cli pi overrides whitespace auto");
        assert_eq!(run(&["--resume", "--cli", "pi"], &mut reply), 2);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_model_selector_trims_saved_cli_and_handles_auto() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let state = env::temp_dir().join(format!("lmemory-model-selector-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&state);
        fs::create_dir_all(&state).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);

        let mut st = ImportState::default();
        st.consent = true;
        st.distill = true;
        st.cli = " auto ".into();
        save_import_state(&st).unwrap();
        assert_eq!(model_selector(Some("pi")), Some("pi".into()));
        assert_eq!(model_selector(None), Some("auto".into()));
        assert_eq!(model_selector(Some("  ")), Some("auto".into()));

        st.cli = " claude ".into();
        save_import_state(&st).unwrap();
        assert_eq!(model_selector(Some("pi")), Some("claude".into()));

        st.cli = "   ".into();
        save_import_state(&st).unwrap();
        assert_eq!(model_selector(Some(" pi ")), Some("pi".into()));
        assert_eq!(model_selector(None), None);

        st.distill = false;
        st.cli = " claude ".into();
        save_import_state(&st).unwrap();
        assert_eq!(model_selector(Some("pi")), Some("pi".into()));

        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn reg66_exclusion_only_state_not_pseudo_revoked() {
        use std::sync::atomic::Ordering;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-reg66-excl-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, empty) = (base.join("vault"), base.join("state"), base.join("cache"), base.join("empty"));
        for d in [&vault, &state, &cache, &empty] { fs::create_dir_all(d).unwrap(); }
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(vault.join("90 系统文件/Agent记忆")).unwrap();
        for (k, val) in [
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_CLAUDE_PROJECTS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_CODEX_SESSIONS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_CURSOR_PROJECTS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_ANTIGRAVITY_BRAIN", String::new()),
            ("LMEMORY_PI_SESSIONS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_GEMINI_TMP", empty.to_string_lossy().into_owned()),
            ("LMEMORY_OPENCODE_DB", empty.join("opencode.db").to_string_lossy().into_owned()),
        ] {
            _env.set(k, val);
        }

        let mut reply = Value::Null;
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(import_sessions(Some(&vault), &args(&["--local", "--exclude-root", "/work/secret-client"]), &mut reply), 0, "reply={reply}");
        let raw_st: Value = serde_json::from_str(&fs::read_to_string(state.join("import.json")).unwrap()).unwrap();
        assert_eq!(raw_st["consent"], false);
        assert_eq!(raw_st["at"], "");
        assert_eq!(raw_st["exclude_roots"], serde_json::json!(["/work/secret-client"]));
        assert!(raw_st.get("vault_removals_v1").is_none(), "no-consent exclude must not write vault_removals_v1: {raw_st}");
        let saved = read_import_state().unwrap();
        assert!(saved.is_exclusion_only());

        reply = Value::Null;
        assert_eq!(import_sessions(Some(&vault), &args(&["--if-not-revoked", "--local"]), &mut reply), 0, "reply={reply}");
        assert_ne!(reply["reason"], "revoked", "exclusion-only state must not look revoked: {reply}");
        assert_ne!(reply["import"], "off", "reply={reply}");

        let (_, local_hm) = parse_ts_local("2026-08-01T10:00:00Z", NaiveDate::from_ymd_opt(2026, 8, 1).unwrap());
        let stub_json = serde_json::json!({
            "items": [
                {"kind":"decision","scope":"project","entity":"release","slot":"checklist","value":"发布前运行定向验证并完成代码审查","old_value":"","ts":local_hm}
            ]
        }).to_string();
        let (api_url, hits, handle) = spawn_stub_openai(vec![(200, stub_json)]);
        setup_stub_env(&mut _env, &base, &state, &cache, api_url);
        save_import_state(&saved).unwrap();
        assert!(read_import_state().unwrap().is_exclusion_only());

        let sess_file = base.join("rollout-2026-08-01T10-00-00-11111111-1111-1111-1111-111111111111.jsonl");
        let lines = [
            serde_json::json!({"type":"session_meta","payload":{"id":"11111111-1111-1111-1111-111111111111","cwd":"/Users/dev/repos/ProjectA"}}),
            serde_json::json!({"type":"response_item","timestamp":"2026-08-01T10:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"发布前运行定向验证并完成代码审查。"}]}}),
            serde_json::json!({"type":"response_item","timestamp":"2026-08-01T10:00:10Z","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"好的，已记录。"}]}}),
        ];
        fs::write(&sess_file, lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        reply = Value::Null;
        let rc = import_sessions(Some(&vault), &args(&["--if-not-revoked", "--distill", "--file", sess_file.to_str().unwrap()]), &mut reply);
        assert_eq!(rc, 0, "single-shot distill should succeed with exclusion-only state: {reply}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "explicit_model must allow one-shot model call");
        assert_eq!(reply["distilled"], 1, "reply={reply}");
        let _ = handle.join();
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reg67_exclusion_only_without_consent_never_imports() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-reg67-excl-only-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, empty, pi_proj) = (
            base.join("vault"),
            base.join("state"),
            base.join("cache"),
            base.join("empty"),
            base.join("pi-sessions/proj-alpha"),
        );
        for d in [&vault, &state, &cache, &empty, &pi_proj] { fs::create_dir_all(d).unwrap(); }
        let today = Local::now().date_naive();
        let ts = format!("{}T10:00:00Z", today.format("%Y-%m-%d"));
        let pi_file = pi_proj.join("session-alpha.jsonl");
        let lines = [
            serde_json::json!({"type":"session","id":"aaaa1111-2222-3333-4444-555555555555","cwd":"/work/proj-alpha","timestamp":ts}),
            serde_json::json!({"type":"message","id":"m1","parentId":null,"timestamp":ts,"message":{"role":"user","content":[{"type":"text","text":"请记录这个非排除项目的真实对话"}]}}),
            serde_json::json!({"type":"message","id":"m2","parentId":"m1","timestamp":ts,"message":{"role":"assistant","content":[{"type":"text","text":"已收到"}]}}),
        ];
        fs::write(&pi_file, lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        for (k, val) in [
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_CLAUDE_PROJECTS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_CODEX_SESSIONS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_CURSOR_PROJECTS", empty.to_string_lossy().into_owned()),
            ("LMEMORY_ANTIGRAVITY_BRAIN", String::new()),
            ("LMEMORY_PI_SESSIONS", base.join("pi-sessions").to_string_lossy().into_owned()),
            ("LMEMORY_GEMINI_TMP", empty.to_string_lossy().into_owned()),
            ("LMEMORY_OPENCODE_DB", empty.join("opencode.db").to_string_lossy().into_owned()),
        ] {
            _env.set(k, val);
        }
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let mut dry_reply = Value::Null;
        assert_eq!(import_sessions(Some(&vault), &args(&["--exclude-root", "/work/excluded", "--dry-run"]), &mut dry_reply), 0, "dry_reply={dry_reply}");
        assert_eq!(dry_reply["import"], "dry-run");
        assert_eq!(dry_reply["reason"], "exclusions_only");
        assert!(!state.join("import.json").exists(), "dry-run must not write import.json");

        let mut reply = Value::Null;
        assert_eq!(import_sessions(Some(&vault), &args(&["--exclude-root", "/work/excluded"]), &mut reply), 0, "reply={reply}");
        assert_eq!(reply["reason"], "exclusions_only", "reply={reply}");
        assert_eq!(reply["pages"], 0, "reply={reply}");
        let raw_st: Value = serde_json::from_str(&fs::read_to_string(state.join("import.json")).unwrap()).unwrap();
        assert_eq!(raw_st["consent"], false);
        assert_eq!(raw_st["at"], "");
        assert_eq!(raw_st["exclude_roots"], serde_json::json!(["/work/excluded"]));
        let md_count = WalkDir::new(&vault).into_iter().flatten().filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md")).count();
        assert_eq!(md_count, 0, "exclusion-only without consent must not import any markdown into vault");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reg66_codex_tolerant_and_strict_on_torn_tail() {
        let base = env::temp_dir().join(format!("lmemory-reg66-codex-torn-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let f = base.join("rollout-2026-08-01T10-00-00-22222222-2222-2222-2222-222222222222.jsonl");
        let content = format!(
            "{}\n{}\n{}\n{{\"type\":\"response_item\",\"paylo",
            serde_json::json!({"type":"session_meta","payload":{"id":"22222222-2222-2222-2222-222222222222","cwd":"/work/demo"}}),
            serde_json::json!({"type":"response_item","timestamp":"2026-08-01T10:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"第一步"}]}}),
            serde_json::json!({"type":"response_item","timestamp":"2026-08-01T10:00:05Z","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"完成"}]}}),
        );
        fs::write(&f, content).unwrap();
        assert!(read_codex_checked(&f, ActionFormat::Current).is_err(), "strict reader must reject torn JSON tail");
        let sess = read_codex_tolerant(&f).expect("tolerant reader must keep earlier completed turn");
        assert_eq!(sess.turns.len(), 1);
        assert_eq!((sess.turns[0].ask.as_str(), sess.turns[0].answer.as_str()), ("第一步", "完成"));

        let mut reader = BufReader::new("ok1\r\n123456789\nok2\n".as_bytes());
        let mut buf = Vec::new();
        assert_eq!(read_line_bounded(&mut reader, &mut buf, 5).unwrap(), BoundedLine::Line("ok1".into()));
        assert_eq!(read_line_bounded(&mut reader, &mut buf, 5).unwrap(), BoundedLine::TooLong);
        assert_eq!(read_line_bounded(&mut reader, &mut buf, 5).unwrap(), BoundedLine::Line("ok2".into()));
        assert_eq!(read_line_bounded(&mut reader, &mut buf, 5).unwrap(), BoundedLine::Eof);

        let pi_f = base.join("pi-oversized.jsonl");
        let pad = "x".repeat(MAX_TRANSCRIPT_LINE_BYTES + 128);
        let pi_rows = [
            serde_json::json!({"type":"session","version":3,"id":"019fd764-d007-7f55-ab9f-a7c6a21febb7","timestamp":"2026-08-06T14:05:36.135Z","cwd":"/work/demo"}).to_string(),
            serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-08-06T14:06:00.000Z","message":{"role":"user","content":[{"type":"text","text":"问题一"}]}}).to_string(),
            serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-06T14:06:03.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"回答一"}]}}).to_string(),
            serde_json::json!({"type":"message","id":"big","parentId":"a1","timestamp":"2026-08-06T14:06:05.000Z","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"text","text":pad}]}}).to_string(),
            serde_json::json!({"type":"message","id":"u2","parentId":"big","timestamp":"2026-08-06T14:07:00.000Z","message":{"role":"user","content":[{"type":"text","text":"问题二"}]}}).to_string(),
            serde_json::json!({"type":"message","id":"a2","parentId":"u2","timestamp":"2026-08-06T14:07:05.000Z","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"回答二"}]}}).to_string(),
        ];
        fs::write(&pi_f, pi_rows.join("\n") + "\n").unwrap();
        let pi_sess = read_pi_transcript(&pi_f, ActionFormat::Current).expect("pi must bridge across skipped oversized line");
        assert_eq!(pi_sess.turns.len(), 2);
        assert_eq!((pi_sess.turns[0].ask.as_str(), pi_sess.turns[0].answer.as_str()), ("问题一", "回答一"));
        assert_eq!((pi_sess.turns[1].ask.as_str(), pi_sess.turns[1].answer.as_str()), ("问题二", "回答二"));
        let _ = fs::remove_dir_all(&base);
    }
}
