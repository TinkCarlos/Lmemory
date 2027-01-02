use crate::import::admission::{self,Attempt,Outcome,Permit};
use crate::config::{try_acquire_named_lock, atomic_write, expand_tilde, home_dir, keys_file, state_dir};
use crate::zones;
use chrono::Local;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const HOST_LOG_PAGE: &str = "90 系统文件/自动化/订阅调用记录.md";
pub(crate) const HOST_CLI_MAX_DEFAULT: usize = 30;
const CIRCUIT_WINDOW_SECS: f64 = 900.0;
const CIRCUIT_COOLDOWN_SECS: f64 = 900.0;
const CIRCUIT_THRESHOLD: usize = 2;
const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const PENDING_PREFIX: &str = "LMEMORY_PENDING_KEY_";

pub(crate) const NEEDS_MODEL: &[&str] = &[
    "会话提炼（定了什么、改了什么）", "经验卡的模型抽取", "主题档案整合",
    "问答卡", "触发词提议", "claude-mem 导入的提炼", "技能起草",
];
const PLACEHOLDERS: &[&str] = &["YOUR_", "CHANGE_ME", "REPLACE", "TODO", "SK-YOUR", "PASTE_"];

pub const CHAT_SPECS: &[(&str, &str, &str, &str)] = &[
    ("DEEPSEEK_API_KEY", "https://api.deepseek.com/chat/completions", "deepseek-reasoner", "openai"),
    ("OPENAI_API_KEY", "https://api.openai.com/v1/chat/completions", "gpt-4.1", "openai"),
    ("ANTHROPIC_API_KEY", "https://api.anthropic.com/v1/messages", "claude-opus-4-6", "anthropic"),
    ("XAI_API_KEY", "https://api.x.ai/v1/chat/completions", "grok-4", "openai"),
    ("GROQ_API_KEY", "https://api.groq.com/openai/v1/chat/completions", "openai/gpt-oss-120b", "openai"),
    ("OPENROUTER_API_KEY", "https://openrouter.ai/api/v1/chat/completions", "anthropic/claude-sonnet-4", "openai"),
    ("MOONSHOT_API_KEY", "https://api.moonshot.ai/v1/chat/completions", "kimi-k2-0711-preview", "openai"),
    ("KIMI_API_KEY", "https://api.moonshot.ai/v1/chat/completions", "kimi-k2-0711-preview", "openai"),
    ("DASHSCOPE_API_KEY", "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions", "qwen-max", "openai"),
    ("ZHIPUAI_API_KEY", "https://open.bigmodel.cn/api/paas/v4/chat/completions", "glm-4-plus", "openai"),
    ("GLM_API_KEY", "https://open.bigmodel.cn/api/paas/v4/chat/completions", "glm-4-plus", "openai"),
    ("SILICONFLOW_API_KEY", "https://api.siliconflow.cn/v1/chat/completions", "deepseek-ai/DeepSeek-R1", "openai"),
    ("TOGETHER_API_KEY", "https://api.together.xyz/v1/chat/completions", "deepseek-ai/DeepSeek-R1", "openai"),
    ("FIREWORKS_API_KEY", "https://api.fireworks.ai/inference/v1/chat/completions", "accounts/fireworks/models/deepseek-r1", "openai"),
    ("MISTRAL_API_KEY", "https://api.mistral.ai/v1/chat/completions", "mistral-large-latest", "openai"),
    ("CEREBRAS_API_KEY", "https://api.cerebras.ai/v1/chat/completions", "gpt-oss-120b", "openai"),
    ("NVIDIA_API_KEY", "https://integrate.api.nvidia.com/v1/chat/completions", "deepseek-ai/deepseek-r1", "openai"),
    ("PERPLEXITY_API_KEY", "https://api.perplexity.ai/chat/completions", "sonar-pro", "openai"),
    ("GEMINI_API_KEY", "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent", "gemini-2.5-pro", "gemini"),
    ("GOOGLE_API_KEY", "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent", "gemini-2.5-pro", "gemini"),
    ("GOOGLE_GENERATIVE_AI_API_KEY", "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent", "gemini-2.5-pro", "gemini"),
];

const FLAGSHIP_NEEDLES: &[(&str, i32)] = &[
    ("opus-5", 102), ("opus-4", 100), ("claude-opus", 98), ("grok-4.6", 96), ("grok-4", 92), ("gpt-5", 90), ("o3", 86),
    ("deepseek-reasoner", 85), ("deepseek-r1", 84), ("claude-sonnet-4", 82), ("gpt-4.1", 80), ("gemini-2.5-pro", 78),
    ("qwen-max", 76), ("kimi-k2", 74), ("glm-4.5", 72), ("glm-4-plus", 70), ("mistral-large", 68), ("deepseek-chat", 60), ("sonar-pro", 58),
];
const FLAGSHIP_PENALTY: &[&str] = &["mini", "nano", "haiku", "lite", "small", "instant", "flash-lite", "tiny"];
const PATH_NAMES: &[&str] = &["grok", "codex", "claude", "cursor-agent", "opencode", "kimi", "pi", "vibe", "agy", "antigravity"];
const PROVIDER_WORDS: &[(&str, &str)] = &[
    ("openrouter", "OPENROUTER_API_KEY"), ("deepseek", "DEEPSEEK_API_KEY"), ("anthropic", "ANTHROPIC_API_KEY"), ("claude", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"), ("chatgpt", "OPENAI_API_KEY"), ("gpt", "OPENAI_API_KEY"), ("gemini", "GEMINI_API_KEY"), ("google", "GEMINI_API_KEY"),
    ("grok", "XAI_API_KEY"), ("xai", "XAI_API_KEY"), ("groq", "GROQ_API_KEY"), ("moonshot", "MOONSHOT_API_KEY"), ("kimi", "MOONSHOT_API_KEY"),
    ("月之暗面", "MOONSHOT_API_KEY"), ("dashscope", "DASHSCOPE_API_KEY"), ("qwen", "DASHSCOPE_API_KEY"), ("通义", "DASHSCOPE_API_KEY"), ("百炼", "DASHSCOPE_API_KEY"),
    ("zhipu", "ZHIPUAI_API_KEY"), ("glm", "ZHIPUAI_API_KEY"), ("智谱", "ZHIPUAI_API_KEY"), ("siliconflow", "SILICONFLOW_API_KEY"), ("硅基", "SILICONFLOW_API_KEY"),
    ("together", "TOGETHER_API_KEY"), ("fireworks", "FIREWORKS_API_KEY"), ("mistral", "MISTRAL_API_KEY"), ("cerebras", "CEREBRAS_API_KEY"),
    ("nvidia", "NVIDIA_API_KEY"), ("perplexity", "PERPLEXITY_API_KEY"),
];
const KEY_PREFIXES: &[(&str, &str)] = &[
    ("sk-ant-", "ANTHROPIC_API_KEY"), ("sk-or-", "OPENROUTER_API_KEY"), ("AIza", "GEMINI_API_KEY"), ("xai-", "XAI_API_KEY"),
    ("gsk_", "GROQ_API_KEY"), ("pplx-", "PERPLEXITY_API_KEY"), ("nvapi-", "NVIDIA_API_KEY"), ("csk-", "CEREBRAS_API_KEY"), ("fw_", "FIREWORKS_API_KEY"),
];

static KEY_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:export\s+)?([A-Z][A-Z0-9_]+)=(.*)$").unwrap());
static NAMED_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"^(?:export\s+)?([A-Z][A-Z0-9_]+)\s*[=:：]\s*["'`]?([^\s"'`]+)["'`]?\s*$"#).unwrap());
static LIST_BULLET_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+").unwrap());
static KNOWN_KEY_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:sk-(?:ant-|proj-|or-)?[A-Za-z0-9_-]{16,}|AIza[0-9A-Za-z_-]{30,}|xai-[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|pplx-[A-Za-z0-9]{20,}|nvapi-[A-Za-z0-9_-]{20,}|csk-[A-Za-z0-9]{20,}|fw_[A-Za-z0-9]{16,})").unwrap());
static LABEL_KEY_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?i)(?:api[_ -]?key|key|密钥|秘钥|口令|令牌)\s*[:=：]\s*["'`]?([A-Za-z0-9._~+/=-]{16,})["'`]?"#).unwrap());
static LOCKED_MODELS: Lazy<Mutex<BTreeMap<String, String>>> = Lazy::new(|| Mutex::new(BTreeMap::new()));
static CACHED_AUTO_CLI: Mutex<Option<WorkingCli>> = Mutex::new(None);
static PI_WORKING_MODEL: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

struct WorkingCli {
    vault: PathBuf,
    path: PathBuf,
    at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct ApiSpec { name: String, url: String, default_model: String, style: String }

fn now_epoch_secs() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) }
fn is_usable_value(raw: &str) -> bool {
    let val = raw.trim().trim_matches(&['"', '\'', '`'][..]);
    !val.is_empty() && !val.starts_with('<') && !PLACEHOLDERS.iter().any(|p| val.to_uppercase().starts_with(p))
}
fn parse_env_text(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for s in text.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')) {
        if let Some(c) = KEY_LINE_RE.captures(s) {
            let v = c[2].trim().trim_matches(&['"', '\''][..]);
            if is_usable_value(v) { out.insert(c[1].trim().into(), v.into()); }
        }
    }
    out
}
fn read_keys_file_only() -> BTreeMap<String, String> { fs::read_to_string(keys_file()).map(|s| parse_env_text(&s)).unwrap_or_default() }
fn infer_provider_name(val: &str, before: &str) -> String {
    if let Some((_, env)) = KEY_PREFIXES.iter().find(|(p, _)| val.starts_with(p)) { return (*env).into(); }
    let low = before.to_lowercase();
    PROVIDER_WORDS.iter().filter_map(|(w, env)| low.rfind(w).map(|i| (i, *env))).max_by_key(|x| x.0).map(|x| x.1.into()).unwrap_or_default()
}

fn extract_keys_in_line(line: &str) -> (Vec<(String, String)>, bool) {
    let stripped = LIST_BULLET_RE.replace(line.trim(), "");
    let body = stripped.trim();
    if body.is_empty() || body.starts_with('#') || body.starts_with("```") || body.starts_with('>') { return (Vec::new(), false); }
    if let Some(c) = NAMED_LINE_RE.captures(body) {
        if is_usable_value(c[2].trim()) { return (vec![(c[1].trim().into(), c[2].trim().into())], false); }
    }
    let mut spans: Vec<(usize, usize, String)> = KNOWN_KEY_RE.find_iter(body).filter(|m| is_usable_value(m.as_str())).map(|m| (m.start(), m.end(), m.as_str().into())).collect();
    for m in LABEL_KEY_RE.captures_iter(body).filter_map(|c| c.get(1)) {
        if is_usable_value(m.as_str()) && !spans.iter().any(|(a, b, _)| *a <= m.start() && m.start() < *b) { spans.push((m.start(), m.end(), m.as_str().into())); }
    }
    spans.sort_by_key(|x| x.0);
    if spans.is_empty() { return (Vec::new(), false); }
    let (mut keys, mut rest) = (Vec::new(), body.to_string());
    for (idx, (st, _, val)) in spans.iter().enumerate() {
        let pe = if idx > 0 { spans[idx - 1].1 } else { 0 };
        keys.push((infer_provider_name(val, if pe <= *st && *st <= body.len() { &body[pe..*st] } else { "" }), val.clone()));
        rest = rest.replace(val, " ");
    }
    (keys, KNOWN_KEY_RE.is_match(&rest))
}

pub fn move_page_keys(vault: &Path) {
    let page = zones::path(vault, "90 系统文件/自动化/自进化钥匙.md");
    let Ok(raw_page) = fs::read_to_string(&page) else { return; };
    let target = keys_file();
    let existing: Vec<String> = fs::read_to_string(&target).map(|s| s.lines().map(String::from).collect()).unwrap_or_default();
    let mut pending_n = 1 + existing.iter().filter(|ln| ln.trim().starts_with(PENDING_PREFIX)).count();
    let mut page_lines: Vec<String> = raw_page.split_inclusive('\n').map(String::from).collect();
    if page_lines.is_empty() && !raw_page.is_empty() { page_lines.push(raw_page); }
    let (mut moved, today) = (BTreeMap::new(), Local::now().format("%Y-%m-%d").to_string());
    for line in &mut page_lines {
        let (found, leftover) = extract_keys_in_line(line);
        if found.is_empty() { continue; }
        let mut notes = Vec::new();
        for (mut name, val) in found {
            if name.is_empty() || leftover { name = format!("{PENDING_PREFIX}{pending_n}"); pending_n += 1; }
            moved.insert(name.clone(), val.trim().trim_matches(&['"', '\''][..]).into());
            notes.push(name);
        }
        if leftover { moved.insert(format!("{PENDING_PREFIX}{pending_n}_LINE"), line.trim().replace('\n', " ")); pending_n += 1; }
        let p_only: Vec<&str> = notes.iter().filter(|n| n.starts_with(PENDING_PREFIX)).map(String::as_str).collect();
        let extra = if p_only.is_empty() { String::new() } else { format!("。其中 {} 认不出是哪家服务：请在那个文件里改成对应的名字，如 DEEPSEEK_API_KEY，或者在这里按 `DEEPSEEK_API_KEY=…` 的格式一行一个重贴", p_only.join("、")) };
        *line = format!("# 已移到 {}（{today}）：{}{extra}\n", target.display(), notes.join("、"));
    }
    if moved.is_empty() { return; }
    let mut out_l: Vec<String> = existing.into_iter().filter(|ln| KEY_LINE_RE.captures(ln.trim()).is_none_or(|c| !moved.contains_key(c[1].trim()))).collect();
    out_l.extend(moved.into_iter().map(|(k, v)| format!("{k}={v}")));
    if atomic_write(&target, format!("{}\n", out_l.join("\n")).as_bytes()).is_ok() {
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600)); }
        let _ = atomic_write(&page, page_lines.concat().as_bytes());
    }
}

pub(crate) fn pending_key_names() -> Vec<String> {
    fs::read_to_string(keys_file()).unwrap_or_default().lines().map(str::trim).filter(|t| t.starts_with(PENDING_PREFIX))
        .filter_map(|t| t.split_once('=').map(|(k, _)| k.trim().into())).collect()
}
fn collect_keys() -> BTreeMap<String, String> {
    let mut keys = read_keys_file_only();
    for (k, v) in env::vars() { if is_usable_value(&v) { keys.insert(k, v.trim().into()); } }
    keys
}
fn flag_enabled(name: &str, keys: &BTreeMap<String, String>) -> bool {
    env::var(name).is_ok_and(|v| v.trim() == "1") || keys.get(name).is_some_and(|s| s.trim() == "1")
}
pub(crate) fn host_cli_on() -> bool {
    env::var("LMEMORY_HOST_CLI").ok().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
        .or_else(|| read_keys_file_only().get("LMEMORY_HOST_CLI").map(|s| s.trim().to_lowercase()))
        .is_none_or(|l| !matches!(l.as_str(), "0" | "off" | "false" | "no"))
}
pub(crate) fn api_max()->Option<usize>{
    env::var("LMEMORY_API_MAX").ok().or_else(||read_keys_file_only().get("LMEMORY_API_MAX").cloned())?
        .trim().parse().ok()
}
pub(crate) fn host_cli_max() -> usize {
    env::var("LMEMORY_HOST_CLI_MAX").ok().filter(|s| !s.trim().is_empty())
        .or_else(|| read_keys_file_only().get("LMEMORY_HOST_CLI_MAX").cloned())
        .map_or(HOST_CLI_MAX_DEFAULT,|s|s.trim().parse().unwrap_or(0))
}

fn is_executable_file(p: &Path) -> bool {
    let Ok(md) = fs::metadata(p) else { return false; };
    if !md.is_file() { return false; }
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; (md.permissions().mode() & 0o111) != 0 }
    #[cfg(not(unix))] { true }
}
fn which_in_path(bin_name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).find_map(|d| {
        let c = d.join(bin_name);
        if is_executable_file(&c) { Some(c) } else {
            #[cfg(windows)] { let ce = d.join(format!("{bin_name}.exe")); if is_executable_file(&ce) { return Some(ce); } }
            None
        }
    })
}

pub(crate) fn detect_candidates() -> Vec<PathBuf> {
    let h = home_dir();
    let mut fixed = vec![
        h.join(".grok/bin/grok"), h.join(".local/bin/grok"),
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex"), PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
        PathBuf::from("/opt/homebrew/bin/claude"), h.join(".local/bin/claude"), PathBuf::from("/usr/local/bin/claude"),
        h.join(".cursor/bin/cursor-agent"), h.join(".cursor/bin/agent"),
        PathBuf::from("/opt/homebrew/bin/opencode"), h.join(".opencode/bin/opencode"),
        PathBuf::from("/opt/homebrew/bin/kimi"), h.join(".local/bin/kimi"),
        PathBuf::from("/opt/homebrew/bin/pi"), h.join(".local/bin/pi"),
        PathBuf::from("/opt/homebrew/bin/vibe"), h.join(".local/bin/agy"), PathBuf::from("/opt/homebrew/bin/antigravity"),
    ];
    for name in PATH_NAMES { if let Some(f) = which_in_path(name) { if !fixed.contains(&f) { fixed.push(f); } } }
    fixed
}

pub(crate) fn cli_kind_and_probe(writer: &str) -> (String, Option<Vec<String>>) {
    let posix = writer.replace('\\', "/");
    let name = posix.rsplit('/').next().unwrap_or(writer).to_lowercase();
    let sv = |a: &[&str]| Some(a.iter().map(|s| (*s).into()).collect());
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "grok" => ("grok".into(), sv(&["models"])),
        "agent" if posix.contains("/.grok/") => ("grok".into(), sv(&["models"])),
        "agent" if posix.contains("/.cursor/") => ("cursor".into(), sv(&["status"])),
        "agent" => ("path-agent".into(), None),
        "cursor-agent" => ("cursor".into(), sv(&["status"])),
        "codex" => ("codex".into(), sv(&["login", "status"])),
        "claude" | "claude-max" => ("claude".into(), sv(&["auth", "status"])),
        "opencode" => ("opencode".into(), sv(&["auth", "list"])),
        "kimi" => ("kimi".into(), sv(&["auth", "status"])),
        "pi" => ("pi".into(), sv(&["--list-models"])),
        "vibe" => ("vibe".into(), sv(&["auth", "status"])),
        "agy" | "antigravity" => ("antigravity".into(), sv(&["models"])),
        other => (other.into(), None),
    }
}

fn resolve_cli_binary(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() { return None; }
    let exp = expand_tilde(s);
    if exp.is_absolute() { return is_executable_file(&exp).then_some(exp); }
    which_in_path(s).or_else(|| detect_candidates().into_iter().find(|c| {
        let (k, _) = cli_kind_and_probe(&c.to_string_lossy());
        let fn_ = c.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        (k == s.to_lowercase() || fn_ == s.to_lowercase()) && is_executable_file(c)
    }))
}

fn build_cli_env(keys: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut m: BTreeMap<String, String> = env::vars().collect();
    m.entry("HOME".into()).or_insert_with(|| home_dir().to_string_lossy().into());
    if !m.contains_key("CLAUDE_CODE_OAUTH_TOKEN") { if let Some(t) = keys.get("CLAUDE_CODE_OAUTH_TOKEN") { m.insert("CLAUDE_CODE_OAUTH_TOKEN".into(), t.clone()); } }
    for (k, v) in [("LMEMORY_IN_DISTILL", "1"), ("LMEMORY_NO_QUERY_LOG", "1"), ("LMEMORY_NO_CAPTURE", "1")] { m.insert(k.into(), v.into()); }
    m.into_iter().collect()
}

// A CLI can fill either pipe before it exits. Drain both immediately, and bound
// the wait for EOF too: a descendant can inherit the handles from its parent.
fn read_pipe(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    rx
}

fn wait_for_cli(mut child: Child, seconds: u64) -> Result<Output, String> {
    let start = Instant::now();
    let timeout = Duration::from_secs(seconds);
    let stdout = read_pipe(child.stdout.take().expect("CLI stdout configured as piped"));
    let stderr = read_pipe(child.stderr.take().expect("CLI stderr configured as piped"));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if result.is_err() {
                    format!("{CLI_FAILED} CLI result unavailable")
                } else {
                    format!("{CLI_FAILED} CLI timed out after {seconds}s")
                });
            }
        }
    };
    let collect = |rx: mpsc::Receiver<std::io::Result<Vec<u8>>>| {
        rx.recv_timeout(timeout.saturating_sub(start.elapsed())).ok().and_then(Result::ok)
            .ok_or_else(|| format!("{CLI_FAILED} incomplete CLI output"))
    };
    Ok(Output { status, stdout: collect(stdout)?, stderr: collect(stderr)? })
}

fn probe_output(cmd: &mut Command) -> Option<Output> {
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    wait_for_cli(child, 10).ok()
}

fn probe_cli_binary(bin_path: &Path, keys: &BTreeMap<String, String>) -> String {
    if !bin_path.is_absolute() { return "relative".into(); }
    if !is_executable_file(bin_path) { return "not-exec".into(); }
    let (kind, p_opt) = cli_kind_and_probe(&bin_path.to_string_lossy());
    if kind == "path-agent" { return kind; }
    let tails = p_opt.map(|p| vec![p]).unwrap_or_else(|| vec![vec!["auth".into(), "status".into()], vec!["auth".into(), "list".into()], vec!["login".into(), "status".into()], vec!["models".into()], vec!["status".into()]]);
    let (env_p, mut last) = (build_cli_env(keys), format!("{kind}:exit1"));
    for tail in tails {
        let mut cmd = Command::new(bin_path);
        cmd.args(&tail);
        for (k, v) in &env_p { cmd.env(k, v); }
        let Some(out) = probe_output(&mut cmd) else { return "network".into(); };
        let comb = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).to_lowercase();
        if ["not authenticated", "authentication required", "not logged in", "loggedin false", "\"loggedin\": false", "logged_in: false"].iter().any(|n| comb.contains(n)) {
            return format!("{kind}:unauth");
        }
        if out.status.success() {
            let so = String::from_utf8_lossy(&out.stdout);
            if kind == "pi" && so.lines().filter(|l| !l.trim().is_empty()).count() < 2 { last = "pi:no-models".into(); continue; }
            if kind == "antigravity" && !so.lines().any(|l| { let s = l.trim(); !s.is_empty() && !s.starts_with("Fetching") }) { last = "antigravity:no-models".into(); continue; }
            return format!("{kind}:ok");
        }
        last = format!("{kind}:exit{}", out.status.code().unwrap_or(1));
    }
    last
}

fn gate_cli_probe(probe_res: &str, named: bool, keys: &BTreeMap<String, String>) -> String {
    let Some(kind) = probe_res.strip_suffix(":ok") else { return probe_res.into(); };
    if let Some(reason) = cli_denied(kind, named, keys) { return format!("{kind}:{reason}"); }
    probe_res.into()
}

fn cli_denied(kind: &str, named: bool, keys: &BTreeMap<String, String>) -> Option<&'static str> {
    if kind == "codex" && !(named || flag_enabled("LMEMORY_ALLOW_CODEX", keys)) { return Some("reads-account"); }
    if kind == "path-agent" || (!matches!(kind, "grok" | "codex" | "claude" | "pi" | "antigravity")
        && !flag_enabled("LMEMORY_ALLOW_UNCONFINED", keys)) { return Some("unconfined"); }
    None
}

fn circuit_file() -> PathBuf { state_dir().join("cli-circuit.json") }
fn load_circuit_json() -> BTreeMap<String, Value> { fs::read_to_string(circuit_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() }
pub(crate) fn circuit_open_until(cli_path: &str) -> f64 {
    let (kind, now) = (cli_kind_and_probe(cli_path).0, now_epoch_secs());
    load_circuit_json().get(&kind).and_then(|v| v["open_until"].as_f64()).filter(|&u| u > now).unwrap_or(0.0)
}
fn record_circuit(cli_path: &str, err: Option<&str>) {
    let (kind, mut data) = (cli_kind_and_probe(cli_path).0, load_circuit_json());
    match err {
        None => if data.remove(&kind).is_some() { if let Ok(s) = serde_json::to_string_pretty(&data) { let _ = atomic_write(&circuit_file(), format!("{s}\n").as_bytes()); } },
        Some(e) => {
            let now = now_epoch_secs();
            let mut fails: Vec<f64> = data.get(&kind).and_then(|v| v["failures"].as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).filter(|&f| now >= f && (now - f) <= CIRCUIT_WINDOW_SECS).collect()).unwrap_or_default();
            fails.push(now);
            let until = if fails.len() >= CIRCUIT_THRESHOLD { now + CIRCUIT_COOLDOWN_SECS } else { 0.0 };
            data.insert(kind, json!({"failures": fails, "open_until": until, "last_error": e.chars().take(160).collect::<String>()}));
            if let Ok(s) = serde_json::to_string_pretty(&data) { let _ = atomic_write(&circuit_file(), format!("{s}\n").as_bytes()); }
        }
    }
}

pub(crate) fn host_calls_today() -> usize {
    let today = Local::now().format("%Y-%m-%d").to_string();
    fs::read_to_string(state_dir().join("host-calls.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["at"].as_str().is_some_and(|s| s.starts_with(&today)) && r["ok"].as_bool() == Some(true)).count()
}

fn record_host_cli_call(vault: Option<&Path>, cli_path: &str, step: &str, started_iso: &str, chars_in: usize, chars_out: usize, ok: bool, attempt:&str) {
    let (kind, _) = cli_kind_and_probe(cli_path);
    let eff = if step.trim().is_empty() { "lmemory" } else { step.trim() };
    let lp = state_dir().join("host-calls.jsonl");
    if let Some(par) = lp.parent() { let _ = fs::create_dir_all(par); }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&lp) {
        let _ = writeln!(fh, "{}", json!({"at": started_iso, "cli": kind, "step": eff, "chars_in": chars_in, "chars_out": chars_out, "ok": ok, "attempt":attempt}));
    }
    if let Some(v) = vault {
        let pg = zones::path(v, HOST_LOG_PAGE);
        if let Some(par) = pg.parent() { let _ = fs::create_dir_all(par); }
        if !pg.exists() {
            let _ = atomic_write(&pg, format!("---\ntitle: 订阅调用记录\ntype: automation-log\nstatus: generated\nsource: lmemory-llm\n---\n\n# 订阅调用记录\n\nLmemory 借你已登录的 agent 命令行（`claude -p`、`codex exec` 等）做夜间提炼时，每一次调用记一行。这会用掉你的订阅额度；每天最多 `LMEMORY_HOST_CLI_MAX` 次（默认 {HOST_CLI_MAX_DEFAULT}），`LMEMORY_HOST_CLI=0` 关掉。只记元数据，不记内容。\n\n| 时间 | 命令行 | 步骤 | 发出字数 | 收到字数 | 结果 |\n|---|---|---|---|---|---|\n").as_bytes());
        }
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&pg) {
            let _ = writeln!(fh, "| {started_iso} | {kind} | {eff} | {chars_in} | {chars_out} | {} |", if ok { "成功" } else { "失败" });
        }
    }
}

fn record_usage_log(kind: &str, prov: &str, model: &str, ci: usize, co: usize, ti: Option<u64>, to: Option<u64>) {
    let Some(lp) = env::var("LMEMORY_USAGE_LOG").ok().filter(|s| !s.trim().is_empty()) else { return; };
    let mut o = serde_json::Map::from_iter([("at".into(), json!(Local::now().format("%Y-%m-%dT%H:%M:%S").to_string())), ("kind".into(), json!(kind)), ("name".into(), json!(prov)), ("model".into(), json!(model)), ("chars_in".into(), json!(ci)), ("chars_out".into(), json!(co))]);
    if let Some(v) = ti { o.insert("tokens_in".into(), json!(v)); }
    if let Some(v) = to { o.insert("tokens_out".into(), json!(v)); }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(lp.trim()) { let _ = writeln!(fh, "{}", Value::Object(o)); }
}

pub(crate) fn valid_selector(name: &str) -> bool {
    if name.chars().any(char::is_control) { return false; }
    let name = name.trim();
    if name.is_empty() || crate::redact::contains_raw_secret(name) { return false; }
    if let Some(key) = name.strip_prefix("api:") {
        return CHAT_SPECS.iter().any(|s| s.0 == key);
    }
    name == "auto" || PATH_NAMES.contains(&name) || matches!(name, "claude-max" | "cursor")
        || expand_tilde(name).is_absolute()
}

fn channel_pin<'a>(cli: Option<&'a str>, keys: &'a BTreeMap<String, String>) -> Option<&'a str> {
    cli.or_else(|| keys.get("LMEMORY_LEARN_CLI").map(String::as_str))
        .or_else(|| keys.get("LMEMORY_WRITER").map(String::as_str))
        .map(str::trim).filter(|&s| s != "auto")
}

fn api_specs_from_keys(keys: &BTreeMap<String, String>, pin: Option<&str>) -> Vec<ApiSpec> {
    let (mut specs, mut seen_urls) = (Vec::new(), std::collections::HashSet::new());
    for &(env_k, url, def_m, style) in CHAT_SPECS {
        // Filter first: two credentials may refer to the same API URL.
        if pin.is_some_and(|s| s.strip_prefix("api:") != Some(env_k)) { continue; }
        if !keys.contains_key(env_k) { continue; }
        let base_u = env::var("OPENAI_BASE_URL").ok().filter(|_| env_k == "OPENAI_API_KEY").or_else(|| keys.get("OPENAI_BASE_URL").cloned()).unwrap_or_default();
        let eff_u = if env_k == "OPENAI_API_KEY" && !base_u.trim().is_empty() { format!("{}/chat/completions", base_u.trim_end_matches('/')) } else { url.into() };
        if seen_urls.insert(eff_u.clone()) { specs.push(ApiSpec { name: env_k.into(), url: eff_u, default_model: def_m.into(), style: style.into() }); }
    }
    specs
}

fn resolve_model_override(m_ov: Option<&str>, keys: &BTreeMap<String, String>) -> String {
    m_ov.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
        .or_else(|| env::var("LMEMORY_LEARN_MODEL").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| keys.get("LMEMORY_LEARN_MODEL").filter(|s| !s.trim().is_empty()).cloned())
        .unwrap_or_default()
}

enum Lane<'a> {
    Api(&'a ApiSpec),
    Cli(PathBuf),
}

fn source_cli(agent: Option<&str>) -> Option<PathBuf> {
    let name = match agent {
        Some("pi") => "pi",
        Some("codex") => "codex",
        Some("antigravity") => return resolve_cli_binary("agy").or_else(|| resolve_cli_binary("antigravity")),
        Some("claude-code" | "claude") => "claude",
        Some("cursor") => "cursor-agent",
        Some("opencode") => "opencode",
        _ => return None,
    };
    resolve_cli_binary(name)
}

fn recent_failure(circuits: &BTreeMap<String, Value>, kind: &str) -> bool {
    let now = now_epoch_secs();
    circuits.get(kind).and_then(|v| v["failures"].as_array()).and_then(|a| a.last())
        .and_then(Value::as_f64).is_some_and(|t| (0.0..CIRCUIT_WINDOW_SECS).contains(&(now - t)))
}

// A successful call clears the circuit record. After cooldown an uncertain
// channel can still be tried, but it should not lead each new daily run.
fn unconfirmed_cli(circuits: &BTreeMap<String, Value>, path: &Path) -> bool {
    let kind = cli_kind_and_probe(&path.to_string_lossy()).0;
    circuits.get(&kind).and_then(|v| v["last_error"].as_str()).is_some_and(|e| outcome_unknown(e) || is_cli_failure(e))
}

fn auto_candidates(circuits: &BTreeMap<String, Value>) -> Vec<PathBuf> {
    let mut candidates = detect_candidates();
    candidates.sort_by_key(|p| unconfirmed_cli(circuits, p));
    candidates
}

// Keep the API boundary fixed. A working CLI replaces only a recently failed
// source in the first slot, and the source stays available as a fallback.
fn preferred_clis(
    mut source: Option<PathBuf>,
    working: Option<&PathBuf>,
    source_failed: bool,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut fallback = working.filter(|path| source.as_ref() != Some(*path)).cloned();
    if source_failed && fallback.is_some() {
        std::mem::swap(&mut source, &mut fallback);
    }
    (source, fallback)
}

// Probe a channel only when reached, rechecking permissions even on cache hits.
fn model_lanes<'a>(
    agent: Option<&str>,
    pin: Option<&str>,
    keys: &'a BTreeMap<String, String>,
    specs: &'a [ApiSpec],
    reuse_for: Option<&Path>,
) -> impl Iterator<Item = Lane<'a>> + 'a {
    let enabled = host_cli_on();
    let mut lanes = Vec::new();
    let mut working = None;
    if let Some(name) = pin.filter(|name| !name.starts_with("api:")) {
        if let Some(path) = pinned_cli(name, enabled, keys) {
            lanes.push(Lane::Cli(PathBuf::from(path)));
        }
    } else if pin.is_none() && enabled {
        let circuits = load_circuit_json();
        let mut candidates = auto_candidates(&circuits);
        let source = source_cli(agent).filter(|p| !specs.is_empty() || !unconfirmed_cli(&circuits, p));
        if let Some(scope) = reuse_for {
            let cached = CACHED_AUTO_CLI.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cli) = cached.as_ref().filter(|cli| cli.vault == scope
                && cli.at.elapsed().as_secs_f64() < CIRCUIT_WINDOW_SECS
                && candidates.contains(&cli.path)
                && is_executable_file(&cli.path)
                && authorized_cli(&cli.path.to_string_lossy(), false, keys)
                && !unconfirmed_cli(&circuits, &cli.path)
                && !recent_failure(&circuits, &cli_kind_and_probe(&cli.path.to_string_lossy()).0))
            {
                working = Some(cli.path.clone());
            }
        }
        candidates.retain(|p| Some(p) != source.as_ref() && Some(p) != working.as_ref());
        let source_failed = source.as_ref().is_some_and(|p|
            recent_failure(&circuits, &cli_kind_and_probe(&p.to_string_lossy()).0));
        let (first, fallback) = preferred_clis(source, working.as_ref(), source_failed);
        lanes.extend(first.map(Lane::Cli));
        lanes.extend(specs.iter().map(Lane::Api));
        lanes.extend(fallback.map(Lane::Cli));
        lanes.extend(candidates.into_iter().map(Lane::Cli));
    } else {
        lanes.extend(specs.iter().map(Lane::Api));
    }
    let auto = pin.is_none();
    let mut tried = Vec::new();
    lanes.into_iter().filter(move |lane| {
        let Lane::Cli(path) = lane else { return true };
        if !auto { return true; }
        let cli = path.to_string_lossy();
        let kind = cli_kind_and_probe(&cli).0;
        if tried.len() >= 3 || tried.contains(&kind) || !is_executable_file(path)
            || !authorized_cli(&cli, false, keys) || circuit_open_until(&cli) > 0.0 {
            return false;
        }
        if working.as_ref() != Some(path) {
            let status = probe_cli_binary(path, keys);
            if !gate_cli_probe(&status, false, keys).ends_with(":ok") {
                return false;
            }
        }
        tried.push(kind);
        true
    })
}

fn authorized_cli(path: &str, named: bool, keys: &BTreeMap<String, String>) -> bool {
    cli_denied(&cli_kind_and_probe(path).0, named, keys).is_none()
}

fn pinned_cli(name: &str, enabled: bool, keys: &BTreeMap<String, String>) -> Option<String> {
    if !enabled || !valid_selector(name) { return None; }
    let path = resolve_cli_binary(name)?.to_string_lossy().into_owned();
    authorized_cli(&path, true, keys).then_some(path)
}

pub fn has_model_lane(vault: Option<&Path>) -> (bool, String) {
    if let Some(v) = vault { move_page_keys(v); }
    let keys = collect_keys();
    let pin = channel_pin(None, &keys);
    let specs = api_specs_from_keys(&keys, pin);
    let first = model_lanes(None, pin, &keys, &specs, None).next();
    match first {
        None => (false, "none".into()),
        Some(Lane::Cli(path)) => (true, format!("cli {}", cli_kind_and_probe(&path.to_string_lossy()).0)),
        Some(Lane::Api(spec)) => (true, format!("api:{}", spec.name)),
    }
}

pub(crate) fn cli_only_configured(vault: Option<&Path>, cli_ov: Option<&str>) -> bool {
    let mut keys = collect_keys();
    if let Some(v) = vault {
        let page = zones::path(v, "90 系统文件/自动化/自进化钥匙.md");
        if let Ok(raw) = fs::read_to_string(page) {
            for line in raw.lines() {
                let (found, leftover) = extract_keys_in_line(line);
                if !leftover {
                    for (name, value) in found {
                        if !name.is_empty() {
                            keys.entry(name).or_insert(value);
                        }
                    }
                }
            }
        }
    }
    let pin = channel_pin(cli_ov, &keys);
    api_specs_from_keys(&keys, pin).is_empty()
}

pub(crate) fn preview_model_lane(vault: &Path, cli_override: Option<&str>) -> (bool, String) {
    let mut keys = collect_keys();
    let page = zones::path(vault, "90 系统文件/自动化/自进化钥匙.md");
    if let Ok(raw) = fs::read_to_string(page) {
        for line in raw.lines() {
            let (found, leftover) = extract_keys_in_line(line);
            if !leftover {
                for (name, value) in found {
                    if !name.is_empty() { keys.entry(name).or_insert(value); }
                }
            }
        }
    }
    let pin = channel_pin(cli_override, &keys);
    if let Some(spec) = api_specs_from_keys(&keys, pin).first() {
        return (true, format!("api:{} (not probed)", spec.name));
    }
    if host_cli_on() {
        let candidate = if let Some(name) = pin {
            if name.starts_with("api:") { return (false, "none".into()); }
            pinned_cli(name, true, &keys).map(PathBuf::from)
        } else {
            auto_candidates(&load_circuit_json()).into_iter().find(|p| is_executable_file(p)
                && authorized_cli(&p.to_string_lossy(), false, &keys) && circuit_open_until(&p.to_string_lossy()) == 0.0)
        };
        if let Some(cli) = candidate {
            return (true, format!("cli {} (not probed)", cli_kind_and_probe(&cli.to_string_lossy()).0));
        }
    }
    (false, "none".into())
}

fn lock_flagship(ids: &[String], fallback: &str) -> String {
    let mut best: Option<(i32, &str)> = None;
    for id in ids {
        let low = id.to_lowercase();
        let Some(&(_, w)) = FLAGSHIP_NEEDLES.iter().find(|(n, _)| low.contains(n)) else { continue; };
        let sc = w - if FLAGSHIP_PENALTY.iter().any(|p| low.contains(p)) { 40 } else { 0 };
        if best.is_none_or(|(bw, _)| sc > bw) { best = Some((sc, id.as_str())); }
    }
    best.map(|x| x.1.into()).unwrap_or_else(|| fallback.into())
}

fn fetch_catalog_ids(spec: &ApiSpec, key: &str) -> Vec<String> {
    let agent = ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(6)).timeout(Duration::from_secs(12)).build();
    let req = match spec.style.as_str() {
        "anthropic" => agent.get("https://api.anthropic.com/v1/models").set("x-api-key", key).set("anthropic-version", "2023-06-01"),
        "gemini" => agent.get(GEMINI_BASE).set("x-goog-api-key", key),
        _ => {
            let mut r = agent.get(&spec.url.replace("/chat/completions", "/models")).set("Authorization", &format!("Bearer {key}"));
            if spec.name == "OPENROUTER_API_KEY" { r = r.set("HTTP-Referer", "https://github.com/TinkCarlos/Lmemory").set("X-Title", "Lmemory"); }
            r
        }
    }.set("Accept", "application/json");
    let Some(val) = req.call().ok().filter(|r| r.status() == 200).and_then(|r| r.into_string().ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { return Vec::new(); };
    if spec.style == "gemini" {
        val["models"].as_array().into_iter().flatten().filter_map(|r| r["name"].as_str()).map(|n| n.rsplit('/').next().unwrap_or(n).into()).filter(|s: &String| !s.is_empty()).collect()
    } else {
        val["data"].as_array().into_iter().flatten().filter_map(|r| r["id"].as_str()).map(String::from).filter(|s| !s.is_empty()).collect()
    }
}

const UNKNOWN: &str = "outcome_unknown:";
const CLI_FAILED: &str = "cli_failed:";
pub(crate) fn outcome_unknown(error: &str) -> bool { error.starts_with(UNKNOWN) }
pub(crate) fn is_cli_failure(error: &str) -> bool { error.starts_with(CLI_FAILED) }

fn http_failure(code: u16) -> String {
    // Never include a provider response body: errors can echo the submitted transcript.
    match code {
        400 | 401 | 402 | 403 | 404 | 413 | 422 | 429 => format!("HTTP {code}: request rejected"),
        _ => format!("{UNKNOWN} HTTP {code}"),
    }
}

fn call_http_provider(spec: &ApiSpec, key: &str, model: &str, prompt: &str, permit:Option<&Permit<'_>>) -> Result<(String, Option<u64>, Option<u64>), String> {
    let agent = ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(20)).timeout(Duration::from_secs(900)).build();
    let (req, payload) = match spec.style.as_str() {
        "anthropic" => (agent.post(&spec.url).set("x-api-key", key).set("anthropic-version", "2023-06-01"), json!({"model": model, "max_tokens": 8000, "messages": [{"role": "user", "content": prompt}]})),
        "gemini" => (agent.post(&format!("{GEMINI_BASE}/{model}:generateContent")).set("x-goog-api-key", key), json!({"contents": [{"parts": [{"text": prompt}]}]})),
        _ => {
            let mut r = agent.post(&spec.url).set("Authorization", &format!("Bearer {key}"));
            if spec.name == "OPENROUTER_API_KEY" { r = r.set("HTTP-Referer", "https://github.com/TinkCarlos/Lmemory").set("X-Title", "Lmemory"); }
            (r, json!({"model": model, "messages": [{"role": "user", "content": prompt}]}))
        }
    };
    let request=req.set("Content-Type","application/json").set("Accept","application/json");
    let body=payload.to_string();
    // The rendezvous hands off the request while the policy lock is held. IO waits outside.
    let (attempt,result)=std::thread::scope(|scope|->Result<_,String>{
        let (tx,rx)=mpsc::sync_channel::<ureq::Request>(0);
        let transport=scope.spawn(move||rx.recv().map(|r|r.send_string(&body)));
        let (attempt,policy)=Attempt::reserve(&spec.name,permit).map_err(|e|format!("deferred: {e}"))?;
        let start=Instant::now();
        let handed=tx.send(request);
        drop(policy);
        if handed.is_err(){
            attempt.finish(Outcome::Rejected)?;
            return Err("deferred: API not submitted".into());
        }
        let result=transport.join().map_err(|_|format!("{UNKNOWN} API transport stopped"))?
            .map_err(|_|format!("{UNKNOWN} API dispatch failed"))?;
        record_elapsed(start);
        Ok((attempt,result))
    })?;
    let result=match result {
        Ok(r) if r.status()==200=>r.into_string().map_err(|_|format!("{UNKNOWN} incomplete API response")),
        Ok(r)=>Err(http_failure(r.status())),
        Err(ureq::Error::Status(code,_))=>Err(http_failure(code)),
        Err(_)=>Err(format!("{UNKNOWN} API transport failed"))
    };
    let state=match &result{
        Err(e) if outcome_unknown(e)=>Outcome::Unknown,
        Err(_)=>Outcome::Rejected,
        Ok(_)=>Outcome::Received
    };
    attempt.finish(state).map_err(|_|format!("{UNKNOWN} cannot confirm API charge"))?;
    let resp_str=result?;
    let d: Value = serde_json::from_str(&resp_str).map_err(|_| format!("{UNKNOWN} invalid API response"))?;
    let (txt, ti, to) = match spec.style.as_str() {
        "anthropic" => (d["content"].as_array().map(|a| a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("")).unwrap_or_default(), d["usage"]["input_tokens"].as_u64(), d["usage"]["output_tokens"].as_u64()),
        "gemini" => (d["candidates"][0]["content"]["parts"].as_array().map(|a| a.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("")).unwrap_or_default(), d["usageMetadata"]["promptTokenCount"].as_u64(), d["usageMetadata"]["candidatesTokenCount"].as_u64()),
        _ => (d["choices"][0]["message"]["content"].as_str().unwrap_or("").into(), d["usage"]["prompt_tokens"].as_u64(), d["usage"]["completion_tokens"].as_u64()),
    };
    if txt.trim().is_empty() { Err(format!("{UNKNOWN} empty content from {}", spec.style)) } else { Ok((txt, ti, to)) }
}

fn build_cli_text_argv(cli_path: &str, prompt_file: &Path, prompt: &str, model_override: &str) -> (Vec<String>, bool) {
    let kind = cli_kind_and_probe(cli_path).0;
    let model = if !model_override.is_empty() { model_override.into() } else { match kind.as_str() { "grok" => "grok-4.6".into(), "claude" => "opus".into(), _ => String::new() } };
    let mut a = vec![cli_path.to_string()];
    let push_m = |v: &mut Vec<String>, flag: &str| if !model.is_empty() { v.push(flag.into()); v.push(model.clone()); };
    match kind.as_str() {
        "codex" => { a.extend(["exec", "--skip-git-repo-check", "--sandbox", "read-only", "-c", "mcp_servers={}"].map(String::from)); push_m(&mut a, "-m"); a.push("-".into()); (a, true) }
        "claude" => { a.extend(["--print", "--tools", "", "--output-format", "text", "--no-session-persistence", "--strict-mcp-config"].map(String::from)); push_m(&mut a, "--model"); if prompt.len() > 8000 { (a, true) } else { a.push(prompt.into()); (a, false) } }
        "grok" => { push_m(&mut a, "--model"); a.extend(["--prompt-file".into(), prompt_file.to_string_lossy().into(), "--max-turns".into(), "1".into(), "--cwd".into(), prompt_file.parent().unwrap_or_else(|| Path::new(".")).to_string_lossy().into()]); (a, false) }
        "opencode" => { a.extend(["run".into(), prompt.into()]); (a, false) }
        "pi" => { a.extend(["--print", "--no-tools", "--no-session", "--no-context-files", "--no-skills", "--no-mcp"].map(String::from)); push_m(&mut a, "--model"); a.push(prompt.into()); (a, false) }
        "antigravity" => {
            a.extend(["--disable-slash-commands", "--output-format", "text", "--sandbox"].map(String::from));
            if model.is_empty() { a.extend(["--effort".into(), "low".into()]); } else { push_m(&mut a, "--model"); }
            a.extend(["-p".into(), prompt.into()]);
            (a, false)
        }
        _ => { a.extend(["--print".into(), prompt.into()]); (a, false) }
    }
}

pub(crate) fn parse_pi_models_output(raw: &str) -> Vec<String> {
    let mut all = Vec::new();
    for s in raw.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("provider") && !s.starts_with("---")) {
        let mut ps = s.split_whitespace();
        if let (Some(p), Some(m)) = (ps.next(), ps.next()) { let f = format!("{p}/{m}"); if !all.contains(&f) { all.push(f); } }
    }
    const PREF: &[&str] = &["gemini-app/gemini-hydrogen", "gemini-app/gemini-auto", "gemini-app/gemini-carbon", "cursor/default", "cursor/claude-sonnet-5-5", "cursor/gpt-5.6-sol", "openai/gpt-4.1", "anthropic/claude-sonnet-4"];
    let mut ranked: Vec<String> = PREF.iter().filter(|p| all.iter().any(|m| m == *p)).map(|p| (*p).into()).collect();
    for m in &all { if !m.starts_with("xai/") && !ranked.contains(m) { ranked.push(m.clone()); } }
    for m in all { if !ranked.contains(&m) { ranked.push(m); } }
    ranked
}

pub(crate) fn select_pi_fallback_models(primary: &str, available: &[String], max_extra: usize) -> Vec<String> {
    if max_extra == 0 { return Vec::new(); }
    let prim = primary.trim();
    let prim_prov = prim.split('/').next().unwrap_or("");
    let mut seen_provs = Vec::new();
    if !prim_prov.is_empty() { seen_provs.push(prim_prov.to_string()); }
    let mut out = Vec::new();
    for m in available {
        if m == prim || out.contains(m) { continue; }
        let prov = m.split('/').next().unwrap_or("");
        if !prov.is_empty() && !seen_provs.iter().any(|p| p == prov) {
            seen_provs.push(prov.to_string());
            out.push(m.clone());
            if out.len() >= max_extra { return out; }
        }
    }
    for m in available {
        if m == prim || out.contains(m) { continue; }
        out.push(m.clone());
        if out.len() >= max_extra { break; }
    }
    out
}

pub(crate) fn pi_output_looks_like_error(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() { return true; }
    if t.contains('{') && (t.contains("\"decisions\"") || t.contains("\"items\"") || t.contains("\"skill_actions\"")) { return false; }
    let low = t.to_lowercase();
    t.chars().count() <= 800 && (low.starts_with("error:") || [
        "api error (", "api error:", "unable to connect to api", "connectionrefused",
        "hit your usage limit", "run out of credits", "insufficient_quota", "billing",
        "authentication failed", "unauthorized", "rate limit",
        "failed verification", "non_monotonic", "timed out", "request timeout",
    ].iter().any(|n| low.contains(n)))
}

enum CliCallOutcome { Ok(String), Deferred(String), Failed(String) }

// A worker handles one synchronous request at a time. Exclude discovery and lock waits.
thread_local! {
    static REQUEST_TIMING: std::cell::Cell<(usize, u64)> = const { std::cell::Cell::new((0, 0)) };
}
pub(crate) fn request_timing() -> (usize, u64) {
    REQUEST_TIMING.get()
}
fn record_elapsed(start: Instant) {
    let (n, ms) = request_timing();
    REQUEST_TIMING.set((n + 1, ms + start.elapsed().as_millis() as u64));
}

fn cli_failure(text: &str) -> String {
    let msg = text.trim().to_ascii_lowercase();
    if !msg.contains('\n') && !msg.contains("timeout") && !msg.contains("timed out") {
        if msg.ends_with("native response failed verification: [non_monotonic_native_response]") {
            return "NON_MONOTONIC_NATIVE_RESPONSE".into();
        }
        if msg.contains("connectionrefused") || msg.starts_with("connection refused") {
            return "CLI connection refused".into();
        }
        if msg.contains("model")
            && (msg.contains("not supported") || msg.contains("not found") || msg.contains("unknown model") || msg.contains("does not exist"))
        {
            return format!("{CLI_FAILED} CLI model not supported");
        }
        if ["authentication failed", "unauthorized", "rate limit", "insufficient_quota",
            "you have run out of credits", "you've hit your usage limit"].iter().any(|p| msg.starts_with(p))
            || [400, 401, 402, 403, 404, 413, 422, 429].iter().any(|n| msg.contains(&format!("api error ({n})"))) {
            return "CLI request rejected".into();
        }
    }
    format!("{CLI_FAILED} CLI did not return a verifiable result")
}

fn launch_checked(cmd:&mut Command,permit:Option<&Permit<'_>>)->Result<(Child,Attempt,Instant),String> {
    let (attempt,policy)=Attempt::reserve("cli",permit)?;
    let start=Instant::now();
    let launched=cmd.spawn();
    drop(policy);
    match launched {
        Ok(child)=>Ok((child,attempt,start)),
        Err(_)=>{attempt.finish(Outcome::Rejected)?;Err("CLI could not start".into())}
    }
}

pub(crate) fn pi_agent_dir() -> PathBuf {
    env::var("PI_CODING_AGENT_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".pi/agent"))
}

fn pi_model_uses_api_key(model: &str) -> bool {
    let agent_dir = pi_agent_dir();
    let trimmed = model.trim();
    let prov = if !trimmed.is_empty() {
        let Some((p, _)) = trimmed.split_once('/') else {
            // Bare model IDs or :thinking shorthands can resolve to paid api_key providers.
            return true;
        };
        p.trim().to_ascii_lowercase()
    } else {
        fs::read_to_string(agent_dir.join("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("defaultProvider").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()))
            .unwrap_or_default()
    };
    if prov.is_empty() { return true; }
    if matches!(
        prov.as_str(),
        "openai" | "anthropic" | "deepseek" | "openrouter" | "groq" | "moonshot" | "kimi"
            | "dashscope" | "zhipuai" | "glm" | "siliconflow" | "together" | "fireworks"
            | "mistral" | "cerebras" | "nvidia" | "perplexity" | "google" | "gemini" | "cursor"
    ) {
        return true;
    }
    fs::read_to_string(agent_dir.join("auth.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.as_object()?.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&prov))
                .and_then(|(_, p)| p.get("type"))
                .and_then(Value::as_str)
                .map(|t| t == "api_key")
        })
        .unwrap_or(false)
}

fn load_pi_auth_json() -> Option<Value> {
    fs::read_to_string(pi_agent_dir().join("auth.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

fn pi_model_oauth_expired(model: &str, auth: &Value) -> bool {
    let Some((p, _)) = model.trim().split_once('/') else { return false; };
    let prov = p.trim();
    if prov.is_empty() { return false; }
    let Some(entry) = auth.as_object().and_then(|m| {
        m.iter().find(|(k, _)| k.eq_ignore_ascii_case(prov)).map(|(_, v)| v)
    }) else { return false; };
    if !entry.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("oauth")) {
        return false;
    }
    let Some(exp) = ["expires", "expires_at", "expiresAt"]
        .into_iter()
        .find_map(|k| entry.get(k).and_then(Value::as_f64).filter(|&n| n > 0.0))
    else { return false; };
    let exp_secs = if exp > 1e12 { exp / 1000.0 } else { exp };
    exp_secs <= now_epoch_secs()
}

fn call_host_cli(vault: Option<&Path>, cli_path: &str, prompt: &str, step: &str, model_ov: &str, keys: &BTreeMap<String, String>, pinned: bool, permit:Option<&Permit<'_>>) -> CliCallOutcome {
    if !host_cli_on() { return CliCallOutcome::Deferred("deferred: agent CLI is disabled by LMEMORY_HOST_CLI=0".into()); }
    let _guard = {
        let wait_ms = if permit.is_some() { admission::channel_wait_ms().min(2_000) } else { 0 };
        let start = Instant::now();
        loop {
            match try_acquire_named_lock("cli") {
                Ok(Some(g)) => break g,
                Ok(None) if start.elapsed().as_millis() < u128::from(wait_ms) => std::thread::sleep(Duration::from_millis(50)),
                _ => return CliCallOutcome::Deferred("deferred: could not lock CLI usage counter".into()),
            }
        }
    };
    let (kind, _) = cli_kind_and_probe(cli_path);
    let open = circuit_open_until(cli_path);
    if open > 0.0 { return CliCallOutcome::Deferred(format!("deferred: {kind} CLI circuit open after repeated failures ({}s remaining)", ((open - now_epoch_secs()) as i64).max(1))); }
    let limit = host_cli_max();
    if admission::cli_occupied().map_or(true,|n|n>=limit) { return CliCallOutcome::Deferred(format!("deferred: today's {limit} calls through the agent's CLI are used up (LMEMORY_HOST_CLI_MAX)")); }
    let zero_paid_api = api_max() == Some(0);
    let explicit_pi_model = if kind == "pi" {
        (!model_ov.trim().is_empty()).then(|| model_ov.trim().to_string())
            .or_else(|| env::var("LMEMORY_PI_MODEL").ok().filter(|v| is_usable_value(v)).map(|v| v.trim().to_string()))
            .or_else(|| keys.get("LMEMORY_PI_MODEL").filter(|v| is_usable_value(v)).map(|v| v.trim().to_string()))
    } else {
        None
    };
    let has_explicit_pi_model = explicit_pi_model.is_some();
    let reuse_pi_model = kind == "pi"
        && (!pinned || !has_explicit_pi_model)
        && !crate::config::env_flag_on("LMEMORY_NO_MODEL_FALLBACK", false);
    // Keep one-request-per-batch steps free of in-call fallback retries while still reusing a warmed model.
    let allow_pi_fallback = reuse_pi_model && !matches!(step, "answer_cards" | "skills");
    let init_m = if kind == "pi" {
        explicit_pi_model
            .or_else(|| if reuse_pi_model { PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { None })
            .unwrap_or_default()
    } else { model_ov.into() };
    let mut attempts = vec![init_m.clone()];
    let mut fallbacks_loaded = false;
    let load_pi_fallbacks = |attempts: &mut Vec<String>, loaded: &mut bool, primary: &str| {
        if *loaded || kind != "pi" || !allow_pi_fallback {
            return;
        }
        *loaded = true;
        let mut cmd = Command::new(cli_path);
        cmd.arg("--list-models");
        for (k, v) in build_cli_env(keys) { cmd.env(k, v); }
        if let Some(o) = probe_output(&mut cmd).filter(|o| o.status.success()) {
            let mut avail = parse_pi_models_output(&String::from_utf8_lossy(&o.stdout));
            if zero_paid_api { avail.retain(|m| !pi_model_uses_api_key(m)); }
            if let Some(auth) = load_pi_auth_json() {
                avail.retain(|m| !pi_model_oauth_expired(m, &auth));
            }
            for fb in select_pi_fallback_models(primary, &avail, 2) {
                if !attempts.contains(&fb) { attempts.push(fb); }
            }
        }
    };
    let (env_p, ci, mut last_err) = (build_cli_env(keys), prompt.chars().count(), String::new());
    let tout: u64 = env::var("LMEMORY_CLI_TIMEOUT_SEC").ok().and_then(|s| s.trim().parse().ok()).filter(|&n| n >= 5).unwrap_or(90);

    let mut idx = 0usize;
    while idx < attempts.len() {
        let em = &attempts[idx];
        if kind == "pi" && zero_paid_api && pi_model_uses_api_key(em) {
            if !has_explicit_pi_model {
                load_pi_fallbacks(&mut attempts, &mut fallbacks_loaded, &init_m);
                if idx + 1 < attempts.len() { idx += 1; continue; }
            }
            return CliCallOutcome::Deferred("deferred: API request budget unavailable (LMEMORY_API_MAX)".into());
        }
        let tmp = env::temp_dir().join(format!("lmemory-llm-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        if let Err(e) = fs::create_dir_all(&tmp) { return CliCallOutcome::Failed(format!("tempdir failed: {e}")); }
        let pf = tmp.join("prompt.md");
        if let Err(e) = fs::write(&pf, prompt.as_bytes()) { let _ = fs::remove_dir_all(&tmp); return CliCallOutcome::Failed(format!("write prompt failed: {e}")); }
        let ((argv, on_stdin), started) = (build_cli_text_argv(cli_path, &pf, prompt, em), Local::now().format("%Y-%m-%dT%H:%M:%S").to_string());
        let mut cmd = Command::new(&argv[0]);
        let input = if on_stdin {
            match fs::File::open(&pf) {
                Ok(file) => Stdio::from(file),
                Err(_) => {
                    let _ = fs::remove_dir_all(&tmp);
                    return CliCallOutcome::Deferred("deferred: cannot open CLI input".into());
                }
            }
        } else {
            Stdio::null()
        };
        cmd.args(&argv[1..]).current_dir(&tmp).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(input);
        for (k, v) in &env_p { cmd.env(k, v); }
        let (child,attempt,submitted)=match launch_checked(&mut cmd,permit){
            Ok(started)=>started,
            Err(e)=>{
                if let Err(err)=fs::remove_dir_all(&tmp){eprintln!("cleanup: {err}");}
                return CliCallOutcome::Deferred(format!("deferred: {e}"));
            }
        };
        let res=wait_for_cli(child, tout).map(|o| (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        ));
        record_elapsed(submitted);
        let _ = fs::remove_dir_all(&tmp);
        match res {
            Ok((true, so, _)) if pi_output_looks_like_error(&so) => {
                last_err = cli_failure(&so);
            }
            Ok((true, so, _)) => {
                if kind == "pi" && allow_pi_fallback && !em.is_empty() { *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(em.clone()); }
                let co = so.chars().count();
                if attempt.finish(Outcome::Received).is_err(){
                    return CliCallOutcome::Failed(format!("{UNKNOWN} cannot confirm CLI quota"));
                }
                record_host_cli_call(vault, cli_path, step, &started, ci, co, true,&attempt.id); record_circuit(cli_path, None);
                record_usage_log("cli", Path::new(cli_path).file_name().map(|s| s.to_string_lossy()).unwrap_or_else(|| cli_path.into()).as_ref(), em, ci, co, None, None);
                return CliCallOutcome::Ok(so);
            }
            Ok((false, so, se)) => {
                let raw = if !se.trim().is_empty() { se.trim() } else { so.trim() };
                // Pi raises this local exception before invoking the model.
                // Other transport failures still require receipt reconciliation.
                if kind == "pi" && so.trim().is_empty()
                    && se.trim().starts_with("OAuth refresh failed for ") && !se.trim().contains('\n')
                {
                    let reason = "OAuth refresh failed before generation";
                    if attempt.finish(Outcome::Rejected).is_err(){return CliCallOutcome::Deferred("deferred: CLI quota reconciliation needed".into());}
                    record_host_cli_call(vault, cli_path, step, &started, ci, 0, false,&attempt.id);
                    record_circuit(cli_path, Some(reason));
                    return CliCallOutcome::Deferred(format!("deferred: {reason}"));
                }
                last_err = if !so.trim().is_empty() && !se.trim().is_empty() {
                    format!("{CLI_FAILED} mixed CLI output on failure")
                } else { cli_failure(raw) };
            }
            Err(e) => last_err = e,
        }
        let charge=if outcome_unknown(&last_err){Outcome::Unknown}else if last_err=="NON_MONOTONIC_NATIVE_RESPONSE"{Outcome::Received}else{Outcome::Rejected};
        if attempt.finish(charge).is_err(){return CliCallOutcome::Failed(format!("{UNKNOWN} cannot confirm CLI quota"));}
        record_host_cli_call(vault, cli_path, step, &started, ci, 0, false,&attempt.id);
        if !outcome_unknown(&last_err) {
            load_pi_fallbacks(&mut attempts, &mut fallbacks_loaded, &init_m);
            if idx + 1 < attempts.len() { idx += 1; continue; }
        }
        record_circuit(cli_path, Some(&last_err));
        return CliCallOutcome::Failed(last_err);
    }
    CliCallOutcome::Failed(if last_err.is_empty() { "CLI call failed".into() } else { last_err })
}

pub fn complete(vault: Option<&Path>, prompt: &str, step: &str, cli_ov: Option<&str>, model_ov: Option<&str>) -> Result<String, String> {
    complete_for_agent(vault, prompt, step, None, cli_ov, model_ov,None)
}

pub(crate) fn maintenance(vault:&Path,prompt:&str,step:&str,agent:Option<&str>,cli:Option<&str>,model:Option<&str>,
    request:&str,verify:&dyn Fn()->Result<(),String>)->Result<String,String>{
    let permit=Permit::Maintenance{request,verify};
    complete_for_agent(Some(vault),prompt,step,agent,cli,model,Some(&permit))
}

pub(crate) fn complete_for_agent(vault: Option<&Path>, prompt: &str, step: &str, agent_opt: Option<&str>, cli_ov: Option<&str>, model_ov: Option<&str>,permit:Option<&Permit<'_>>) -> Result<String, String> {
    let _channel = match permit {
        Some(Permit::Session(_)) => None,
        Some(Permit::Maintenance { .. }) => Some(admission::maintenance_channel(vault)?),
        None => Some((admission::channel()?, None)),
    };
    let prompt = crate::redact::redact_secrets_always(prompt);
    if let Some(v) = vault { move_page_keys(v); }
    let keys = collect_keys();
    let pin = channel_pin(cli_ov, &keys);
    let specs = api_specs_from_keys(&keys, pin);
    let mov = resolve_model_override(model_ov, &keys);
    let (mut errors, mut deferred) = (Vec::new(), None);
    // Jobs with one request per batch cannot reconcile a fallback provider.
    let allow_fallback = pin.is_none() && !matches!(step, "answer_cards" | "skills")
        && !crate::config::env_flag_on("LMEMORY_NO_MODEL_FALLBACK", false);
    let reuse_for = vault.filter(|_| allow_fallback && agent_opt.is_some())
        .map(crate::config::vault_state_dir);
    let lanes = model_lanes(agent_opt, pin, &keys, &specs, reuse_for.as_deref());
    for lane in lanes.take(if allow_fallback { usize::MAX } else { 1 }) {
        if let Lane::Api(spec) = lane {
            let Some(ak) = keys.get(&spec.name) else { continue; };
            let model = if !mov.is_empty() { mov.clone() } else {
                admission::before_catalog(&spec.name,permit).map_err(|e|format!("deferred: {e}"))?;
                let mut locked = LOCKED_MODELS.lock().unwrap_or_else(|e| e.into_inner());
                locked.get(&spec.name).cloned().unwrap_or_else(|| { let ch = lock_flagship(&fetch_catalog_ids(spec, ak), &spec.default_model); locked.insert(spec.name.clone(), ch.clone()); ch })
            };
            let reply = call_http_provider(spec, ak, &model, &prompt,permit);
            match reply {
                Ok((txt, ti, to)) => { record_usage_log("api", &spec.name, &model, prompt.chars().count(), txt.chars().count(), ti, to); return Ok(txt); }
                Err(e) if outcome_unknown(&e) || e.starts_with("deferred:") => return Err(e),
                Err(e) => errors.push(format!("api:{}: {}", spec.name, e.chars().take(160).collect::<String>())),
            }
        } else if let Lane::Cli(path) = lane {
            match call_host_cli(vault, &path.to_string_lossy(), &prompt, step, &mov, &keys, pin.is_some(),permit) {
                CliCallOutcome::Ok(t) => {
                    if let Some(scope) = reuse_for {
                        *CACHED_AUTO_CLI.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(WorkingCli { vault: scope, path, at: Instant::now() });
                    }
                    return Ok(t);
                }
                CliCallOutcome::Deferred(m) => deferred = Some(m),
                CliCallOutcome::Failed(e) if outcome_unknown(&e) => return Err(e),
                CliCallOutcome::Failed(e) => errors.push(format!("cli: {}", e.chars().take(160).collect::<String>())),
            }
        }
    }
    if !errors.is_empty() { Err(format!("all model channels failed: {}", errors.join(" | "))) }
    else if let Some(d) = deferred { Err(d) }
    else if pin.is_some() { Err("skipped: selected model channel is unavailable or disabled".into()) }
    else { Err(format!("skipped: no API key and no logged-in CLI; set a *_API_KEY or log in one of: {}", PATH_NAMES.join(", "))) }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*KEY_LINE_RE, &*NAMED_LINE_RE, &*LIST_BULLET_RE, &*KNOWN_KEY_RE, &*LABEL_KEY_RE] { let _ = re.as_str(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Native subprocess entry for the existing four-process test_cli_budget.py.
    #[test]
    fn cli_budget_probe() {
        let _serial=crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut guard=crate::tests::TestEnvGuard::new();
        let local=env::temp_dir().join(format!("lmemory-cli-budget-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        let runner=env::var("LMEMORY_BUDGET_TEST_EXECUTABLE").unwrap_or_else(|_|{
            guard.set("LMEMORY_STATE_DIR",local.to_string_lossy().into_owned());
            guard.set("LMEMORY_HOST_CLI_MAX","1");
            "rustc".into()
        });
        let _cli=crate::config::acquire_named_lock("cli").unwrap();
        let at=Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        match launch_checked(Command::new(&runner).arg("--version").stdout(Stdio::null()),None){
            Ok((mut child,attempt,_))=>{
                assert!(child.wait().unwrap().success());
                attempt.finish(Outcome::Received).unwrap();
                record_host_cli_call(None,&runner,"version",&at,0,0,true,&attempt.id);
                assert_eq!(admission::cli_occupied().unwrap(),1);
            }
            Err(e) if e=="daily cli request limit reached"=>std::process::exit(10),
            Err(e)=>panic!("{e}"),
        }
        drop(_cli);
        if state_dir()==local {fs::remove_dir_all(local).unwrap();}
    }

    #[cfg(unix)]
    #[test]
    fn large_cli_output_drains_before_waiting_for_exit() {
        let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("CHANGELOG.md");
        let child = Command::new("/bin/cat").stdin(fs::File::open(&input).unwrap())
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let output = wait_for_cli(child, 5).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, fs::read(input).unwrap());
    }

    #[test]
    fn prefer_source_until_rejected_then_reuse_working_cli_once() {
        let source = PathBuf::from("pi");
        let working = PathBuf::from("agy");
        let (first, fallback) = preferred_clis(Some(source.clone()), Some(&working), false);
        assert_eq!(first.as_ref(), Some(&source));
        assert_eq!(fallback.as_ref(), Some(&working));
        let (first, fallback) = preferred_clis(Some(source.clone()), Some(&working), true);
        assert_eq!(first.as_ref(), Some(&working));
        assert_eq!(fallback.as_ref(), Some(&source));
        assert_eq!(preferred_clis(Some(source.clone()), Some(&source), false), (Some(source.clone()), None));
        assert_eq!(preferred_clis(Some(source.clone()), None, true), (Some(source), None));
    }

    #[test]
    fn model_selector_is_exclusive_before_deduplication() {
        let mut keys = BTreeMap::from([
            ("LMEMORY_WRITER".into(), "pi".into()),
            ("LMEMORY_LEARN_CLI".into(), "claude".into()),
        ]);
        for &(name, ..) in CHAT_SPECS {
            let selector = format!("api:{name}");
            assert!(valid_selector(&selector));
            // This checks names alone. No credentials or service probes are needed.
            keys.insert(name.to_string(), String::new());
            let specs = api_specs_from_keys(&keys, channel_pin(Some(&selector), &keys));
            assert_eq!(specs.len(), 1);
            assert_eq!(specs[0].name, name);
        }
        assert_eq!(channel_pin(None, &keys), Some("claude"));
        assert_eq!(channel_pin(Some("auto"), &keys), None);
        assert_eq!(channel_pin(Some("agy"), &keys), Some("agy"));
        keys.remove("LMEMORY_LEARN_CLI");
        assert_eq!(channel_pin(None, &keys), Some("pi"));
        for name in ["", "api:", "api:LMEMORY_WRITER", "OPENAI_API_KEY", "claude\npi"] {
            assert!(!valid_selector(name));
            assert!(api_specs_from_keys(&keys, channel_pin(Some(name), &keys)).is_empty());
        }
        assert!(api_specs_from_keys(&keys, Some("pi")).is_empty());
        assert!(pinned_cli("pi", false, &keys).is_none());
        assert!(valid_selector("~/bin/claude"));
    }

    #[test]
    fn unconfirmed_outcomes_must_not_fall_back() {
        for code in [408, 500, 502, 503, 504] { assert!(outcome_unknown(&http_failure(code))); }
        for code in [400, 401, 402, 403, 404, 413, 422, 429] { assert!(!outcome_unknown(&http_failure(code))); }
        assert!(!outcome_unknown(&cli_failure("")) && is_cli_failure(&cli_failure("")));
        assert!(!outcome_unknown(&cli_failure("CLI timed out")) && is_cli_failure(&cli_failure("CLI timed out")));
        assert!(!outcome_unknown(&cli_failure("API Error: Unable to connect to API (ConnectionRefused)")));
    }

    #[test]
    fn test_pi_and_agy_probe_and_confinement() {
        assert_eq!(cli_kind_and_probe("/opt/homebrew/bin/pi"), ("pi".into(), Some(vec!["--list-models".into()])));
        assert_eq!(cli_kind_and_probe("/usr/local/bin/agy"), ("antigravity".into(), Some(vec!["models".into()])));
        let empty = BTreeMap::new();
        assert_eq!(gate_cli_probe("pi:ok", false, &empty), "pi:ok");
        assert_eq!(gate_cli_probe("antigravity:ok", false, &empty), "antigravity:ok");
        assert_eq!(gate_cli_probe("codex:ok", false, &empty), "codex:reads-account");
        assert_eq!(gate_cli_probe("codex:ok", true, &empty), "codex:ok");
    }

    #[test]
    fn test_pi_and_agy_readonly_argv() {
        let p = Path::new("/tmp/prompt.md");
        let (pa, ps) = build_cli_text_argv("/opt/homebrew/bin/pi", p, "hello", "gemini-app/gemini-hydrogen");
        assert!(!ps);
        assert_eq!(pa, vec!["/opt/homebrew/bin/pi", "--print", "--no-tools", "--no-session", "--no-context-files", "--no-skills", "--no-mcp", "--model", "gemini-app/gemini-hydrogen", "hello"]);
        let (aa, as_) = build_cli_text_argv("/usr/local/bin/agy", p, "hello", "gemini-4-hydrogen-low");
        assert!(!as_);
        assert_eq!(aa, vec!["/usr/local/bin/agy", "--disable-slash-commands", "--output-format", "text", "--sandbox", "--model", "gemini-4-hydrogen-low", "-p", "hello"]);
        let (ad, ads) = build_cli_text_argv("/usr/local/bin/agy", p, "hello", "");
        assert!(!ads);
        assert_eq!(ad, vec!["/usr/local/bin/agy", "--disable-slash-commands", "--output-format", "text", "--sandbox", "--effort", "low", "-p", "hello"]);
    }

    #[test]
    fn test_pi_models_parser_and_error_detector() {
        let sample = "provider    model              context  max-out  thinking  images\nxai         grok-4.6           500K     500K     yes       yes\ncursor      default            200K     64K      yes       yes\ngemini-app  gemini-hydrogen    512K     16.4K    yes       yes\n";
        assert_eq!(parse_pi_models_output(sample), vec!["gemini-app/gemini-hydrogen", "cursor/default", "xai/grok-4.6"]);
        assert!(pi_output_looks_like_error("xai API error (402): 402 \"You have run out of credits\""));
        assert!(pi_output_looks_like_error("API Error: Unable to connect to API (ConnectionRefused)"));
        assert!(pi_output_looks_like_error("cli: Native response failed verification: [NON_MONOTONIC_NATIVE_RESPONSE]"));
        assert!(!pi_output_looks_like_error("{\"decisions\": [{\"entity\": \"db\", \"val\": \"no fk\", \"old\": \"\", \"ts\": \"10:00\"}]}"));
        assert!(!pi_output_looks_like_error("{\"items\": [{\"kind\": \"decision\", \"value\": \"ok\"}], \"skill_actions\": []}"));
        let all_models = vec![
            "gemini-app/gemini-hydrogen".into(),
            "gemini-app/gemini-auto".into(),
            "gemini-app/gemini-carbon".into(),
            "cursor/default".into(),
        ];
        assert_eq!(
            select_pi_fallback_models("gemini-app/gemini-hydrogen", &all_models, 2),
            vec!["cursor/default".to_string(), "gemini-app/gemini-auto".to_string()]
        );
        assert_eq!(
            select_pi_fallback_models("", &all_models, 2),
            vec!["gemini-app/gemini-hydrogen".to_string(), "cursor/default".to_string()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_call_host_cli_pi_lazy_cross_provider_fallback_and_disable_flag() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let base = env::temp_dir().join(format!("lmemory-pi-fb-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(7)));
        let _ = fs::remove_dir_all(&base);
        let state = base.join("state");
        fs::create_dir_all(&state).unwrap();
        let mock_pi = base.join("pi");
        let log_file = base.join("calls.log");
        fs::write(
            &mock_pi,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  *--list-models*)\n    printf 'provider    model              context  max-out  thinking  images\\ngemini-app  gemini-hydrogen    512K     16.4K    yes       yes\\ncursor      default            200K     64K      yes       yes\\n'\n    exit 0\n    ;;\n  *gemini-app/gemini-hydrogen*)\n    echo 'Native response failed verification: [NON_MONOTONIC_NATIVE_RESPONSE]'\n    exit 0\n    ;;\n  *cursor/default*)\n    echo '{{\"items\":[{{\"kind\":\"decision\",\"value\":\"fallback ok\"}}],\"skill_actions\":[]}}'\n    exit 0\n    ;;\nesac\nexit 1\n",
                log_file.display()
            ),
        ).unwrap();
        fs::set_permissions(&mock_pi, fs::Permissions::from_mode(0o755)).unwrap();

        let empty_env = base.join("empty.env");
        fs::write(&empty_env, "").unwrap();
        _env.set("LMEMORY_KEYS_ENV", &empty_env);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_HOST_CLI", "1");
        _env.set("LMEMORY_HOST_CLI_MAX", "20");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.remove("LMEMORY_NO_MODEL_FALLBACK");

        let pi_str = mock_pi.to_string_lossy().into_owned();
        let keys = BTreeMap::new();
        // 1) Explicit primary model fails with NON_MONOTONIC_NATIVE_RESPONSE -> lazy-loads --list-models and succeeds via cursor/default
        match call_host_cli(None, &pi_str, "reflect prompt", "distill", "gemini-app/gemini-hydrogen", &keys, false,None) {
            CliCallOutcome::Ok(txt) => assert!(txt.contains("fallback ok"), "txt={txt}"),
            CliCallOutcome::Deferred(m) => panic!("unexpected deferred: {m}"),
            CliCallOutcome::Failed(e) => panic!("expected fallback success, got failed: {e}"),
        }
        let logged = fs::read_to_string(&log_file).unwrap();
        assert!(logged.contains("--list-models") && logged.contains("cursor/default"), "logged={logged}");

        // Explicit CLI selection prohibits switching even when global fallback is enabled.
        for &(name, ..) in CHAT_SPECS { _env.remove(name); }
        let result = complete_for_agent(None, "reflect prompt", "distill", Some("pi"), Some(&pi_str), Some("gemini-app/gemini-hydrogen"),None);
        assert!(result.unwrap_err().contains("NON_MONOTONIC_NATIVE_RESPONSE"));
        let pinned_log = fs::read_to_string(&log_file).unwrap();
        let calls = pinned_log.strip_prefix(&logged).unwrap();
        assert_eq!(calls.lines().count(), 1);
        assert!(calls.contains("gemini-app/gemini-hydrogen"));

        // 2) With LMEMORY_NO_MODEL_FALLBACK=1, primary failure must NOT load or try fallback models
        let _ = fs::remove_file(&log_file);
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        _env.set("LMEMORY_NO_MODEL_FALLBACK", "1");
        match call_host_cli(None, &pi_str, "reflect prompt", "distill", "gemini-app/gemini-hydrogen", &keys, false,None) {
            CliCallOutcome::Failed(e) => assert!(e.contains("NON_MONOTONIC_NATIVE_RESPONSE"), "e={e}"),
            other => panic!("expected failure when fallback disabled, got {}", match other { CliCallOutcome::Ok(s) => s, CliCallOutcome::Deferred(s) => s, CliCallOutcome::Failed(s) => s }),
        }
        let logged_no_fb = fs::read_to_string(&log_file).unwrap();
        assert!(!logged_no_fb.contains("--list-models") && !logged_no_fb.contains("cursor/default"), "logged_no_fb={logged_no_fb}");

        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_pi_pinned_fallback_zero_paid_filter_and_maintenance_channel() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let base = env::temp_dir().join(format!("lmemory-pi-zero-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(9)));
        let _ = fs::remove_dir_all(&base);
        let state = base.join("state");
        let pi_dir = base.join("pi-agent");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&pi_dir).unwrap();
        fs::write(pi_dir.join("settings.json"), r#"{"defaultProvider":"openai-codex","defaultModel":"gpt-6.2-sol"}"#).unwrap();
        fs::write(pi_dir.join("auth.json"), r#"{"cursor":{"type":"api_key"},"openai-codex":{"type":"oauth"},"gemini-app":{"type":"oauth"}}"#).unwrap();

        let mock_pi = base.join("pi");
        let log_file = base.join("calls.log");
        fs::write(
            &mock_pi,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  *--list-models*)\n    printf 'provider    model          context  max-out  thinking  images\\ncursor      default        200K     64K      no        yes\\nopenai      gpt-4.1        128K     16K      no        no\\ngemini-app  gemini-auto    128K     8.2K     no        yes\\n'\n    exit 0\n    ;;\n  *--model\\ gemini-app/gemini-auto*)\n    case \"$*\" in\n      *--no-context-files*--no-skills*--no-mcp*) echo '{{\"P1\":[]}}'; exit 0 ;;\n      *) echo 'missing isolation flags' >&2; exit 2 ;;\n    esac\n    ;;\n  *--model\\ cursor/default*|*--model\\ openai/gpt-4.1*)\n    echo 'paid model must not be called' >&2\n    exit 9\n    ;;\n  *)\n    echo \"Codex error: The 'gpt-6.2-sol' model is not supported when using Codex with a ChatGPT account.\" >&2\n    exit 1\n    ;;\nesac\n",
                log_file.display()
            ),
        ).unwrap();
        fs::set_permissions(&mock_pi, fs::Permissions::from_mode(0o755)).unwrap();

        let empty_env = base.join("empty.env");
        fs::write(&empty_env, "").unwrap();
        _env.set("LMEMORY_KEYS_ENV", &empty_env);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("PI_CODING_AGENT_DIR", &pi_dir);
        _env.set("LMEMORY_HOST_CLI", "1");
        _env.set("LMEMORY_HOST_CLI_MAX", "20");
        _env.set("LMEMORY_API_MAX", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.remove("LMEMORY_NO_MODEL_FALLBACK");
        _env.remove("LMEMORY_PI_MODEL");
        _env.remove("LMEMORY_LEARN_MODEL");
        for &(name, ..) in CHAT_SPECS { _env.remove(name); }

        assert!(cli_failure("Codex error: The 'gpt-6.2-sol' model is not supported when using Codex with a ChatGPT account.").contains("CLI model not supported"));
        assert!(pi_model_uses_api_key("cursor/default"));
        assert!(pi_model_uses_api_key("openai/gpt-4.1"));
        assert!(pi_model_uses_api_key("openai/gpt-4.1:high"));
        assert!(pi_model_uses_api_key("OpenAI / gpt-4.1"));
        assert!(pi_model_uses_api_key("gpt-4.1"));
        assert!(pi_model_uses_api_key("sonnet:high"));
        assert!(!pi_model_uses_api_key("gemini-app/gemini-auto"));
        assert!(!pi_model_uses_api_key(""));

        // Case-insensitive auth.json provider lookup + missing defaultProvider fails closed.
        let mixed_dir = base.join("pi-mixed");
        fs::create_dir_all(&mixed_dir).unwrap();
        fs::write(mixed_dir.join("auth.json"), r#"{"CustomPaid":{"type":"api_key"}}"#).unwrap();
        _env.set("PI_CODING_AGENT_DIR", &mixed_dir);
        assert!(pi_model_uses_api_key("custompaid/m1"));
        assert!(pi_model_uses_api_key(""));
        _env.set("PI_CODING_AGENT_DIR", &pi_dir);

        let pi_str = mock_pi.to_string_lossy().into_owned();
        // Pinned --cli pi without explicit model falls back to zero-paid gemini-app/gemini-auto.
        let r1 = complete_for_agent(None, "prompt", "daily_evolution", None, Some(&pi_str), None, None).unwrap();
        assert!(r1.contains("\"P1\":[]"), "r1={r1}");
        let log1 = fs::read_to_string(&log_file).unwrap();
        assert!(log1.contains("gemini-app/gemini-auto") && !log1.contains("--model cursor/") && !log1.contains("--model openai/"), "log1={log1}");

        // Subsequent answer_cards and skills steps reuse PI_WORKING_MODEL directly without hitting default failure.
        for step in ["answer_cards", "skills"] {
            let before_len = fs::read_to_string(&log_file).unwrap().len();
            let r = complete_for_agent(None, "prompt", step, None, Some(&pi_str), None, None).unwrap();
            assert!(r.contains("\"P1\":[]"), "step={step} r={r}");
            let delta = &fs::read_to_string(&log_file).unwrap()[before_len..];
            assert_eq!(delta.lines().count(), 1, "step={step} delta={delta}");
            assert!(delta.contains("gemini-app/gemini-auto"), "step={step} delta={delta}");
        }

        // Explicit api_key model is blocked under LMEMORY_API_MAX=0 without launching pi (even unpinned).
        let before_len = fs::read_to_string(&log_file).unwrap().len();
        let err = complete_for_agent(None, "prompt", "daily_evolution", None, Some(&pi_str), Some("cursor/default"), None).unwrap_err();
        assert!(err.contains("LMEMORY_API_MAX"), "err={err}");
        assert_eq!(fs::read_to_string(&log_file).unwrap().len(), before_len);
        _env.set("LMEMORY_PI_MODEL", "cursor/default");
        match call_host_cli(None, &pi_str, "prompt", "daily_evolution", "", &BTreeMap::new(), false, None) {
            CliCallOutcome::Deferred(msg) => assert!(msg.contains("LMEMORY_API_MAX"), "msg={msg}"),
            _ => panic!("expected explicit api_key LMEMORY_PI_MODEL to defer"),
        }
        _env.remove("LMEMORY_PI_MODEL");
        assert_eq!(fs::read_to_string(&log_file).unwrap().len(), before_len);

        // Cold answer_cards must NOT invoke --list-models fallback retries.
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let cold_err = complete_for_agent(None, "prompt", "answer_cards", None, Some(&pi_str), None, None).unwrap_err();
        assert!(cold_err.contains("CLI model not supported"), "cold_err={cold_err}");
        let cold_delta = &fs::read_to_string(&log_file).unwrap()[before_len..];
        assert_eq!(cold_delta.lines().count(), 1, "cold_delta={cold_delta}");
        assert!(!cold_delta.contains("--list-models"), "cold_delta={cold_delta}");

        // maintenance_channel waits for model-channel lock to clear and returns (lock, Some(turn)).
        _env.remove("LMEMORY_NO_QUERY_LOG");
        _env.remove("LMEMORY_NO_CAPTURE");
        _env.remove("ZEROGROK_CHILD_RUN");
        _env.set("LMEMORY_CHANNEL_WAIT_MS", "600");
        let holder = crate::config::acquire_named_lock("model-channel").unwrap();
        let jh = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(holder);
        });
        let (_mc_lock, turn) = admission::maintenance_channel(None).unwrap();
        assert!(turn.is_some());
        jh.join().unwrap();

        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_pi_fallback_skips_expired_oauth_providers() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let base = env::temp_dir().join(format!("lmemory-pi-exp-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(11)));
        let _ = fs::remove_dir_all(&base);
        let state = base.join("state");
        let pi_dir = base.join("pi-agent");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&pi_dir).unwrap();
        let now_s = now_epoch_secs();
        let past_ms = ((now_s - 3600.0) * 1000.0) as u64;
        let past_s = (now_s - 3600.0) as u64;
        let future_ms = ((now_s + 86_400.0) * 1000.0) as u64;
        fs::write(
            pi_dir.join("auth.json"),
            format!(
                r#"{{"Google-AI-Ultra":{{"type":"oauth","expires":{past_ms}}},"xai":{{"type":"oauth","expires":{past_s}}},"openai-codex":{{"type":"oauth","expires":{future_ms}}},"no-exp":{{"type":"oauth"}},"cursor":{{"type":"api_key","expires":{past_ms}}},"null-exp-expired":{{"type":"oauth","expires":null,"expires_at":{past_ms}}},"zero-exp-expired":{{"type":"oauth","expires":0,"expiresAt":{past_s}}},"null-exp-valid":{{"type":"oauth","expires":null,"expires_at":{future_ms}}}}}"#
            ),
        ).unwrap();
        _env.set("PI_CODING_AGENT_DIR", &pi_dir);

        let auth = load_pi_auth_json().unwrap();
        assert!(pi_model_oauth_expired("google-ai-ultra/gemini-3.5-flash-lite", &auth));
        assert!(pi_model_oauth_expired("xai/grok-4.6", &auth));
        assert!(pi_model_oauth_expired("null-exp-expired/model-a", &auth));
        assert!(pi_model_oauth_expired("zero-exp-expired/model-a", &auth));
        assert!(!pi_model_oauth_expired("null-exp-valid/model-a", &auth));
        assert!(!pi_model_oauth_expired("openai-codex/gpt-5.6-luna", &auth));
        assert!(!pi_model_oauth_expired("no-exp/model-a", &auth));
        assert!(!pi_model_oauth_expired("cursor/default", &auth));
        assert!(!pi_model_oauth_expired("antigravity/gemini-helium", &auth));
        assert!(!pi_model_oauth_expired("bare-model", &auth));

        let mock_pi = base.join("pi");
        let log_file = base.join("calls.log");
        fs::write(
            &mock_pi,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  *--list-models*)\n    printf 'provider         model                   context  max-out  thinking  images\\nantigravity      gemini-helium           1M       65.5K    yes       yes\\ngoogle-ai-ultra  gemini-3.5-flash-lite   1M       65.5K    yes       yes\\nopenai-codex     gpt-5.6-luna            500K     128K     yes       yes\\ncursor           default                 200K     64K      no        yes\\n'\n    exit 0\n    ;;\n  *antigravity/gemini-helium*)\n    echo 'CLI bridge error' >&2; exit 1\n    ;;\n  *openai-codex/gpt-5.6-luna*)\n    echo '{{\"items\":[],\"skill_actions\":[]}}'; exit 0\n    ;;\n  *google-ai-ultra/gemini-3.5-flash-lite*)\n    echo 'OAuth refresh failed for google-ai-ultra' >&2; exit 1\n    ;;\n  *cursor/default*)\n    echo 'paid model must not be called' >&2; exit 9\n    ;;\nesac\nexit 1\n",
                log_file.display()
            ),
        ).unwrap();
        fs::set_permissions(&mock_pi, fs::Permissions::from_mode(0o755)).unwrap();

        let empty_env = base.join("empty.env");
        fs::write(&empty_env, "").unwrap();
        _env.set("LMEMORY_KEYS_ENV", &empty_env);
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_HOST_CLI", "1");
        _env.set("LMEMORY_HOST_CLI_MAX", "20");
        _env.set("LMEMORY_API_MAX", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        _env.remove("LMEMORY_NO_MODEL_FALLBACK");
        _env.remove("LMEMORY_PI_MODEL");

        let pi_str = mock_pi.to_string_lossy().into_owned();
        let keys = BTreeMap::new();
        match call_host_cli(None, &pi_str, "prompt", "distill", "antigravity/gemini-helium", &keys, false, None) {
            CliCallOutcome::Ok(txt) => assert!(txt.contains("\"items\":[]"), "txt={txt}"),
            other => panic!("expected codex fallback ok, got {}", match other { CliCallOutcome::Ok(s) => s, CliCallOutcome::Deferred(s) => s, CliCallOutcome::Failed(s) => s }),
        }
        let logged = fs::read_to_string(&log_file).unwrap();
        assert!(logged.contains("openai-codex/gpt-5.6-luna"), "logged={logged}");
        assert!(!logged.contains("google-ai-ultra/") && !logged.contains("cursor/default"), "logged={logged}");

        // Explicit primary model is NOT blocked by fallback-only expired-OAuth filter.
        let _ = fs::remove_file(&log_file);
        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        _env.set("LMEMORY_NO_MODEL_FALLBACK", "1");
        match call_host_cli(None, &pi_str, "prompt", "distill", "google-ai-ultra/gemini-3.5-flash-lite", &keys, false, None) {
            CliCallOutcome::Deferred(msg) => assert!(msg.contains("OAuth refresh failed"), "msg={msg}"),
            other => panic!("expected explicit primary invocation to hit oauth error, got {}", match other { CliCallOutcome::Ok(s) => s, CliCallOutcome::Deferred(s) => s, CliCallOutcome::Failed(s) => s }),
        }
        assert!(fs::read_to_string(&log_file).unwrap().contains("google-ai-ultra/gemini-3.5-flash-lite"));

        *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = fs::remove_dir_all(&base);
    }
}
