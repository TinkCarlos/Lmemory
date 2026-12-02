use crate::config::{acquire_named_lock, atomic_write, expand_tilde, home_dir, keys_file, state_dir};
use crate::zones;
use chrono::Local;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const HOST_LOG_PAGE: &str = "90 系统文件/自动化/订阅调用记录.md";
pub(crate) const HOST_CLI_MAX_DEFAULT: usize = 30;
const CIRCUIT_WINDOW_SECS: f64 = 900.0;
const CIRCUIT_COOLDOWN_SECS: f64 = 900.0;
const CIRCUIT_THRESHOLD: usize = 2;
const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const PENDING_PREFIX: &str = "LMEMORY_PENDING_KEY_";

pub(crate) const NEEDS_MODEL: &[&str] = &[
    "会话提炼（定了什么、改了什么）",
    "经验卡的模型抽取",
    "主题档案整合",
    "问答卡",
    "触发词提议",
    "claude-mem 导入的提炼",
    "技能起草",
];

const PLACEHOLDERS: &[&str] = &[
    "YOUR_",
    "CHANGE_ME",
    "REPLACE",
    "TODO",
    "SK-YOUR",
    "PASTE_",
];

pub const CHAT_SPECS: &[(&str, &str, &str, &str)] = &[
    (
        "DEEPSEEK_API_KEY",
        "https://api.deepseek.com/chat/completions",
        "deepseek-reasoner",
        "openai",
    ),
    (
        "OPENAI_API_KEY",
        "https://api.openai.com/v1/chat/completions",
        "gpt-4.1",
        "openai",
    ),
    (
        "ANTHROPIC_API_KEY",
        "https://api.anthropic.com/v1/messages",
        "claude-opus-4-6",
        "anthropic",
    ),
    (
        "XAI_API_KEY",
        "https://api.x.ai/v1/chat/completions",
        "grok-4",
        "openai",
    ),
    (
        "GROQ_API_KEY",
        "https://api.groq.com/openai/v1/chat/completions",
        "openai/gpt-oss-120b",
        "openai",
    ),
    (
        "OPENROUTER_API_KEY",
        "https://openrouter.ai/api/v1/chat/completions",
        "anthropic/claude-sonnet-4",
        "openai",
    ),
    (
        "MOONSHOT_API_KEY",
        "https://api.moonshot.ai/v1/chat/completions",
        "kimi-k2-0711-preview",
        "openai",
    ),
    (
        "KIMI_API_KEY",
        "https://api.moonshot.ai/v1/chat/completions",
        "kimi-k2-0711-preview",
        "openai",
    ),
    (
        "DASHSCOPE_API_KEY",
        "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions",
        "qwen-max",
        "openai",
    ),
    (
        "ZHIPUAI_API_KEY",
        "https://open.bigmodel.cn/api/paas/v4/chat/completions",
        "glm-4-plus",
        "openai",
    ),
    (
        "GLM_API_KEY",
        "https://open.bigmodel.cn/api/paas/v4/chat/completions",
        "glm-4-plus",
        "openai",
    ),
    (
        "SILICONFLOW_API_KEY",
        "https://api.siliconflow.cn/v1/chat/completions",
        "deepseek-ai/DeepSeek-R1",
        "openai",
    ),
    (
        "TOGETHER_API_KEY",
        "https://api.together.xyz/v1/chat/completions",
        "deepseek-ai/DeepSeek-R1",
        "openai",
    ),
    (
        "FIREWORKS_API_KEY",
        "https://api.fireworks.ai/inference/v1/chat/completions",
        "accounts/fireworks/models/deepseek-r1",
        "openai",
    ),
    (
        "MISTRAL_API_KEY",
        "https://api.mistral.ai/v1/chat/completions",
        "mistral-large-latest",
        "openai",
    ),
    (
        "CEREBRAS_API_KEY",
        "https://api.cerebras.ai/v1/chat/completions",
        "gpt-oss-120b",
        "openai",
    ),
    (
        "NVIDIA_API_KEY",
        "https://integrate.api.nvidia.com/v1/chat/completions",
        "deepseek-ai/deepseek-r1",
        "openai",
    ),
    (
        "PERPLEXITY_API_KEY",
        "https://api.perplexity.ai/chat/completions",
        "sonar-pro",
        "openai",
    ),
    (
        "GEMINI_API_KEY",
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
        "gemini-2.5-pro",
        "gemini",
    ),
    (
        "GOOGLE_API_KEY",
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
        "gemini-2.5-pro",
        "gemini",
    ),
    (
        "GOOGLE_GENERATIVE_AI_API_KEY",
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
        "gemini-2.5-pro",
        "gemini",
    ),
];

const FLAGSHIP_NEEDLES: &[(&str, i32)] = &[
    ("opus-5", 102),
    ("opus-4", 100),
    ("claude-opus", 98),
    ("grok-4.6", 96),
    ("grok-4", 92),
    ("gpt-5", 90),
    ("o3", 86),
    ("deepseek-reasoner", 85),
    ("deepseek-r1", 84),
    ("claude-sonnet-4", 82),
    ("gpt-4.1", 80),
    ("gemini-2.5-pro", 78),
    ("qwen-max", 76),
    ("kimi-k2", 74),
    ("glm-4.5", 72),
    ("glm-4-plus", 70),
    ("mistral-large", 68),
    ("deepseek-chat", 60),
    ("sonar-pro", 58),
];

const FLAGSHIP_PENALTY: &[&str] = &[
    "mini",
    "nano",
    "haiku",
    "lite",
    "small",
    "instant",
    "flash-lite",
    "tiny",
];

const PATH_NAMES: &[&str] = &[
    "grok",
    "codex",
    "claude",
    "cursor-agent",
    "opencode",
    "kimi",
    "pi",
    "vibe",
    "agy",
    "antigravity",
];

static PI_WORKING_MODEL: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

const PROVIDER_WORDS: &[(&str, &str)] = &[
    ("openrouter", "OPENROUTER_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("claude", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("chatgpt", "OPENAI_API_KEY"),
    ("gpt", "OPENAI_API_KEY"),
    ("gemini", "GEMINI_API_KEY"),
    ("google", "GEMINI_API_KEY"),
    ("grok", "XAI_API_KEY"),
    ("xai", "XAI_API_KEY"),
    ("groq", "GROQ_API_KEY"),
    ("moonshot", "MOONSHOT_API_KEY"),
    ("kimi", "MOONSHOT_API_KEY"),
    ("月之暗面", "MOONSHOT_API_KEY"),
    ("dashscope", "DASHSCOPE_API_KEY"),
    ("qwen", "DASHSCOPE_API_KEY"),
    ("通义", "DASHSCOPE_API_KEY"),
    ("百炼", "DASHSCOPE_API_KEY"),
    ("zhipu", "ZHIPUAI_API_KEY"),
    ("glm", "ZHIPUAI_API_KEY"),
    ("智谱", "ZHIPUAI_API_KEY"),
    ("siliconflow", "SILICONFLOW_API_KEY"),
    ("硅基", "SILICONFLOW_API_KEY"),
    ("together", "TOGETHER_API_KEY"),
    ("fireworks", "FIREWORKS_API_KEY"),
    ("mistral", "MISTRAL_API_KEY"),
    ("cerebras", "CEREBRAS_API_KEY"),
    ("nvidia", "NVIDIA_API_KEY"),
    ("perplexity", "PERPLEXITY_API_KEY"),
];

const KEY_PREFIXES: &[(&str, &str)] = &[
    ("sk-ant-", "ANTHROPIC_API_KEY"),
    ("sk-or-", "OPENROUTER_API_KEY"),
    ("AIza", "GEMINI_API_KEY"),
    ("xai-", "XAI_API_KEY"),
    ("gsk_", "GROQ_API_KEY"),
    ("pplx-", "PERPLEXITY_API_KEY"),
    ("nvapi-", "NVIDIA_API_KEY"),
    ("csk-", "CEREBRAS_API_KEY"),
    ("fw_", "FIREWORKS_API_KEY"),
];

static KEY_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:export\s+)?([A-Z][A-Z0-9_]+)=(.*)$").unwrap());
static NAMED_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^(?:export\s+)?([A-Z][A-Z0-9_]+)\s*[=:：]\s*["'`]?([^\s"'`]+)["'`]?\s*$"#)
        .unwrap()
});
static LIST_BULLET_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+").unwrap());
static KNOWN_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:sk-(?:ant-|proj-|or-)?[A-Za-z0-9_-]{16,}|AIza[0-9A-Za-z_-]{30,}|xai-[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|pplx-[A-Za-z0-9]{20,}|nvapi-[A-Za-z0-9_-]{20,}|csk-[A-Za-z0-9]{20,}|fw_[A-Za-z0-9]{16,})",
    )
    .unwrap()
});
static LABEL_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?i)(?:api[_ -]?key|key|密钥|秘钥|口令|令牌)\s*[:=：]\s*["'`]?([A-Za-z0-9._~+/=-]{16,})["'`]?"#,
    )
    .unwrap()
});

static LOCKED_MODELS: Lazy<Mutex<BTreeMap<String, String>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));
static CACHED_AUTO_CLI: Lazy<Mutex<Option<(String, String)>>> = Lazy::new(|| Mutex::new(None));

#[derive(Debug, Clone)]
pub(crate) struct ApiSpec {
    name: String,
    url: String,
    default_model: String,
    style: String,
}

fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn is_usable_value(raw: &str) -> bool {
    let val = raw.trim().trim_matches('"').trim_matches('\'').trim_matches('`');
    if val.is_empty() || val.starts_with('<') {
        return false;
    }
    let up = val.to_uppercase();
    !PLACEHOLDERS.iter().any(|p| up.starts_with(p))
}

fn parse_env_text(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for raw in text.lines() {
        let s = raw.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        if let Some(caps) = KEY_LINE_RE.captures(s) {
            let k = caps[1].trim();
            let v = caps[2].trim().trim_matches('"').trim_matches('\'');
            if is_usable_value(v) {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

fn read_keys_file_only() -> BTreeMap<String, String> {
    let kf = keys_file();
    fs::read_to_string(kf)
        .map(|s| parse_env_text(&s))
        .unwrap_or_default()
}

fn write_private_file(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write(path, content.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn infer_provider_name(val: &str, before: &str) -> String {
    for (prefix, env_name) in KEY_PREFIXES {
        if val.starts_with(prefix) {
            return (*env_name).to_string();
        }
    }
    let low = before.to_lowercase();
    let mut best = "";
    let mut best_pos: Option<usize> = None;
    for (word, env_name) in PROVIDER_WORDS {
        if let Some(idx) = low.rfind(word) {
            if best_pos.map_or(true, |bp| idx > bp) {
                best_pos = Some(idx);
                best = env_name;
            }
        }
    }
    best.to_string()
}

fn extract_keys_in_line(line: &str) -> (Vec<(String, String)>, bool) {
    let stripped = LIST_BULLET_RE.replace(line.trim(), "");
    let body = stripped.trim();
    if body.is_empty()
        || body.starts_with('#')
        || body.starts_with("```")
        || body.starts_with('>')
    {
        return (Vec::new(), false);
    }
    if let Some(caps) = NAMED_LINE_RE.captures(body) {
        let name = caps[1].trim().to_string();
        let val = caps[2].trim().to_string();
        if is_usable_value(&val) {
            return (vec![(name, val)], false);
        }
    }
    let mut spans: Vec<(usize, usize, String)> = Vec::new();
    for m in KNOWN_KEY_RE.find_iter(body) {
        if is_usable_value(m.as_str()) {
            spans.push((m.start(), m.end(), m.as_str().to_string()));
        }
    }
    for caps in LABEL_KEY_RE.captures_iter(body) {
        if let Some(m) = caps.get(1) {
            let v = m.as_str();
            if is_usable_value(v) && !spans.iter().any(|(a, b, _)| *a <= m.start() && m.start() < *b)
            {
                spans.push((m.start(), m.end(), v.to_string()));
            }
        }
    }
    spans.sort_by_key(|x| x.0);
    if spans.is_empty() {
        return (Vec::new(), false);
    }
    let mut keys = Vec::new();
    let mut rest = body.to_string();
    for (idx, (start, _end, val)) in spans.iter().enumerate() {
        let prev_end = if idx > 0 { spans[idx - 1].1 } else { 0 };
        let before = if prev_end <= *start && *start <= body.len() {
            &body[prev_end..*start]
        } else {
            ""
        };
        keys.push((infer_provider_name(val, before), val.clone()));
        rest = rest.replace(val, " ");
    }
    let leftover = KNOWN_KEY_RE.is_match(&rest);
    (keys, leftover)
}

/// Move any API keys pasted on `90 系统文件/自动化/自进化钥匙.md` out of the vault into the chmod-600 keys file.
pub fn move_page_keys(vault: &Path) {
    let page = zones::path(vault, "90 系统文件/自动化/自进化钥匙.md");
    if !page.is_file() {
        return;
    }
    let Ok(raw_page) = fs::read_to_string(&page) else {
        return;
    };
    let target = keys_file();
    let existing_lines: Vec<String> = fs::read_to_string(&target)
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default();
    let mut pending_n = 1usize
        + existing_lines
            .iter()
            .filter(|ln| ln.trim().starts_with(PENDING_PREFIX))
            .count();

    let mut page_lines: Vec<String> = raw_page.split_inclusive('\n').map(String::from).collect();
    if page_lines.is_empty() && !raw_page.is_empty() {
        page_lines.push(raw_page);
    }
    let mut moved: BTreeMap<String, String> = BTreeMap::new();
    let today = Local::now().format("%Y-%m-%d").to_string();

    for line in &mut page_lines {
        let (found, leftover) = extract_keys_in_line(line);
        if found.is_empty() {
            continue;
        }
        let mut notes = Vec::new();
        for (mut name, val) in found {
            if name.is_empty() || leftover {
                name = format!("{PENDING_PREFIX}{pending_n}");
                pending_n += 1;
            }
            let clean_v = val.trim().trim_matches('"').trim_matches('\'').to_string();
            moved.insert(name.clone(), clean_v);
            notes.push(name);
        }
        if leftover {
            moved.insert(
                format!("{PENDING_PREFIX}{pending_n}_LINE"),
                line.trim().replace('\n', " "),
            );
            pending_n += 1;
        }
        let pending_only: Vec<&str> = notes
            .iter()
            .filter(|n| n.starts_with(PENDING_PREFIX))
            .map(String::as_str)
            .collect();
        let extra = if pending_only.is_empty() {
            String::new()
        } else {
            format!(
                "。其中 {} 认不出是哪家服务：请在那个文件里改成对应的名字，如 DEEPSEEK_API_KEY，或者在这里按 `DEEPSEEK_API_KEY=…` 的格式一行一个重贴",
                pending_only.join("、")
            )
        };
        *line = format!(
            "# 已移到 {}（{today}）：{}{extra}\n",
            target.display(),
            notes.join("、")
        );
    }

    if moved.is_empty() {
        return;
    }

    let mut out_lines: Vec<String> = existing_lines
        .into_iter()
        .filter(|ln| {
            if let Some(caps) = KEY_LINE_RE.captures(ln.trim()) {
                !moved.contains_key(caps[1].trim())
            } else {
                true
            }
        })
        .collect();
    for (k, v) in &moved {
        out_lines.push(format!("{k}={v}"));
    }
    if write_private_file(&target, &format!("{}\n", out_lines.join("\n"))).is_ok() {
        let _ = atomic_write(&page, page_lines.concat().as_bytes());
    }
}

pub(crate) fn pending_key_names() -> Vec<String> {
    let kf = keys_file();
    let Ok(raw) = fs::read_to_string(kf) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|ln| {
            let t = ln.trim();
            if t.starts_with(PENDING_PREFIX) {
                t.split_once('=').map(|(k, _)| k.trim().to_string())
            } else {
                None
            }
        })
        .collect()
}

pub(crate) fn collect_keys(vault: Option<&Path>) -> BTreeMap<String, String> {
    if let Some(v) = vault {
        move_page_keys(v);
    }
    let mut keys = read_keys_file_only();
    // Process environment takes precedence over keys file (matching Python `llm.py`)
    for (k, v) in env::vars() {
        if is_usable_value(&v) {
            keys.insert(k, v.trim().to_string());
        }
    }
    keys
}

fn flag_enabled(name: &str, keys: &BTreeMap<String, String>) -> bool {
    if let Ok(v) = env::var(name) {
        if v.trim() == "1" {
            return true;
        }
    }
    keys.get(name).map(|s| s.trim() == "1").unwrap_or(false)
}

pub(crate) fn host_cli_on() -> bool {
    if let Ok(v) = env::var("LMEMORY_HOST_CLI") {
        let low = v.trim().to_lowercase();
        if !low.is_empty() {
            return !matches!(low.as_str(), "0" | "off" | "false" | "no");
        }
    }
    let file_map = read_keys_file_only();
    if let Some(v) = file_map.get("LMEMORY_HOST_CLI") {
        let low = v.trim().to_lowercase();
        return !matches!(low.as_str(), "0" | "off" | "false" | "no");
    }
    true
}

pub(crate) fn host_cli_max() -> usize {
    let raw = env::var("LMEMORY_HOST_CLI_MAX")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| read_keys_file_only().get("LMEMORY_HOST_CLI_MAX").cloned())
        .unwrap_or_default();
    if raw.trim().is_empty() {
        return HOST_CLI_MAX_DEFAULT;
    }
    raw.trim().parse::<usize>().unwrap_or(HOST_CLI_MAX_DEFAULT)
}

fn is_executable_file(p: &Path) -> bool {
    let Ok(md) = fs::metadata(p) else {
        return false;
    };
    if !md.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (md.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn which_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_os = env::var_os("PATH")?;
    for dir in env::split_paths(&path_os) {
        let cand = dir.join(bin_name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            let cand_exe = dir.join(format!("{bin_name}.exe"));
            if is_executable_file(&cand_exe) {
                return Some(cand_exe);
            }
        }
    }
    None
}

pub(crate) fn detect_candidates() -> Vec<PathBuf> {
    let h = home_dir();
    let mut fixed = vec![
        h.join(".grok/bin/grok"),
        h.join(".local/bin/grok"),
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex"),
        PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        h.join(".local/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        h.join(".cursor/bin/cursor-agent"),
        h.join(".cursor/bin/agent"),
        PathBuf::from("/opt/homebrew/bin/opencode"),
        h.join(".opencode/bin/opencode"),
        PathBuf::from("/opt/homebrew/bin/kimi"),
        h.join(".local/bin/kimi"),
        PathBuf::from("/opt/homebrew/bin/pi"),
        h.join(".local/bin/pi"),
        PathBuf::from("/opt/homebrew/bin/vibe"),
        h.join(".local/bin/agy"),
        PathBuf::from("/opt/homebrew/bin/antigravity"),
    ];
    for name in PATH_NAMES {
        if let Some(found) = which_in_path(name) {
            if !fixed.contains(&found) {
                fixed.push(found);
            }
        }
    }
    fixed
}

pub(crate) fn cli_kind_and_probe(writer: &str) -> (String, Option<Vec<String>>) {
    let posix = writer.replace('\\', "/");
    let name = posix
        .rsplit('/')
        .next()
        .unwrap_or(writer)
        .to_lowercase()
        .trim_end_matches(".exe")
        .to_string();
    match name.as_str() {
        "grok" => ("grok".to_string(), Some(vec!["models".to_string()])),
        "agent" => {
            if posix.contains("/.grok/") {
                ("grok".to_string(), Some(vec!["models".to_string()]))
            } else if posix.contains("/.cursor/") {
                ("cursor".to_string(), Some(vec!["status".to_string()]))
            } else {
                ("path-agent".to_string(), None)
            }
        }
        "cursor-agent" => ("cursor".to_string(), Some(vec!["status".to_string()])),
        "codex" => (
            "codex".to_string(),
            Some(vec!["login".to_string(), "status".to_string()]),
        ),
        "claude" | "claude-max" => (
            "claude".to_string(),
            Some(vec!["auth".to_string(), "status".to_string()]),
        ),
        "opencode" => (
            "opencode".to_string(),
            Some(vec!["auth".to_string(), "list".to_string()]),
        ),
        "kimi" => (
            "kimi".to_string(),
            Some(vec!["auth".to_string(), "status".to_string()]),
        ),
        "pi" => ("pi".to_string(), Some(vec!["--list-models".to_string()])),
        "vibe" => (
            "vibe".to_string(),
            Some(vec!["auth".to_string(), "status".to_string()]),
        ),
        "agy" | "antigravity" => ("antigravity".to_string(), Some(vec!["models".to_string()])),
        other => (other.to_string(), None),
    }
}

fn resolve_cli_binary(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let exp = expand_tilde(s);
    if exp.is_absolute() {
        return if is_executable_file(&exp) {
            Some(exp)
        } else {
            None
        };
    }
    if let Some(found) = which_in_path(s) {
        return Some(found);
    }
    for cand in detect_candidates() {
        let (kind, _) = cli_kind_and_probe(&cand.to_string_lossy());
        let fname = cand
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if (kind == s.to_lowercase() || fname == s.to_lowercase()) && is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn build_cli_env(keys: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut env_map: BTreeMap<String, String> = env::vars().collect();
    env_map
        .entry("HOME".to_string())
        .or_insert_with(|| home_dir().to_string_lossy().to_string());
    if !env_map.contains_key("CLAUDE_CODE_OAUTH_TOKEN") {
        if let Some(tok) = keys.get("CLAUDE_CODE_OAUTH_TOKEN") {
            env_map.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), tok.clone());
        }
    }
    env_map.insert("LMEMORY_IN_DISTILL".to_string(), "1".to_string());
    env_map.insert("LMEMORY_NO_QUERY_LOG".to_string(), "1".to_string());
    env_map.insert("LMEMORY_NO_CAPTURE".to_string(), "1".to_string());
    env_map.into_iter().collect()
}

fn probe_cli_binary(bin_path: &Path, keys: &BTreeMap<String, String>) -> String {
    if !bin_path.is_absolute() {
        return "relative".to_string();
    }
    if !is_executable_file(bin_path) {
        return "not-exec".to_string();
    }
    let bin_str = bin_path.to_string_lossy().to_string();
    let (kind, probe_opt) = cli_kind_and_probe(&bin_str);
    if kind == "path-agent" {
        return kind;
    }
    let tails: Vec<Vec<String>> = if let Some(p) = probe_opt {
        vec![p]
    } else {
        vec![
            vec!["auth".to_string(), "status".to_string()],
            vec!["auth".to_string(), "list".to_string()],
            vec!["login".to_string(), "status".to_string()],
            vec!["models".to_string()],
            vec!["status".to_string()],
        ]
    };

    let env_pairs = build_cli_env(keys);
    let mut last = format!("{kind}:exit1");
    for tail in tails {
        let mut cmd = Command::new(bin_path);
        cmd.args(&tail)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &env_pairs {
            cmd.env(k, v);
        }
        match cmd.output() {
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .to_lowercase();
                if combined.contains("not authenticated")
                    || combined.contains("authentication required")
                    || combined.contains("not logged in")
                    || combined.contains("loggedin false")
                    || combined.contains("\"loggedin\": false")
                    || combined.contains("logged_in: false")
                {
                    return format!("{kind}:unauth");
                }
                if out.status.success() {
                    let stdout_s = String::from_utf8_lossy(&out.stdout);
                    if kind == "pi" {
                        let non_empty = stdout_s.lines().filter(|l| !l.trim().is_empty()).count();
                        if non_empty >= 2 {
                            return format!("{kind}:ok");
                        }
                        last = "pi:no-models".to_string();
                        continue;
                    }
                    if kind == "antigravity" {
                        let has_model = stdout_s.lines().any(|l| {
                            let s = l.trim();
                            !s.is_empty() && !s.starts_with("Fetching")
                        });
                        if has_model {
                            return format!("{kind}:ok");
                        }
                        last = "antigravity:no-models".to_string();
                        continue;
                    }
                    return format!("{kind}:ok");
                }
                last = format!("{kind}:exit{}", out.status.code().unwrap_or(1));
            }
            Err(_) => return "network".to_string(),
        }
    }
    last
}

fn gate_cli_probe(probe_res: &str, named: bool, keys: &BTreeMap<String, String>) -> String {
    if !probe_res.ends_with(":ok") {
        return probe_res.to_string();
    }
    let kind = probe_res.split(':').next().unwrap_or(probe_res);
    let confined = matches!(kind, "grok" | "codex" | "claude" | "pi" | "antigravity");
    if !confined && !flag_enabled("LMEMORY_ALLOW_UNCONFINED", keys) {
        return format!("{kind}:unconfined");
    }
    if kind == "codex" && !(named || flag_enabled("LMEMORY_ALLOW_CODEX", keys)) {
        return "codex:reads-account".to_string();
    }
    probe_res.to_string()
}

pub(crate) fn detect_writer_status(
    pinned: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> (String, String) {
    if let Some(pin) = pinned.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(resolved) = resolve_cli_binary(pin) {
            let pr = probe_cli_binary(&resolved, keys);
            return (
                resolved.to_string_lossy().to_string(),
                gate_cli_probe(&pr, true, keys),
            );
        }
        let exp = expand_tilde(pin);
        let pr = probe_cli_binary(&exp, keys);
        return (pin.to_string(), gate_cli_probe(&pr, true, keys));
    }

    let mut first_existing = String::new();
    let mut first_result = "unset".to_string();
    for cand in detect_candidates() {
        if !is_executable_file(&cand) {
            continue;
        }
        let raw_res = probe_cli_binary(&cand, keys);
        if raw_res == "path-agent" {
            continue;
        }
        let gated = gate_cli_probe(&raw_res, false, keys);
        if gated.ends_with(":ok") {
            return (cand.to_string_lossy().to_string(), gated);
        }
        if (gated.ends_with(":unconfined") || gated.ends_with(":reads-account"))
            && !(first_result.ends_with(":unconfined") || first_result.ends_with(":reads-account"))
        {
            first_existing = cand.to_string_lossy().to_string();
            first_result = gated;
            continue;
        }
        if first_existing.is_empty() {
            first_existing = cand.to_string_lossy().to_string();
            first_result = gated;
        }
    }
    if !first_existing.is_empty() {
        (first_existing, first_result)
    } else {
        (String::new(), "unset".to_string())
    }
}

fn cached_logged_in_cli(keys: &BTreeMap<String, String>) -> String {
    let pinned_writer = env::var("LMEMORY_WRITER")
        .ok()
        .filter(|s| !s.trim().is_empty());
    if pinned_writer.is_some() {
        let (path, st) = detect_writer_status(pinned_writer.as_deref(), keys);
        return if st.ends_with(":ok") {
            path
        } else {
            String::new()
        };
    }
    if let Ok(mut guard) = CACHED_AUTO_CLI.lock() {
        if let Some((ref p, ref st)) = *guard {
            return if st.ends_with(":ok") {
                p.clone()
            } else {
                String::new()
            };
        }
        let (path, st) = detect_writer_status(None, keys);
        *guard = Some((path.clone(), st.clone()));
        return if st.ends_with(":ok") {
            path
        } else {
            String::new()
        };
    }
    String::new()
}

fn host_calls_file() -> PathBuf {
    state_dir().join("host-calls.jsonl")
}

fn circuit_file() -> PathBuf {
    state_dir().join("cli-circuit.json")
}

fn load_circuit_json() -> BTreeMap<String, Value> {
    let p = circuit_file();
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<BTreeMap<String, Value>>(&s).ok())
        .unwrap_or_default()
}

fn save_circuit_json(data: &BTreeMap<String, Value>) {
    let p = circuit_file();
    if let Ok(s) = serde_json::to_string_pretty(data) {
        let _ = atomic_write(&p, format!("{s}\n").as_bytes());
    }
}

pub(crate) fn circuit_open_until(cli_path: &str) -> f64 {
    let now = now_epoch_secs();
    let (kind, _) = cli_kind_and_probe(cli_path);
    let data = load_circuit_json();
    let until = data
        .get(&kind)
        .and_then(|v| v.get("open_until"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if until > now {
        until
    } else {
        0.0
    }
}

fn circuit_record_success(cli_path: &str) {
    let (kind, _) = cli_kind_and_probe(cli_path);
    let mut data = load_circuit_json();
    if data.remove(&kind).is_some() {
        save_circuit_json(&data);
    }
}

fn circuit_record_failure(cli_path: &str, err: &str) {
    let now = now_epoch_secs();
    let (kind, _) = cli_kind_and_probe(cli_path);
    let mut data = load_circuit_json();
    let mut failures: Vec<f64> = data
        .get(&kind)
        .and_then(|v| v.get("failures"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_f64())
                .filter(|&ft| now >= ft && (now - ft) <= CIRCUIT_WINDOW_SECS)
                .collect()
        })
        .unwrap_or_default();
    failures.push(now);
    let open_until = if failures.len() >= CIRCUIT_THRESHOLD {
        now + CIRCUIT_COOLDOWN_SECS
    } else {
        0.0
    };
    let clipped_err: String = err.chars().take(160).collect();
    data.insert(
        kind,
        json!({
            "failures": failures,
            "open_until": open_until,
            "last_error": clipped_err,
        }),
    );
    save_circuit_json(&data);
}

pub(crate) fn host_calls_today() -> usize {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let Ok(raw) = fs::read_to_string(host_calls_file()) else {
        return 0;
    };
    let mut count = 0usize;
    for line in raw.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let at_ok = row
            .get("at")
            .and_then(|v| v.as_str())
            .map_or(false, |s| s.starts_with(&today));
        let ok_flag = row.get("ok").and_then(|v| v.as_bool()) == Some(true);
        if at_ok && ok_flag {
            count += 1;
        }
    }
    count
}

fn record_host_cli_call(
    vault: Option<&Path>,
    cli_path: &str,
    step: &str,
    started_iso: &str,
    chars_in: usize,
    chars_out: usize,
    ok: bool,
) {
    let (kind, _) = cli_kind_and_probe(cli_path);
    let eff_step = if step.trim().is_empty() {
        "lmemory"
    } else {
        step.trim()
    };
    let row = json!({
        "at": started_iso,
        "cli": kind,
        "step": eff_step,
        "chars_in": chars_in,
        "chars_out": chars_out,
        "ok": ok,
    });
    let log_p = host_calls_file();
    if let Some(parent) = log_p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&log_p) {
        let _ = writeln!(fh, "{row}");
    }

    if let Some(v) = vault {
        let page = zones::path(v, HOST_LOG_PAGE);
        if let Some(parent) = page.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if !page.exists() {
            let header = format!(
                "---\ntitle: 订阅调用记录\ntype: automation-log\nstatus: generated\nsource: lmemory-llm\n---\n\n# 订阅调用记录\n\nLmemory 借你已登录的 agent 命令行（`claude -p`、`codex exec` 等）做夜间提炼时，每一次调用记一行。这会用掉你的订阅额度；每天最多 `LMEMORY_HOST_CLI_MAX` 次（默认 {HOST_CLI_MAX_DEFAULT}），`LMEMORY_HOST_CLI=0` 关掉。只记元数据，不记内容。\n\n| 时间 | 命令行 | 步骤 | 发出字数 | 收到字数 | 结果 |\n|---|---|---|---|---|---|\n"
            );
            let _ = atomic_write(&page, header.as_bytes());
        }
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&page) {
            let res_zh = if ok { "成功" } else { "失败" };
            let _ = writeln!(
                fh,
                "| {started_iso} | {kind} | {eff_step} | {chars_in} | {chars_out} | {res_zh} |"
            );
        }
    }
}

fn record_usage_log(
    kind: &str,
    provider_or_cli: &str,
    model: &str,
    chars_in: usize,
    chars_out: usize,
    tokens_in: Option<u64>,
    tokens_out: Option<u64>,
) {
    let Ok(log_path) = env::var("LMEMORY_USAGE_LOG") else {
        return;
    };
    if log_path.trim().is_empty() {
        return;
    }
    let mut obj = serde_json::Map::new();
    obj.insert("kind".to_string(), Value::String(kind.to_string()));
    obj.insert(
        "provider".to_string(),
        Value::String(provider_or_cli.to_string()),
    );
    obj.insert("model".to_string(), Value::String(model.to_string()));
    obj.insert("chars_in".to_string(), json!(chars_in));
    obj.insert("chars_out".to_string(), json!(chars_out));
    if let Some(ti) = tokens_in {
        obj.insert("tokens_in".to_string(), json!(ti));
    }
    if let Some(to) = tokens_out {
        obj.insert("tokens_out".to_string(), json!(to));
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(fh, "{}", Value::Object(obj));
    }
}

fn api_specs_from_keys(keys: &BTreeMap<String, String>) -> Vec<ApiSpec> {
    let mut out = Vec::new();
    for &(name, url, default_model, style) in CHAT_SPECS {
        if !keys.contains_key(name) {
            continue;
        }
        let base_key = name.replace("_API_KEY", "_BASE_URL");
        let mut base = keys
            .get(&base_key)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if name == "OPENAI_API_KEY" && base.is_empty() {
            base = keys
                .get("OPENAI_API_BASE")
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .unwrap_or_default();
        }
        let final_url = if !base.is_empty() && style == "openai" {
            format!("{base}/chat/completions")
        } else if !base.is_empty() && style == "anthropic" {
            format!("{base}/v1/messages")
        } else {
            url.to_string()
        };
        out.push(ApiSpec {
            name: name.to_string(),
            url: final_url,
            default_model: default_model.to_string(),
            style: style.to_string(),
        });
    }
    out
}

fn resolve_model_override(
    model_override: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> String {
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        return m.to_string();
    }
    for k in ["LMEMORY_LEARN_MODEL", "LMEMORY_DISTILL_MODEL"] {
        if let Ok(v) = env::var(k) {
            if is_usable_value(&v) {
                return v.trim().to_string();
            }
        }
        if let Some(v) = keys.get(k) {
            if is_usable_value(v) {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn plan_channels(
    vault: Option<&Path>,
    cli_override: Option<&str>,
    model_override: Option<&str>,
) -> (Vec<(String, String)>, BTreeMap<String, String>, Vec<ApiSpec>) {
    plan_channels_for_agent(vault, None, cli_override, model_override)
}

fn resolve_agent_preferred_cli(agent: &str, keys: &BTreeMap<String, String>) -> Option<String> {
    let candidates: &[&str] = match agent {
        "pi" => &["pi"],
        "codex" => &["codex"],
        "antigravity" => &["agy", "antigravity"],
        _ => return None,
    };
    for name in candidates {
        if let Some(bin_path) = resolve_cli_binary(name) {
            let bstr = bin_path.to_string_lossy().to_string();
            if circuit_open_until(&bstr) > 0.0 {
                continue;
            }
            let pr = probe_cli_binary(&bin_path, keys);
            if gate_cli_probe(&pr, true, keys).ends_with(":ok") {
                return Some(bstr);
            }
        }
    }
    None
}

pub(crate) fn plan_channels_for_agent(
    vault: Option<&Path>,
    agent_opt: Option<&str>,
    cli_override: Option<&str>,
    model_override: Option<&str>,
) -> (Vec<(String, String)>, BTreeMap<String, String>, Vec<ApiSpec>) {
    let keys = collect_keys(vault);
    let specs = api_specs_from_keys(&keys);
    let mut steps: Vec<(String, String)> = Vec::new();

    let explicit_raw = cli_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            if host_cli_on() {
                env::var("LMEMORY_LEARN_CLI")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| keys.get("LMEMORY_LEARN_CLI").cloned())
            } else {
                None
            }
        });

    let mut used_explicit = false;
    if host_cli_on() {
        if let Some(ref exp_str) = explicit_raw {
            if let Some(bin_path) = resolve_cli_binary(exp_str) {
                let bstr = bin_path.to_string_lossy().to_string();
                let (kind, _) = cli_kind_and_probe(&bstr);
                let confined = matches!(kind.as_str(), "grok" | "codex" | "claude" | "pi" | "antigravity");
                if confined || flag_enabled("LMEMORY_ALLOW_UNCONFINED", &keys) {
                    steps.push(("cli".to_string(), bstr));
                    used_explicit = true;
                }
            }
        }
    }

    let mov = resolve_model_override(model_override, &keys);
    for spec in &specs {
        let desc = if mov.is_empty() {
            format!("flagship (default {})", spec.default_model)
        } else {
            mov.clone()
        };
        steps.push((format!("api:{}", spec.name), desc));
    }

    if !used_explicit && explicit_raw.is_none() && host_cli_on() {
        let pinned_writer = env::var("LMEMORY_WRITER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_some();
        let mut pushed_clis: Vec<String> = Vec::new();
        if !pinned_writer {
            if let Some(agent) = agent_opt {
                if let Some(pref_cli) = resolve_agent_preferred_cli(agent, &keys) {
                    steps.push(("cli".to_string(), pref_cli.clone()));
                    pushed_clis.push(pref_cli);
                }
            }
        }
        let cli = cached_logged_in_cli(&keys);
        if !cli.is_empty() && circuit_open_until(&cli) <= 0.0 && !pushed_clis.contains(&cli) {
            steps.push(("cli".to_string(), cli.clone()));
            pushed_clis.push(cli.clone());
        }
        if !pinned_writer {
            let mut seen_kinds: Vec<String> = pushed_clis
                .iter()
                .map(|p| cli_kind_and_probe(p).0)
                .collect();
            for cand in detect_candidates() {
                if pushed_clis.len() >= 3 {
                    break;
                }
                let cstr = cand.to_string_lossy().to_string();
                let (ckind, _) = cli_kind_and_probe(&cstr);
                if pushed_clis.contains(&cstr)
                    || seen_kinds.contains(&ckind)
                    || circuit_open_until(&cstr) > 0.0
                {
                    continue;
                }
                let pr = probe_cli_binary(&cand, &keys);
                if pr == "path-agent" {
                    continue;
                }
                if gate_cli_probe(&pr, false, &keys).ends_with(":ok") {
                    steps.push(("cli".to_string(), cstr.clone()));
                    pushed_clis.push(cstr);
                    seen_kinds.push(ckind);
                }
            }
        }
    }

    (steps, keys, specs)
}

pub fn has_model_lane(vault: Option<&Path>) -> (bool, String) {
    let (steps, _, _) = plan_channels(vault, None, None);
    let Some((kind, detail)) = steps.first() else {
        return (false, "none".to_string());
    };
    if kind == "cli" {
        let (ckind, _) = cli_kind_and_probe(detail);
        (true, format!("cli {ckind}"))
    } else {
        (true, kind.clone())
    }
}

fn lock_flagship(model_ids: &[String], fallback: &str) -> String {
    let mut best_id = fallback.to_string();
    let mut best_score = -10_000i32;
    for raw in model_ids {
        let mid = raw.trim();
        if mid.is_empty() {
            continue;
        }
        let low = mid.to_lowercase();
        let mut score = 1i32;
        for &(needle, pts) in FLAGSHIP_NEEDLES {
            if low.contains(needle) {
                score = score.max(pts);
                break;
            }
        }
        if FLAGSHIP_PENALTY.iter().any(|p| low.contains(p)) {
            score -= 40;
        }
        if low.contains("flash") && !low.contains("pro") {
            score -= 20;
        }
        if score > best_score {
            best_score = score;
            best_id = mid.to_string();
        }
    }
    if best_id.is_empty() {
        fallback.to_string()
    } else {
        best_id
    }
}

fn fetch_catalog_ids(spec: &ApiSpec, key: &str) -> Vec<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout(Duration::from_secs(12))
        .build();
    let req = if spec.style == "anthropic" {
        agent
            .get("https://api.anthropic.com/v1/models")
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .set("Accept", "application/json")
    } else if spec.style == "gemini" {
        agent
            .get(GEMINI_BASE)
            .set("x-goog-api-key", key)
            .set("Accept", "application/json")
    } else {
        let models_url = spec.url.replace("/chat/completions", "/models");
        let mut r = agent
            .get(&models_url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Accept", "application/json");
        if spec.name == "OPENROUTER_API_KEY" {
            r = r
                .set("HTTP-Referer", "https://github.com/TinkCarlos/Lmemory")
                .set("X-Title", "Lmemory");
        }
        r
    };
    let Ok(resp) = req.call() else {
        return Vec::new();
    };
    let Ok(body_str) = resp.into_string() else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&body_str) else {
        return Vec::new();
    };
    if spec.style == "gemini" {
        val.get("models")
            .and_then(|m| m.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| r.get("name").and_then(|n| n.as_str()))
                    .map(|n| n.rsplit('/').next().unwrap_or(n).to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        val.get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| r.get("id").and_then(|n| n.as_str()))
                    .map(String::from)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn call_http_provider(
    spec: &ApiSpec,
    key: &str,
    model: &str,
    prompt: &str,
) -> Result<(String, Option<u64>, Option<u64>), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(900))
        .build();

    let (req, payload) = if spec.style == "anthropic" {
        let r = agent
            .post(&spec.url)
            .set("x-api-key", key)
            .set("anthropic-version", "2023-06-01")
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        let body = json!({
            "model": model,
            "max_tokens": 8000,
            "messages": [{"role": "user", "content": prompt}],
        });
        (r, body)
    } else if spec.style == "gemini" {
        let url = format!("{GEMINI_BASE}/{model}:generateContent");
        let r = agent
            .post(&url)
            .set("x-goog-api-key", key)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        let body = json!({
            "contents": [{"parts": [{"text": prompt}]}],
        });
        (r, body)
    } else {
        let mut r = agent
            .post(&spec.url)
            .set("Authorization", &format!("Bearer {key}"))
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        if spec.name == "OPENROUTER_API_KEY" {
            r = r
                .set("HTTP-Referer", "https://github.com/TinkCarlos/Lmemory")
                .set("X-Title", "Lmemory");
        }
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
        });
        (r, body)
    };

    let payload_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let resp_str = match req.send_string(&payload_str) {
        Ok(resp) => resp.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(code, resp)) => {
            let err_body = resp.into_string().unwrap_or_default();
            let short: String = err_body.chars().take(200).collect();
            return Err(format!("HTTP {code}: {short}"));
        }
        Err(e) => return Err(e.to_string()),
    };

    let data: Value = serde_json::from_str(&resp_str).map_err(|e| format!("invalid JSON: {e}"))?;
    if spec.style == "anthropic" {
        let text = data
            .get("content")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let ti = data
            .get("usage")
            .and_then(|u| u.get("input_tokens"))
            .and_then(|x| x.as_u64());
        let to = data
            .get("usage")
            .and_then(|u| u.get("output_tokens"))
            .and_then(|x| x.as_u64());
        if text.is_empty() {
            return Err("empty content from anthropic".to_string());
        }
        Ok((text, ti, to))
    } else if spec.style == "gemini" {
        let text = data
            .get("candidates")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
            .and_then(|c0| c0.get("content"))
            .and_then(|ct| ct.get("parts"))
            .and_then(|p| p.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let ti = data
            .get("usageMetadata")
            .and_then(|u| u.get("promptTokenCount"))
            .and_then(|x| x.as_u64());
        let to = data
            .get("usageMetadata")
            .and_then(|u| u.get("candidatesTokenCount"))
            .and_then(|x| x.as_u64());
        if text.is_empty() {
            return Err("empty content from gemini".to_string());
        }
        Ok((text, ti, to))
    } else {
        let text = data
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
            .and_then(|c0| c0.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|ct| ct.as_str())
            .unwrap_or("")
            .to_string();
        let ti = data
            .get("usage")
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|x| x.as_u64());
        let to = data
            .get("usage")
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|x| x.as_u64());
        if text.is_empty() {
            return Err("empty content from chat completions".to_string());
        }
        Ok((text, ti, to))
    }
}

fn build_cli_text_argv(
    cli_path: &str,
    prompt_file: &Path,
    prompt: &str,
    model_override: &str,
) -> (Vec<String>, bool) {
    let (kind, _) = cli_kind_and_probe(cli_path);
    let model = if !model_override.is_empty() {
        model_override.to_string()
    } else {
        match kind.as_str() {
            "grok" => "grok-4.6".to_string(),
            "claude" => "opus".to_string(),
            _ => String::new(),
        }
    };
    match kind.as_str() {
        "codex" => {
            let mut argv = vec![
                cli_path.to_string(),
                "exec".to_string(),
                "--skip-git-repo-check".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
                "-c".to_string(),
                "mcp_servers={}".to_string(),
            ];
            if !model.is_empty() {
                argv.push("-m".to_string());
                argv.push(model);
            }
            argv.push("-".to_string());
            (argv, true)
        }
        "claude" => {
            let mut argv = vec![
                cli_path.to_string(),
                "--print".to_string(),
                "--tools".to_string(),
                String::new(),
                "--output-format".to_string(),
                "text".to_string(),
                "--no-session-persistence".to_string(),
                "--strict-mcp-config".to_string(),
            ];
            if !model.is_empty() {
                argv.push("--model".to_string());
                argv.push(model);
            }
            if prompt.len() > 8000 {
                (argv, true)
            } else {
                argv.push(prompt.to_string());
                (argv, false)
            }
        }
        "grok" => {
            let mut argv = vec![cli_path.to_string()];
            if !model.is_empty() {
                argv.push("--model".to_string());
                argv.push(model);
            }
            argv.push("--prompt-file".to_string());
            argv.push(prompt_file.to_string_lossy().to_string());
            argv.push("--max-turns".to_string());
            argv.push("1".to_string());
            argv.push("--cwd".to_string());
            argv.push(
                prompt_file
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_string_lossy()
                    .to_string(),
            );
            (argv, false)
        }
        "opencode" => (
            vec![cli_path.to_string(), "run".to_string(), prompt.to_string()],
            false,
        ),
        "pi" => {
            let mut argv = vec![
                cli_path.to_string(),
                "--print".to_string(),
                "--no-tools".to_string(),
                "--no-session".to_string(),
            ];
            if !model.is_empty() {
                argv.push("--model".to_string());
                argv.push(model);
            }
            argv.push(prompt.to_string());
            (argv, false)
        }
        "antigravity" => {
            let mut argv = vec![
                cli_path.to_string(),
                "--disable-slash-commands".to_string(),
                "--output-format".to_string(),
                "text".to_string(),
                "--sandbox".to_string(),
            ];
            if !model.is_empty() {
                argv.push("--model".to_string());
                argv.push(model);
            }
            argv.push("-p".to_string());
            argv.push(prompt.to_string());
            (argv, false)
        }
        _ => (
            vec![
                cli_path.to_string(),
                "--print".to_string(),
                prompt.to_string(),
            ],
            false,
        ),
    }
}

pub(crate) fn parse_pi_models_output(raw: &str) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with("provider") || s.starts_with("---") {
            continue;
        }
        let mut parts = s.split_whitespace();
        if let (Some(prov), Some(mid)) = (parts.next(), parts.next()) {
            let full = format!("{prov}/{mid}");
            if !all.contains(&full) {
                all.push(full);
            }
        }
    }
    const PREFERRED: &[&str] = &[
        "gemini-app/gemini-hydrogen",
        "gemini-app/gemini-auto",
        "gemini-app/gemini-carbon",
        "cursor/default",
        "cursor/claude-sonnet-5-5",
        "cursor/gpt-5.6-sol",
        "openai/gpt-4.1",
        "anthropic/claude-sonnet-4",
    ];
    let mut ranked: Vec<String> = Vec::new();
    for pref in PREFERRED {
        if all.iter().any(|m| m == pref) {
            ranked.push((*pref).to_string());
        }
    }
    for m in &all {
        if !m.starts_with("xai/") && !ranked.contains(m) {
            ranked.push(m.clone());
        }
    }
    for m in all {
        if !ranked.contains(&m) {
            ranked.push(m);
        }
    }
    ranked
}

pub(crate) fn pi_output_looks_like_error(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if t.contains('{') && t.contains("\"decisions\"") {
        return false;
    }
    let low = t.to_lowercase();
    let short = t.chars().count() <= 400;
    short
        && (low.contains("api error (")
            || low.contains("api error:")
            || low.contains("unable to connect to api")
            || low.contains("connectionrefused")
            || low.contains("hit your usage limit")
            || low.contains("run out of credits")
            || low.contains("insufficient_quota")
            || low.contains("billing")
            || low.contains("authentication failed")
            || low.contains("unauthorized")
            || low.contains("rate limit")
            || low.starts_with("error:"))
}

fn pick_pi_fallback_models(cli_path: &str, keys: &BTreeMap<String, String>) -> Vec<String> {
    let mut cmd = Command::new(cli_path);
    cmd.arg("--list-models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in build_cli_env(keys) {
        cmd.env(k, v);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_pi_models_output(&String::from_utf8_lossy(&out.stdout))
}

fn resolve_pi_initial_model(model_override: &str, keys: &BTreeMap<String, String>) -> String {
    if !model_override.trim().is_empty() {
        return model_override.trim().to_string();
    }
    if let Ok(v) = env::var("LMEMORY_PI_MODEL") {
        if is_usable_value(&v) {
            return v.trim().to_string();
        }
    }
    if let Some(v) = keys.get("LMEMORY_PI_MODEL") {
        if is_usable_value(v) {
            return v.trim().to_string();
        }
    }
    PI_WORKING_MODEL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

enum CliCallOutcome {
    Ok(String),
    Deferred(String),
    Failed(String),
}

fn call_host_cli(
    vault: Option<&Path>,
    cli_path: &str,
    prompt: &str,
    step: &str,
    model_override: &str,
    keys: &BTreeMap<String, String>,
) -> CliCallOutcome {
    if !host_cli_on() {
        return CliCallOutcome::Deferred("deferred: agent CLI is disabled by LMEMORY_HOST_CLI=0".to_string());
    }
    let _guard = acquire_named_lock("cli").ok();
    let open_until = circuit_open_until(cli_path);
    if open_until > 0.0 {
        let (kind, _) = cli_kind_and_probe(cli_path);
        let rem = ((open_until - now_epoch_secs()) as i64).max(1);
        return CliCallOutcome::Deferred(format!(
            "deferred: {kind} CLI circuit open after repeated failures ({rem}s remaining)"
        ));
    }
    let limit = host_cli_max();
    if host_calls_today() >= limit {
        return CliCallOutcome::Deferred(format!(
            "deferred: today's {limit} calls through the agent's CLI are used up (LMEMORY_HOST_CLI_MAX)"
        ));
    }

    let (kind, _) = cli_kind_and_probe(cli_path);
    let initial_model = if kind == "pi" {
        resolve_pi_initial_model(model_override, keys)
    } else {
        model_override.to_string()
    };

    let mut attempt_models: Vec<String> = vec![initial_model.clone()];
    if kind == "pi" && model_override.trim().is_empty() {
        for cand in pick_pi_fallback_models(cli_path, keys) {
            if !attempt_models.contains(&cand) && attempt_models.len() < 3 {
                attempt_models.push(cand);
            }
        }
    }

    let env_pairs = build_cli_env(keys);
    let chars_in = prompt.chars().count();
    let mut last_err = String::new();

    for (attempt_idx, eff_model) in attempt_models.iter().enumerate() {
        let tmp_dir = env::temp_dir().join(format!(
            "lmemory-llm-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        if let Err(e) = fs::create_dir_all(&tmp_dir) {
            return CliCallOutcome::Failed(format!("tempdir failed: {e}"));
        }
        let prompt_file = tmp_dir.join("prompt.md");
        if let Err(e) = fs::write(&prompt_file, prompt.as_bytes()) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return CliCallOutcome::Failed(format!("write prompt failed: {e}"));
        }

        let (argv, on_stdin) = build_cli_text_argv(cli_path, &prompt_file, prompt, eff_model);
        let started_iso = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();

        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&tmp_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if on_stdin {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        for (k, v) in &env_pairs {
            cmd.env(k, v);
        }

        let run_res: Result<(bool, String, String), String> = match cmd.spawn() {
            Ok(mut child) => {
                if on_stdin {
                    if let Some(mut sin) = child.stdin.take() {
                        let _ = sin.write_all(prompt.as_bytes());
                    }
                }
                let timeout_secs: u64 = env::var("LMEMORY_CLI_TIMEOUT_SEC")
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .filter(|&n| n >= 5)
                    .unwrap_or(90);
                let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);
                let mut timed_out = false;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) => {
                            if std::time::Instant::now() >= deadline {
                                timed_out = true;
                                let _ = child.kill();
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        Err(_) => break,
                    }
                }
                match child.wait_with_output() {
                    Ok(out) => {
                        let stdout_s = String::from_utf8_lossy(&out.stdout).to_string();
                        let stderr_s = String::from_utf8_lossy(&out.stderr).to_string();
                        if timed_out {
                            Err(format!("CLI timed out after {timeout_secs}s"))
                        } else {
                            Ok((out.status.success(), stdout_s, stderr_s))
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            Err(e) => Err(e.to_string()),
        };

        let _ = fs::remove_dir_all(&tmp_dir);

        match run_res {
            Ok((true, stdout_s, _)) if pi_output_looks_like_error(&stdout_s) => {
                let tail: String = stdout_s.trim().chars().take(200).collect();
                last_err = tail.clone();
                if attempt_idx + 1 < attempt_models.len() {
                    continue;
                }
                record_host_cli_call(vault, cli_path, step, &started_iso, chars_in, 0, false);
                circuit_record_failure(cli_path, &tail);
                return CliCallOutcome::Failed(tail);
            }
            Ok((true, stdout_s, _)) => {
                if kind == "pi" && !eff_model.is_empty() {
                    *PI_WORKING_MODEL.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(eff_model.clone());
                }
                let chars_out = stdout_s.chars().count();
                record_host_cli_call(vault, cli_path, step, &started_iso, chars_in, chars_out, true);
                circuit_record_success(cli_path);
                let cli_name = Path::new(cli_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| cli_path.to_string());
                record_usage_log("cli", &cli_name, eff_model, chars_in, chars_out, None, None);
                return CliCallOutcome::Ok(stdout_s);
            }
            Ok((false, stdout_s, stderr_s)) => {
                let raw_err = if !stderr_s.trim().is_empty() {
                    stderr_s.trim()
                } else {
                    stdout_s.trim()
                };
                let tail: String = raw_err
                    .chars()
                    .rev()
                    .take(200)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                last_err = if tail.is_empty() {
                    "CLI exited non-zero".to_string()
                } else {
                    tail
                };
                if kind == "pi" && attempt_idx + 1 < attempt_models.len() {
                    continue;
                }
                record_host_cli_call(vault, cli_path, step, &started_iso, chars_in, 0, false);
                circuit_record_failure(cli_path, &last_err);
                return CliCallOutcome::Failed(last_err);
            }
            Err(e) => {
                last_err = e;
                record_host_cli_call(vault, cli_path, step, &started_iso, chars_in, 0, false);
                circuit_record_failure(cli_path, &last_err);
                return CliCallOutcome::Failed(last_err);
            }
        }
    }

    CliCallOutcome::Failed(if last_err.is_empty() {
        "CLI call failed".to_string()
    } else {
        last_err
    })
}

pub fn complete(
    vault: Option<&Path>,
    prompt: &str,
    step: &str,
    cli_override: Option<&str>,
    model_override: Option<&str>,
) -> Result<String, String> {
    complete_for_agent(vault, prompt, step, None, cli_override, model_override)
}

pub fn complete_for_agent(
    vault: Option<&Path>,
    prompt: &str,
    step: &str,
    agent_opt: Option<&str>,
    cli_override: Option<&str>,
    model_override: Option<&str>,
) -> Result<String, String> {
    let (steps, keys, specs) =
        plan_channels_for_agent(vault, agent_opt, cli_override, model_override);
    let spec_map: BTreeMap<String, ApiSpec> = specs
        .into_iter()
        .map(|s| (format!("api:{}", s.name), s))
        .collect();
    let mov = resolve_model_override(model_override, &keys);

    let mut errors: Vec<String> = Vec::new();
    let mut deferred_msg: Option<String> = None;

    for (kind, detail) in steps {
        if let Some(spec) = spec_map.get(&kind) {
            let Some(api_key) = keys.get(&spec.name) else {
                continue;
            };
            let model = if !mov.is_empty() {
                mov.clone()
            } else {
                let mut locked = LOCKED_MODELS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = locked.get(&spec.name) {
                    m.clone()
                } else {
                    let cat = fetch_catalog_ids(spec, api_key);
                    let chosen = lock_flagship(&cat, &spec.default_model);
                    locked.insert(spec.name.clone(), chosen.clone());
                    chosen
                }
            };
            match call_http_provider(spec, api_key, &model, prompt) {
                Ok((text, ti, to)) => {
                    record_usage_log(
                        "api",
                        &spec.name,
                        &model,
                        prompt.chars().count(),
                        text.chars().count(),
                        ti,
                        to,
                    );
                    return Ok(text);
                }
                Err(e) => {
                    let short: String = e.chars().take(160).collect();
                    errors.push(format!("{kind}: {short}"));
                }
            }
        } else if kind == "cli" {
            match call_host_cli(vault, &detail, prompt, step, &mov, &keys) {
                CliCallOutcome::Ok(text) => return Ok(text),
                CliCallOutcome::Deferred(msg) => deferred_msg = Some(msg),
                CliCallOutcome::Failed(err) => {
                    let short: String = err.chars().take(160).collect();
                    errors.push(format!("cli: {short}"));
                }
            }
        }
    }

    if !errors.is_empty() {
        return Err(format!("all model channels failed: {}", errors.join(" | ")));
    }
    if let Some(def) = deferred_msg {
        return Err(def);
    }
    Err(format!(
        "skipped: no API key and no logged-in CLI; set a *_API_KEY or log in one of: {}",
        PATH_NAMES.join(", ")
    ))
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*KEY_LINE_RE,
        &*NAMED_LINE_RE,
        &*LIST_BULLET_RE,
        &*KNOWN_KEY_RE,
        &*LABEL_KEY_RE,
    ] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pi_and_agy_probe_and_confinement() {
        assert_eq!(
            cli_kind_and_probe("/opt/homebrew/bin/pi"),
            ("pi".to_string(), Some(vec!["--list-models".to_string()]))
        );
        assert_eq!(
            cli_kind_and_probe("/usr/local/bin/agy"),
            ("antigravity".to_string(), Some(vec!["models".to_string()]))
        );
        let empty = BTreeMap::new();
        assert_eq!(gate_cli_probe("pi:ok", false, &empty), "pi:ok");
        assert_eq!(
            gate_cli_probe("antigravity:ok", false, &empty),
            "antigravity:ok"
        );
        assert_eq!(
            gate_cli_probe("codex:ok", false, &empty),
            "codex:reads-account"
        );
        assert_eq!(gate_cli_probe("codex:ok", true, &empty), "codex:ok");
    }

    #[test]
    fn test_pi_and_agy_readonly_argv() {
        let p = Path::new("/tmp/prompt.md");
        let (pi_argv, pi_stdin) =
            build_cli_text_argv("/opt/homebrew/bin/pi", p, "hello", "gemini-app/gemini-hydrogen");
        assert!(!pi_stdin);
        assert_eq!(
            pi_argv,
            vec![
                "/opt/homebrew/bin/pi",
                "--print",
                "--no-tools",
                "--no-session",
                "--model",
                "gemini-app/gemini-hydrogen",
                "hello",
            ]
        );

        let (agy_argv, agy_stdin) =
            build_cli_text_argv("/usr/local/bin/agy", p, "hello", "gemini-4-hydrogen-low");
        assert!(!agy_stdin);
        assert_eq!(
            agy_argv,
            vec![
                "/usr/local/bin/agy",
                "--disable-slash-commands",
                "--output-format",
                "text",
                "--sandbox",
                "--model",
                "gemini-4-hydrogen-low",
                "-p",
                "hello",
            ]
        );
    }

    #[test]
    fn test_pi_models_parser_and_error_detector() {
        let sample = "\
provider    model              context  max-out  thinking  images
xai         grok-4.6           500K     500K     yes       yes
cursor      default            200K     64K      yes       yes
gemini-app  gemini-hydrogen    512K     16.4K    yes       yes
";
        let ranked = parse_pi_models_output(sample);
        assert_eq!(ranked[0], "gemini-app/gemini-hydrogen");
        assert_eq!(ranked[1], "cursor/default");
        assert_eq!(ranked[2], "xai/grok-4.6");

        assert!(pi_output_looks_like_error(
            "xai API error (402): 402 \"You have run out of credits\""
        ));
        assert!(pi_output_looks_like_error(
            "API Error: Unable to connect to API (ConnectionRefused)"
        ));
        assert!(!pi_output_looks_like_error(
            "{\"decisions\": [{\"entity\": \"db\", \"val\": \"no fk\", \"old\": \"\", \"ts\": \"10:00\"}]}"
        ));
    }
}
