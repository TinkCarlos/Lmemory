use crate::markdown::parse_page_turns;
use crate::markdown::split_frontmatter;
use crate::redact::{is_secret_page, redact};
use crate::tokenize::compact_norm;
use crate::zones;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryItem {
    #[serde(default)]
    pub kind: String, // decision | fact | preference | guardrail | correction
    #[serde(default)]
    pub scope: String, // project | global
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub slot: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub old_value: String,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub turn_idx: usize,
    #[serde(default)]
    pub aliases: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SkillAction {
    Noop {
        #[serde(default)]
        reason: String,
    },
    Create {
        #[serde(default)]
        slug: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        use_when: String,
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        pitfalls: Vec<String>,
        #[serde(default)]
        verify_cmd: String,
        #[serde(default)]
        confidence: String,
    },
    Update {
        #[serde(default)]
        skill_id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        use_when: String,
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        pitfalls: Vec<String>,
        #[serde(default)]
        verify_cmd: String,
        #[serde(default)]
        reason: String,
        #[serde(default)]
        promote: bool,
    },
    Merge {
        #[serde(default)]
        keep_id: String,
        #[serde(default)]
        drop_ids: Vec<String>,
        #[serde(default)]
        name: String,
        #[serde(default)]
        use_when: String,
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        pitfalls: Vec<String>,
        #[serde(default)]
        verify_cmd: String,
        #[serde(default)]
        reason: String,
    },
    Retire {
        #[serde(default)]
        skill_id: String,
        #[serde(default)]
        reason: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ReflectionResult {
    pub items: Vec<MemoryItem>,
    pub skill_actions: Vec<SkillAction>,
    pub covered_turns: usize,
    pub failed_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RawTurnRef<'a> {
    pub hm: &'a str,
    pub ask: &'a str,
    pub answer: &'a str,
    pub actions: &'a [String],
}

/// Multilingual structural guardrail cue detector across 14+ major language families (excludes ordinary one-off edits like "改成 admin123").
static MULTI_CORR_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?ix)
        (?:以后都|以后一律|下次不要|下次一定|不要再|别再|禁止|严禁|必须先|记住|一律|锁死|纠正|纠错|搞错|说错|弄错|你错了|不对[，,。！!]|这个就不对|这不对|改的还是不对|改错了?|写错了?|改坏了?|删错了?|漏改了?|不是改这里|代码错了|动错了|没跑测试|没有跑测试|没执行测试|没有执行测试|漏跑测试|忘了测试|没验证|没有验证|建议不对|说的不对|方案不对|理解错了?|判断错了?)
        | \b(?:from\s+now\s+on|that'?s\s+wrong|that\s+is\s+wrong|you\s+got\s+it\s+wrong|don'?t\s+ever|never\s+(?:again|use|modify|push|skip)|stop\s+doing|always\s+(?:use|run|verify)|remember\s+to\s+(?:never|always)|didn'?t\s+run\s+test|forgot\s+to\s+test|must\s+not|wrong\s+edit|bad\s+advice)\b
        | (?:それは間違い|間違いだ|してはいけない|てはいけない|してはいけません|必ず.{1,24}(?:して|から)|今後は必ず|使わないで|忘れてはいけない)
        | (?:틀렸|잘못됐|절대\s*하지\s*마|하지\s*마세요|반드시\s*.{1,20}(?:해야|하세요)|대신\s*.{1,20}사용)
        | \b(?:ne\s+jamais|il\s+faut\s+toujours|nous\s+avons\s+décidé|c'est\s+faux|au\s+lieu\s+de|interdit\s+de)\b
        | \b(?:niemals|nie\s+wieder|immer\s+zuerst|das\s+ist\s+falsch|wir\s+haben\s+entschieden|stattdessen)\b
        | \b(?:nunca\s+(?:más|uses|modifiques)|siempre\s+debe|eso\s+está\s+mal|decidimos\s+(?:usar|migrar))\b
        | \b(?:никогда\s+не|всегда\s+нужно|это\s+неверно|вместо\s+этого|запрещено)\b
        | (?:يجب\s+عدم|لا\s+تستخدم\s+أبداً|حظر\s+|بدلاً\s+من)
        | (?:हमेशा\s+.*चाहिए|कभी\s+नहीं|गलत\s+है)
        | (?:ห้าม|ต้องไม่|เสมอ)
        | \b(?:không\s+bao\s+giờ|phải\s+luôn|đã\s+quyết\s+định)\b
        ",
    )
    .unwrap()
});

static BETTER_SUGGESTION_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?ix)
        (?:建议以后|最好以后|以后尽量|以后统一|以后优先|推荐以后|更好的做法是|更好的方式是|更好的方案是|最佳实践是|通用规则|全局规则)
        | \b(?:better\s+(?:approach|practice|way)\s+is|prefer\s+to\s+always|best\s+practice\s+(?:here\s+)?is|we\s+should\s+always|recommend\s+always)\b
        | (?:今後は.{1,24}(?:方がよい|ほうがいい|推奨))
        | (?:앞으로는.{1,24}(?:하는\s*게\s*좋|권장))
        ",
    )
    .unwrap()
});

static OVERRIDE_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:改成|改为|改回|改用|换成|换回|换用|\binstead\s+of\b|\bchange\s+to\b|\bswitch\s+to\b)").unwrap()
});
static MID_INTERROGATIVE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:对不对|是不是|好不好|行不行|可不可以|能不能|有没有)").unwrap());

static RHETORICAL_TAIL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:不是吗|对不对|是不是|难道不是|对吧|好不好|行不行|可不可以|能不能|isn'?t\s+it|right\?)\s*[？?؟¿！!。]*\s*$")
        .unwrap()
});
static SELF_CORR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"我(?:说错了?|搞错了?|弄错了?|写错了?|理解错了?)").unwrap());
static ARROW_INLINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(.+?)\s*(?:→|->)\s*(.+)").unwrap());
static LEAD_DISCOURSE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?ix)^(?:(?:いや|아니|non|nein|no|нет|不对|不是|错了|啊|嗯|well|actually|also|remember\s+to)[，,、。！!\s:：]+)+")
        .unwrap()
});

static AI_MISSING_TEST_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)没跑测试|没有跑测试|没执行测试|忘了测试|漏跑测试|没验证|didn'?t\s+run\s+test|forgot\s+to\s+test|without\s+testing|テストを実行せず|テスト通過後|테스트.*실행").unwrap()
});
static AI_WRONG_EDIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)改错了?|写错了?|改坏了?|删错了?|wrong\s+edit|edited\s+the\s+wrong|modify\s+.*\s+directly|間違いだ").unwrap()
});
static AI_BAD_ADVICE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)建议不对|说的不对|理解错了?|判断错了?|方案不对|说错了?|搞错了?|你错了|bad\s+advice|that'?s\s+wrong|you\s+got\s+it\s+wrong|c'est\s+faux|das\s+ist\s+falsch").unwrap()
});
static GLOBAL_LEAK_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:/Users/[^\s`'"）)]+|/home/[^\s`'"）)]+|[A-Z]:\\[^\s`'"）)]+|~/[^\s`'"）)]+|\b(?:src|scripts|tests|extras|bin|docs|bench)/[A-Za-z0-9_./-]+\.[a-z0-9]{1,5}\b)"#).unwrap()
});
static DESKTOP_APP_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:~/Library/|~/\.config/|~/\.dbeaver|/Applications/|/Users/[^/\s`'"）)]+/Library/|/Users/[^/\s`'"）)]+/\.config/|/Users/[^/\s`'"）)]+/\.codex/|/Users/[^/\s`'"）)]+/\.dbeaver|/home/[^/\s`'"）)]+/\.config/|/home/[^/\s`'"）)]+/\.dbeaver)"#).unwrap()
});

static PENDING_CAND_ZH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^- （(\d{2}:\d{2})）(.*) — 项目 (.*?)，会话 `(?:claude|codex|cursor|antigravity|pi):([0-9A-Za-z?-]+)`，命中「(.*?)」，(.+)$").unwrap()
});
static PENDING_CAND_EN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^- \((\d{2}:\d{2})\) (.*) — project (.*?), session `(?:claude|codex|cursor|antigravity|pi):([0-9A-Za-z?-]+)`, cue "(.*?)", (.+)$"#).unwrap()
});

pub fn classify_category(text: &str, explicit: Option<&str>) -> String {
    if let Some(cat) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return cat.to_lowercase();
    }
    if AI_MISSING_TEST_RE.is_match(text) {
        "missing_test".into()
    } else if AI_WRONG_EDIT_RE.is_match(text) {
        "wrong_edit".into()
    } else if AI_BAD_ADVICE_RE.is_match(text) {
        "bad_advice".into()
    } else {
        "process_rule".into()
    }
}

pub fn clean_rule_sentence(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = LEAD_DISCOURSE_RE.replace(&flat, "").trim().to_string();
    let chosen = if stripped.chars().count() >= 6 { stripped } else { flat };
    if chosen.chars().count() <= max_chars {
        chosen
    } else {
        let cut: String = chosen.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

pub fn detect_override_cue(text: &str) -> bool {
    detect_correction_cue(text).is_some() || OVERRIDE_CUE_RE.is_match(text) || text.contains('→')
}

/// Detect recurring scheduled automation / SOP template sessions that contain no post-turn correction.
pub fn is_scheduled_sop_template_session(turns: &[RawTurnRef<'_>]) -> bool {
    if turns.is_empty() || turns.len() > 2 {
        return false;
    }
    let first = turns[0].ask.trim();
    if first.chars().count() < 120 {
        return false;
    }
    let sop_signals = [
        "请严格按", "闭环流程", "早班", "定时任务", "每轮先运行", "启动前第一步",
        "严禁触碰", "should_skip_run", "SKILL.md", "防限流", "主节奏", "cron", "scheduled run",
    ];
    let hits = sop_signals.iter().filter(|s| first.contains(**s)).count();
    if hits < 2 {
        return false;
    }
    !turns.iter().skip(1).any(|t| detect_correction_cue(t.ask).is_some())
}

static SQL_OR_FENCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)```|(?:^\s*(?:--\s*[^\n]*\n\s*)*(?:SELECT\s+.+?\bFROM\b|INSERT\s+INTO\b|UPDATE\s+\S+\s+SET\b|DELETE\s+FROM\b|CREATE\s+(?:TABLE|UNIQUE\s+INDEX|INDEX|VIEW)\b|ALTER\s+TABLE\b|DROP\s+(?:TABLE|INDEX|VIEW)\b))|\bSELECT\b[\s\S]{1,400}\bFROM\b[\s\S]{1,300}\b(?:WHERE|ORDER\s+BY|GROUP\s+BY|JOIN|LIMIT)\b").unwrap()
});

static ONE_OFF_COMMIT_AUTH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)(?:授权仅暂存|仅暂存并提交|将本轮.*?提交并?推送|提交并?推送(?:本轮|本次|到\s*origin)|把本轮.*?(?:提交|推送)).*(?:本轮|本次|\d+\s*个(?:目标)?文件|origin/|Jenkins|Phase\s*\d)").unwrap()
});

static ONE_OFF_TASK_PROMPT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)^\s*(?:依据|基于|参照|对照|只读核对|只读审计|只读检查|按上述|按本轮)\s+[^。\n]{0,160}(?:第\s*[一二三四五六七八九十\d]+\s*[章节行段页]|\.(?:md|rs|py|ts|js|json|sql)\b|/\.gemini/|1[）)])").unwrap()
});

static SLASH_CMD_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)^\s*(?:(?:请|先|继续|使用|用|按|执行|运行)\s*)*(?:/(?:develop-closed-loop|bug-fixing|talking-us|write-design-doc|code-review|code-review-multiagent|test-case|poteto-mode|pstack|plan|goal|swarm)\b)").unwrap()
});

static TASK_LOCATOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)(?:第\s*\d+(?:\s*[-–—]\s*\d+)?\s*行|1[）)].*2[）)]|轻量修复|只读核对|只读审计|隔离对比|评估暴露出|origin/|Jenkins|Phase\s*\d)").unwrap()
});

static DURABLE_RULE_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)^\s*(?:以后都|以后一律|下次不要|下次一定|不要再|别再|禁止|严禁|必须先|记住|一律|不对[，,。！!]|改错了?|写错了?|建议以后|最好以后|from\s+now\s+on|never\s+(?:again|use|edit)|don'?t\s+ever|that'?s\s+wrong)").unwrap()
});

/// Filter raw SQL, one-off commit/push authorizations, and one-off task delegation prompts from local guardrail fallback.
pub fn is_non_guardrail_one_off_prompt(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if SQL_OR_FENCE_RE.is_match(trimmed) || ONE_OFF_COMMIT_AUTH_RE.is_match(trimmed) || ONE_OFF_TASK_PROMPT_RE.is_match(trimmed) {
        return true;
    }
    if SLASH_CMD_START_RE.is_match(trimmed)
        && (TASK_LOCATOR_RE.is_match(trimmed) || (!trimmed.contains("每次对话") && !trimmed.contains("以后") && !trimmed.contains("通用规则")))
    {
        return true;
    }
    if trimmed.chars().count() > 160
        && !DURABLE_RULE_HEAD_RE.is_match(trimmed)
        && TASK_LOCATOR_RE.is_match(trimmed)
    {
        return true;
    }
    false
}

/// Check whether text leaks local user/repo paths or the project name, preventing unsafe global promotion.
pub fn has_project_specific_leak(text: &str, project_name: &str) -> bool {
    if GLOBAL_LEAK_PATH_RE.is_match(text) {
        return true;
    }
    let pn = project_name.trim();
    if pn.chars().count() >= 2 && !matches!(pn.to_lowercase().as_str(), "general" | "unscoped" | "unknown" | "未归类" | "未知") {
        let lower = text.to_lowercase();
        let needle = pn.to_lowercase();
        if pn.is_ascii() {
            let bytes = lower.as_bytes();
            let nlen = needle.len();
            let mut from = 0usize;
            while let Some(pos) = lower[from..].find(&needle) {
                let s = from + pos;
                let e = s + nlen;
                let left_ok = s == 0 || !(bytes[s - 1].is_ascii_alphanumeric() || bytes[s - 1] == b'_');
                let right_ok = e == bytes.len() || !(bytes[e].is_ascii_alphanumeric() || bytes[e] == b'_');
                if left_ok && right_ok {
                    return true;
                }
                from = s + 1;
            }
            return false;
        }
        return lower.contains(&needle);
    }
    false
}

/// Skill scope leak check: allows cross-project desktop/user-app paths (e.g. `~/Library/...`, `/Applications/...`, `~/.config/...`)
/// as `global` unless the skill mentions repo-local paths (`/Users/.../projects/...`, `src/...`) or `project_name`.
pub fn has_skill_project_leak(text: &str, project_name: &str) -> bool {
    let scrubbed = DESKTOP_APP_PATH_RE.replace_all(text, "<app-path>/");
    has_project_specific_leak(&scrubbed, project_name)
}

/// Detect a correction/prohibition/override cue in ANY language while rejecting questions & self-corrections.
pub fn detect_correction_cue(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("[$")
        || trimmed.starts_with("# Files mentioned")
        || trimmed.contains("你是主 agent")
        || trimmed.contains("PASSWORD=")
        || trimmed.contains("SECRET_KEY=")
        || trimmed.contains("API_KEY=")
    {
        return None;
    }
    for raw_sent in text.split_inclusive(&['。', '！', '!', '？', '?', '؟', '\n'][..]) {
        let s = raw_sent.trim();
        if s.is_empty() || SELF_CORR_RE.is_match(s) || MID_INTERROGATIVE_RE.is_match(s) || RHETORICAL_TAIL_RE.is_match(s) {
            continue;
        }
        let tp = s.trim_end_matches(&['。', '！', '!', ' '][..]);
        if tp.ends_with(&['吗', '呢', '么', '？', '?', '؟'][..]) {
            continue;
        }
        if let Some(m) = MULTI_CORR_CUE_RE.find(s) {
            return Some((classify_category(s, None), m.as_str().to_string()));
        }
        if let Some(m) = BETTER_SUGGESTION_CUE_RE.find(s) {
            return Some(("better_practice".into(), m.as_str().to_string()));
        }
    }
    None
}

/// Deterministic multilingual extraction fallback starting from `start_idx` while reading `start_idx - 1` for context (no LLM required).
pub fn extract_from_turns_local(project: &str, turns: &[RawTurnRef<'_>], start_idx: usize) -> Vec<MemoryItem> {
    let mut items = Vec::new();
    for (idx, t) in turns.iter().enumerate().skip(start_idx) {
        let ask = t.ask.trim();
        if ask.is_empty() || ask.chars().count() > 1000 || is_non_guardrail_one_off_prompt(ask) {
            continue;
        }
        if let Some(caps) = ARROW_INLINE_RE.captures(ask) {
            let (old_v, new_v) = (clean_rule_sentence(&caps[1], 180), clean_rule_sentence(&caps[2], 240));
            if !old_v.is_empty() && !new_v.is_empty() {
                items.push(MemoryItem {
                    kind: "correction".into(),
                    scope: "project".into(),
                    entity: project.to_string(),
                    slot: compact_norm(&old_v).chars().take(24).collect(),
                    value: new_v,
                    old_value: old_v,
                    when: String::new(),
                    category: "process_rule".into(),
                    ts: t.hm.to_string(),
                    turn_idx: idx,
                    aliases: String::new(),
                });
                continue;
            }
        }
        if let Some((cat, _)) = detect_correction_cue(ask) {
            let prev = idx.checked_sub(1).and_then(|pi| turns.get(pi));
            let prev_is_corr = prev.is_some_and(|p| detect_correction_cue(p.ask).is_some());
            let when = if let Some(p) = prev.filter(|_| !prev_is_corr) {
                clean_rule_sentence(p.ask, 100)
            } else {
                String::new()
            };
            let wrong = if let Some(p) = prev.filter(|_| !prev_is_corr) {
                clean_rule_sentence(p.answer, 140)
            } else {
                String::new()
            };
            let rule = clean_rule_sentence(ask, 280);
            items.push(MemoryItem {
                kind: "guardrail".into(),
                scope: String::new(), // leave empty so upsert_guardrail infers global vs project conservatively
                entity: project.to_string(),
                slot: compact_norm(if !when.is_empty() { &when } else { &rule }).chars().take(24).collect(),
                value: rule,
                old_value: wrong,
                when,
                category: cat,
                ts: t.hm.to_string(),
                turn_idx: idx,
                aliases: String::new(),
            });
        }
    }
    items
}

#[derive(Deserialize)]
struct LlmExtractResp {
    items: Vec<MemoryItem>,
    #[serde(default)]
    skill_actions: Vec<Value>,
}

fn format_skills_ctx_with_pending(existing_skills: &str, pending_actions: &[SkillAction]) -> String {
    let mut lines: Vec<String> = if existing_skills.trim().is_empty() {
        Vec::new()
    } else {
        vec![existing_skills.trim().to_string()]
    };
    for act in pending_actions {
        let row = match act {
            SkillAction::Noop { .. } => continue,
            SkillAction::Create { slug, name, scope, use_when, steps, confidence, .. } => {
                let st = if confidence.trim().eq_ignore_ascii_case("high") { "active" } else { "draft" };
                let step_prev: String = steps.iter().take(2).cloned().collect::<Vec<_>>().join("; ").chars().take(72).collect();
                format!(
                    "- [pending-in-session] slug={slug} (use skill_id=\"{slug}\" to update/promote/retire) scope={scope} status={st} name=\"{name}\" when=\"{use_when}\" | steps: {step_prev}"
                )
            }
            SkillAction::Update { skill_id, name, reason, promote, .. } => {
                format!("- [pending-update] target={skill_id} promote={promote} name=\"{name}\" reason=\"{reason}\"")
            }
            SkillAction::Merge { keep_id, drop_ids, reason, .. } => {
                format!("- [pending-merge] keep={keep_id} drop={} reason=\"{reason}\"", drop_ids.join(","))
            }
            SkillAction::Retire { skill_id, reason } => {
                format!("- [pending-retire] target={skill_id} reason=\"{reason}\"")
            }
        };
        lines.push(row.chars().take(220).collect::<String>());
    }
    if lines.is_empty() {
        "(none)".into()
    } else {
        lines.join("\n")
    }
}

/// Unified language-agnostic LLM structured reflection returning durable items + Skill lifecycle actions.
pub fn reflect_from_turns_llm(
    vault: &Path,
    agent: &str,
    project: &str,
    turns: &[RawTurnRef<'_>],
    prior_bullets: &[String],
    existing_guardrails: &str,
    existing_skills: &str,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Result<ReflectionResult, String> {
    if turns.is_empty() {
        return Ok(ReflectionResult::default());
    }
    let mut all_items: Vec<MemoryItem> = Vec::new();
    let mut all_actions: Vec<SkillAction> = Vec::new();
    let mut covered_turns = 0usize;
    let mut failed_error: Option<String> = None;
    let mut chunk = String::new();
    let mut start_idx: usize;
    let mut idx = 0usize;
    const SEG_CHARS: usize = 8500;
    let guard_ctx = if existing_guardrails.trim().is_empty() { "(none)" } else { existing_guardrails.trim() };

    while idx < turns.len() {
        chunk.clear();
        start_idx = idx;
        while idx < turns.len() {
            let t = &turns[idx];
            let act_block = if t.actions.is_empty() {
                String::new()
            } else {
                let mut acc = String::new();
                for a in t.actions {
                    let line = format!("  - {}\n", crate::redact::redact_secrets_always(a));
                    if acc.chars().count() + line.chars().count() > 1400 {
                        break;
                    }
                    acc.push_str(&line);
                }
                if acc.is_empty() { String::new() } else { format!("Actions:\n{acc}") }
            };
            let block = format!(
                "[Turn {} @ {}]\nUser: {}\n{}Agent: {}\n\n",
                idx + 1,
                t.hm,
                redact(t.ask.trim()),
                act_block,
                redact(t.answer.trim())
            );
            if !chunk.is_empty() && chunk.chars().count() + block.chars().count() > SEG_CHARS {
                break;
            }
            chunk.push_str(&block);
            idx += 1;
            if chunk.chars().count() >= SEG_CHARS {
                break;
            }
        }
        let skill_ctx = format_skills_ctx_with_pending(existing_skills, &all_actions);
        let state_ctx = if prior_bullets.is_empty() && all_items.is_empty() {
            "(none yet)".to_string()
        } else {
            let mut lines = prior_bullets.to_vec();
            for it in all_items.iter().rev().take(12).rev() {
                lines.push(format!("- [{}] {}={}", it.entity, it.slot, it.value));
            }
            lines.join("\n")
        };
        let prompt = format!(
            "Perform post-session reflection on this coding/assistant conversation segment in ANY language (or mixed languages) for project \"{}\".\n\
             Extract ONLY genuinely new, durable, actionable outcomes across two layers:\n\
             1. `items`:\n\
                - `decision` / `fact` / `preference` / `correction`: concrete choices, settled configs, preferences, intra-session overrides (`old_value` -> `value`).\n\
                - `guardrail`: concise 1-2 sentence (<=120 chars) red-line anti-mistake rules (`wrong_edit` | `bad_advice` | `missing_test` | `better_practice` | `process_rule`). Skip if already covered in Existing active guardrails below.\n\
             2. `skill_actions` (Balanced mode — extract reusable multi-step workflows >=2 concrete steps so future sessions can replay directly without re-analyzing configs or UIs):\n\
                Eligible skill types:\n\
                (a) CLI / build / deploy / validation procedures with concrete commands and checks;\n\
                (b) Environment / database / tunnel / service configuration & usage runbooks (mine `Actions:` and `Agent:` for exact config file paths, tunnel/port setup, non-secret driver/connection properties, read-only vs write rules, and verification queries/commands; replace any real password/token/key with `<DB_PASSWORD>` or `<API_TOKEN>`, NEVER copy raw passwords);\n\
                (c) Desktop software & browser operation workflows (capture target app name or portal URL, network/login prerequisites, concrete navigation path / UI labels / selectors / `ego-browser` or `cua-driver` actions, and observable completion checks).\n\
                Precision & deduplication rules:\n\
                - Base deduplication ONLY on the \"Existing managed auto-skills\" list provided below—IGNORE any skills or memories loaded by your own CLI host environment.\n\
                - If an existing skill listed below covers the same software, portal, or database ONLY at a high level and misses concrete config file paths, host/port mappings, UI navigation labels, selectors, or commands observed in `Actions:`, DO NOT emit `noop`—emit `update` (or `create` if not listed below) with the complete executable steps.\n\
                - Skip pure Q&A, static code/API explanations, one-off lookups without a reusable workflow, trivial single-step actions, and scheduled cron SOP checklists.\n\
                - Do NOT synthesize `skill_actions` from pure Q&A or static code/API explanations when no operational workflow (config change, desktop/browser UI steps, or command execution/verification) was actually executed in the session—record API/code facts in `items` only and emit `noop` for `skill_actions`.\n\
                - Prefer `update` or `merge` when an existing auto-skill listed below already targets the same software, portal, or database connection instead of creating duplicates.\n\
                Actions:\n\
                - `noop`: {{\"action\":\"noop\",\"reason\":\"...\"}} when existing skills cover it or nothing procedural is worth saving.\n\
                - `create`: {{\"action\":\"create\",\"slug\":\"lmemory-auto-...\",\"name\":\"...\",\"scope\":\"project|global\",\"use_when\":\"...\",\"steps\":[\"...\"],\"pitfalls\":[\"...\"],\"verify_cmd\":\"...\",\"confidence\":\"high|medium\"}} (use `high` ONLY when executed and verified end-to-end in session; otherwise `medium`).\n\
                - `update`: {{\"action\":\"update\",\"skill_id\":\"S... or lmemory-auto-...\",\"name\":\"...\",\"use_when\":\"...\",\"steps\":[\"...\"],\"pitfalls\":[\"...\"],\"verify_cmd\":\"...\",\"reason\":\"...\",\"promote\":true|false}} when an existing auto-skill needs new steps, pitfalls, fixed commands, or promotion.\n\
                - `merge`: {{\"action\":\"merge\",\"keep_id\":\"S...\",\"drop_ids\":[\"S...\"],\"name\":\"...\",\"use_when\":\"...\",\"steps\":[\"...\"],\"pitfalls\":[\"...\"],\"verify_cmd\":\"...\",\"reason\":\"...\"}} when two existing auto-skills overlap.\n\
                - `retire`: {{\"action\":\"retire\",\"skill_id\":\"S...\",\"reason\":\"...\"}} when an existing auto-skill is obsolete, wrong, or superseded.\n\
             CRITICAL filters & scope rules:\n\
             - Exclude recurring scheduled/cron SOP checklists from Turn 1 prompts unless the user corrected a mistake.\n\
             - Use `\"global\"` for cross-project desktop software/browser workflows that do not reference project-specific repos or project names; use `\"project\"` for project-specific databases, services, or repos (default to `\"project\"` when uncertain).\n\
             - Output `{{\"items\":[],\"skill_actions\":[]}}` for chitchat or pure Q&A.\n\
             - Preserve original language & exact commands/paths/URLs/UI labels/identifiers. Output ONLY valid JSON: {{\"items\":[{{\"kind\":\"decision|fact|preference|correction|guardrail\",\"scope\":\"project|global\",\"entity\":\"...\",\"slot\":\"...\",\"value\":\"...\",\"old_value\":\"...\",\"when\":\"...\",\"category\":\"wrong_edit|bad_advice|missing_test|better_practice|process_rule\",\"ts\":\"HH:MM\",\"turn_idx\":1,\"aliases\":\"...\"}}],\"skill_actions\":[...]}}.\n\n\
             Existing active guardrails (avoid duplicates):\n{}\n\nExisting managed auto-skills (update/merge/retire instead of duplicating):\n{}\n\nPrior state:\n{}\n\nSegment (turns {}..{}):\n{}",
            if project.is_empty() { "general" } else { project },
            guard_ctx,
            skill_ctx,
            state_ctx,
            start_idx + 1,
            idx,
            chunk
        );
        let raw = match crate::llm::complete_for_agent(Some(vault), &prompt, "distill", Some(agent), cli_opt, model_opt) {
            Ok(r) => r,
            Err(e) => {
                if covered_turns > 0 {
                    failed_error = Some(e);
                    break;
                }
                return Err(e);
            }
        };
        let mut parsed_ok = false;
        if let (Some(s), Some(e)) = (raw.find('{'), raw.rfind('}')) {
            if s <= e {
                if let Ok(parsed) = serde_json::from_str::<LlmExtractResp>(&raw[s..=e]) {
                    parsed_ok = true;
                    for mut it in parsed.items.into_iter().take(12) {
                        if it.value.trim().is_empty() { continue; }
                        let mut sc = if it.scope.trim().eq_ignore_ascii_case("global") { "global".to_string() } else { "project".to_string() };
                        if it.kind.is_empty() { it.kind = "decision".into(); }
                        if it.kind == "guardrail" && sc == "global" && has_project_specific_leak(&format!("{} {} {}", it.when, it.old_value, it.value), project) {
                            sc = "project".into();
                        }
                        it.scope = sc;
                        all_items.push(it);
                    }
                    for raw_act in parsed.skill_actions.into_iter().take(6) {
                        if let Ok(mut act) = serde_json::from_value::<SkillAction>(raw_act) {
                            if let SkillAction::Create { ref mut slug, ref mut scope, ref name, ref use_when, ref steps, ref pitfalls, ref verify_cmd, .. } = act {
                                if name.trim().is_empty() || use_when.trim().is_empty() || steps.iter().filter(|s| !s.trim().is_empty()).count() < 2 {
                                    continue;
                                }
                                let sc_g = scope.trim().eq_ignore_ascii_case("global");
                                let comb = format!("{name} {use_when} {} {} {verify_cmd}", steps.join(" "), pitfalls.join(" "));
                                *scope = if sc_g && !has_skill_project_leak(&comb, project) { "global".into() } else { "project".into() };
                                let fb_id = format!("S{}", &crate::config::sha256_hex(format!("{}|{}", name.trim(), use_when.trim()).as_bytes())[..4]);
                                *slug = crate::ops::normalize_auto_slug(slug, name, &fb_id);
                            }
                            all_actions.push(act);
                        }
                    }
                }
            }
        }
        if !parsed_ok {
            let err = format!("invalid LLM JSON response: {}", raw.chars().take(160).collect::<String>());
            if covered_turns > 0 {
                failed_error = Some(err);
                break;
            }
            return Err(err);
        }
        covered_turns = idx;
    }
    Ok(ReflectionResult {
        items: dedupe_intra_session_items(all_items),
        skill_actions: all_actions,
        covered_turns,
        failed_error,
    })
}

/// Intra-session conflict & supersession resolution: later turns override earlier items sharing `(entity, slot)`.
pub fn dedupe_intra_session_items(items: Vec<MemoryItem>) -> Vec<MemoryItem> {
    let mut by_slot: HashMap<(String, String), usize> = HashMap::new();
    let mut out: Vec<MemoryItem> = Vec::new();
    for mut it in items {
        let ent_k = compact_norm(&it.entity);
        let slot_k = compact_norm(&it.slot);
        if !slot_k.is_empty() {
            if let Some(&prev_idx) = by_slot.get(&(ent_k.clone(), slot_k.clone())) {
                let prev = &out[prev_idx];
                if it.old_value.trim().is_empty() && prev.value != it.value {
                    it.old_value = prev.value.clone();
                }
                out[prev_idx] = it;
                continue;
            }
            by_slot.insert((ent_k, slot_k), out.len());
        }
        out.push(it);
    }
    out
}

pub fn format_item_bullet(item: &MemoryItem) -> String {
    let ts_suf = if item.ts.trim().is_empty() { String::new() } else { format!("（{}）", item.ts.trim()) };
    let head = if !item.old_value.trim().is_empty() {
        format!("- 原来 {} → 改成 {}{}", item.old_value.trim(), item.value.trim(), ts_suf)
    } else if !item.entity.trim().is_empty() && !item.value.contains(&item.entity) {
        format!("- {}：{}{}", item.entity.trim(), item.value.trim(), ts_suf)
    } else {
        format!("- {}{}", item.value.trim(), ts_suf)
    };
    let meta = serde_json::json!({
        "kind": item.kind,
        "scope": item.scope,
        "entity": item.entity,
        "slot": item.slot,
        "val": item.value,
        "old": item.old_value,
        "ts": item.ts,
        "aliases": item.aliases,
    });
    format!("{head} <!-- lmemory-item:{meta} -->")
}

/// Unified guardrail extractor across all languages (`--no-llm` uses multilingual cue detector; LLM mode evaluates raw turns).
pub fn extract_guardrails_from_vault(
    vault: &Path,
    all: bool,
    dry_run: bool,
    use_llm: bool,
    days: usize,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    let notes_dir = zones::path(vault, "05 时间日志/会话摘录");
    if !notes_dir.is_dir() {
        return serde_json::json!({"scanned_files":0,"candidates":0,"created":0,"merged":0,"superseded":0,"llm_used":false,"llm_failed_batches":0,"items":[]});
    }
    let cutoff = (days > 0).then(|| {
        crate::ops::effective_today().checked_sub_days(chrono::Days::new(days as u64)).unwrap_or(chrono::NaiveDate::MIN)
    });
    let cur_path = crate::ops::guardrails_cursor_path(vault);
    let mut cursor: BTreeMap<String, (i64, u64)> = if all && days == 0 {
        BTreeMap::new()
    } else {
        fs::read_to_string(&cur_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    };

    #[derive(Clone)]
    struct CandTurn {
        id: String, source_rel: String, project: String, project_root: String,
        prev_ask: String, prev_ans: String, user_text: String, category_guess: String, cand_line_idx: Option<usize>,
    }

    let mut md_files: Vec<PathBuf> = WalkDir::new(&notes_dir).into_iter().flatten()
        .filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .map(|e| e.path().to_path_buf()).collect();
    md_files.sort();

    let (mut cands, mut scanned_files, mut next_cursor) = (Vec::new(), 0usize, cursor.clone());
    for p in &md_files {
        let rel = p.strip_prefix(vault).map(|x| x.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if let Some(cut) = cutoff {
            if let Ok(fd) = chrono::NaiveDate::parse_from_str(&fname.chars().take(10).collect::<String>(), "%Y-%m-%d") {
                if fd < cut { continue; }
            }
        }
        let Ok(md) = fs::metadata(p) else { continue; };
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let size = md.len();
        if !all && cursor.get(&rel) == Some(&(mtime, size)) { continue; }
        let Ok(raw) = fs::read_to_string(p) else { continue; };
        let (meta, _) = split_frontmatter(&raw);
        if is_secret_page(&zones::canon(vault, &rel), &meta) { continue; }
        if let Some(cut) = cutoff {
            if let Some(fd) = meta.get("date").and_then(|d| chrono::NaiveDate::parse_from_str(&d.trim().chars().take(10).collect::<String>(), "%Y-%m-%d").ok()) {
                if fd < cut { continue; }
            }
        }
        scanned_files += 1;
        next_cursor.insert(rel.clone(), (mtime, size));
        let doc_type = meta.get("type").map(String::as_str).unwrap_or("");
        let proj = meta.get("project").cloned().unwrap_or_default();
        let proj_root = meta.get("project_root").cloned().unwrap_or_default();

        if doc_type == "correction-candidates" || fname.ends_with("纠正候选.md") || fname.ends_with("Correction candidates.md") {
            for (lidx, line) in raw.lines().enumerate() {
                let caps = PENDING_CAND_ZH_RE.captures(line).map(|c| (c[2].to_string(), c[3].to_string(), c[6].to_string()))
                    .or_else(|| PENDING_CAND_EN_RE.captures(line).map(|c| (c[2].to_string(), c[3].to_string(), c[6].to_string())));
                let Some((said, c_proj, tail)) = caps else { continue; };
                if !matches!(tail.as_str(), "待下次蒸馏判定" | "待蒸馏确认" | "pending the next distill") { continue; }
                if SQL_OR_FENCE_RE.is_match(&said) || (!use_llm && is_non_guardrail_one_off_prompt(&said)) { continue; }
                if let Some((cat, _)) = detect_correction_cue(&said) {
                    cands.push(CandTurn {
                        id: format!("c{}", cands.len()), source_rel: rel.clone(),
                        project: if matches!(c_proj.as_str(), "未知" | "unknown") { String::new() } else { c_proj },
                        project_root: String::new(), prev_ask: String::new(), prev_ans: String::new(),
                        user_text: said, category_guess: cat, cand_line_idx: Some(lidx),
                    });
                }
            }
            continue;
        }
        if doc_type != "session-excerpt" { continue; }
        let turns: Vec<_> = parse_page_turns(&meta, &raw).into_iter().filter(|t| !t.is_digest_bullet).collect();
        for (idx, t) in turns.iter().enumerate() {
            let ask = t.ask_raw.trim();
            if ask.is_empty() || ask.chars().count() > 1000 || SQL_OR_FENCE_RE.is_match(ask) { continue; }
            if !use_llm && is_non_guardrail_one_off_prompt(ask) { continue; }
            if let Some((cat, _)) = detect_correction_cue(ask) {
                let prev = idx.checked_sub(1).and_then(|pi| turns.get(pi));
                cands.push(CandTurn {
                    id: format!("t{}", cands.len()), source_rel: rel.clone(), project: proj.clone(),
                    project_root: proj_root.clone(), prev_ask: prev.map(|pt| pt.ask_raw.clone()).unwrap_or_default(),
                    prev_ans: prev.map(|pt| pt.ans_raw.clone()).unwrap_or_default(),
                    user_text: ask.to_string(), category_guess: cat, cand_line_idx: None,
                });
            }
        }
    }

    #[derive(Deserialize)]
    struct LlmItem {
        #[serde(default)] id: String, #[serde(default)] keep: bool, #[serde(default)] when: String,
        #[serde(default)] wrong: String, #[serde(default)] rule: String, #[serde(default)] scope: String, #[serde(default)] category: String,
    }
    #[derive(Deserialize)]
    struct LlmBatchResp { #[serde(default)] items: Vec<LlmItem> }

    let (mut llm_map, mut llm_used, mut llm_failed_batches, mut failed_files) = (HashMap::new(), false, 0usize, HashSet::new());
    if use_llm && !cands.is_empty() {
        for chunk in cands.chunks(12) {
            let mut prompt = String::from(
                "Evaluate these multilingual developer-AI correction candidates. Set `keep: true` ONLY for real AI mistakes or reusable cross-session guardrails; set `keep: false` for one-off instructions. Preserve original language & exact identifiers. Conservative default `scope: \"project\"`. Output ONLY JSON: {\"items\":[{\"id\":\"...\",\"keep\":true|false,\"when\":\"...\",\"wrong\":\"...\",\"rule\":\"...\",\"scope\":\"project|global\",\"category\":\"wrong_edit|bad_advice|missing_test|process_rule\"}]}\n\n"
            );
            for c in chunk {
                prompt.push_str(&format!(
                    "- id={} project={} prev_ask={} prev_ans={} user={}\n",
                    c.id, if c.project.is_empty() { "unknown" } else { &c.project },
                    clean_rule_sentence(&c.prev_ask, 100), clean_rule_sentence(&c.prev_ans, 120), clean_rule_sentence(&c.user_text, 240)
                ));
            }
            let mut ok = false;
            if let Ok(reply) = crate::llm::complete(Some(vault), &prompt, "guardrails", cli_opt, model_opt) {
                if let (Some(s), Some(e)) = (reply.find('{'), reply.rfind('}')) {
                    if s <= e {
                        if let Ok(parsed) = serde_json::from_str::<LlmBatchResp>(&reply[s..=e]) {
                            llm_used = true; ok = true;
                            for it in parsed.items { if !it.id.is_empty() { llm_map.insert(it.id.clone(), it); } }
                        }
                    }
                }
            }
            if !ok {
                llm_failed_batches += 1;
                for c in chunk { failed_files.insert(c.source_rel.clone()); }
            }
        }
    }

    let (mut created, mut merged, mut superseded) = (0usize, 0usize, 0usize);
    let mut items_out: Vec<Value> = Vec::new();
    let mut cand_updates: HashMap<String, Vec<(usize, String)>> = HashMap::new();

    for c in &cands {
        let (when_s, wrong_s, rule_s, scope_s, cat_s) = if use_llm {
            let Some(llm) = llm_map.get(&c.id) else { continue; };
            if !llm.keep || llm.rule.trim().is_empty() { continue; }
            (llm.when.trim().to_string(), llm.wrong.trim().to_string(), llm.rule.trim().to_string(),
             (!llm.scope.trim().is_empty()).then_some(llm.scope.as_str()),
             if llm.category.trim().is_empty() { c.category_guess.as_str() } else { llm.category.as_str() })
        } else {
            let prev_corr = !c.prev_ask.trim().is_empty() && detect_correction_cue(&c.prev_ask).is_some();
            let w = if !c.prev_ask.trim().is_empty() && !prev_corr { clean_rule_sentence(&c.prev_ask, 100) } else { String::new() };
            let wr = if !c.prev_ans.trim().is_empty() && !prev_corr { clean_rule_sentence(&c.prev_ans, 140) } else { String::new() };
            (w, wr, clean_rule_sentence(&c.user_text, 280), None, c.category_guess.as_str())
        };
        if dry_run {
            let (sc, conf, pn, _) = crate::ops::resolve_guardrail_scope(
                scope_s, &rule_s, &wrong_s, &when_s,
                (!c.project.is_empty()).then_some(c.project.as_str()),
                (!c.project_root.is_empty()).then_some(c.project_root.as_str()),
                zones::lang(vault) == "en",
            );
            items_out.push(serde_json::json!({
                "source": c.source_rel, "scope": sc, "confidence": conf, "project": pn,
                "category": cat_s, "when": when_s, "wrong": wrong_s, "rule": rule_s,
            }));
            continue;
        }
        let src_link = format!("[[{}]]", c.source_rel.strip_suffix(".md").unwrap_or(&c.source_rel));
        if let Ok(res) = crate::ops::upsert_guardrail(vault, &crate::ops::GuardrailInput {
            new_text: &rule_s, old_text: (!wrong_s.is_empty()).then_some(wrong_s.as_str()),
            when: (!when_s.is_empty()).then_some(when_s.as_str()), scope: scope_s,
            project: (!c.project.is_empty()).then_some(c.project.as_str()),
            project_root: (!c.project_root.is_empty()).then_some(c.project_root.as_str()),
            category: Some(cat_s), source: Some("lmemory-guardrails-extract"), source_ref: Some(&src_link),
            commit_git: false, ..Default::default()
        }) {
            match res.mode.as_str() { "merged" => merged += 1, "superseded" => superseded += 1, _ => created += 1 }
            if let Some(lidx) = c.cand_line_idx {
                cand_updates.entry(c.source_rel.clone()).or_default()
                    .push((lidx, format!("[[{}]]", res.written.strip_suffix(".md").unwrap_or(&res.written))));
            }
            items_out.push(serde_json::json!({"written": res.written, "mode": res.mode, "category": cat_s, "source": c.source_rel}));
        }
    }

    if !dry_run {
        for (rel, updates) in cand_updates {
            let p = vault.join(&rel);
            if let Ok(raw) = fs::read_to_string(&p) {
                let mut lines: Vec<String> = raw.lines().map(String::from).collect();
                let mut changed = false;
                for (lidx, link_new) in updates {
                    if let Some(line) = lines.get_mut(lidx) {
                        for tail in ["待下次蒸馏判定", "待蒸馏确认", "pending the next distill"] {
                            if line.ends_with(tail) {
                                let pfx = &line[..line.len().saturating_sub(tail.len())];
                                *line = format!("{pfx}{}", if tail == "pending the next distill" { format!("verdict: holds → {link_new}") } else { format!("判定：成立 → {link_new}") });
                                changed = true;
                                break;
                            }
                        }
                    }
                }
                if changed {
                    let _ = crate::config::atomic_write(&p, format!("{}\n", lines.join("\n")).as_bytes());
                    if let Ok(md) = fs::metadata(&p) {
                        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                        next_cursor.insert(rel, (mtime, md.len()));
                    }
                }
            }
        }
        for fr in &failed_files { next_cursor.remove(fr); }
        cursor = next_cursor;
        if let Some(par) = cur_path.parent() { let _ = fs::create_dir_all(par); }
        if let Ok(js) = serde_json::to_string(&cursor) { let _ = crate::config::atomic_write(&cur_path, js.as_bytes()); }
    }

    serde_json::json!({
        "scanned_files": scanned_files, "candidates": cands.len(), "created": created, "merged": merged,
        "superseded": superseded, "llm_used": llm_used, "llm_failed_batches": llm_failed_batches, "items": items_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_fallback_filters_sql_commit_auth_and_slash_task_prompts_but_keeps_real_corrections() {
        let turns = [
            RawTurnRef {
                hm: "10:00",
                ask: "-- 导出领动后台全量行业字典\nSELECT ID AS industry_id, INDUSTRY_NAME FROM phoenix_industry ORDER BY ID;",
                answer: "已执行。",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:01",
                ask: "SELECT payload->'$.id' FROM inq_projects WHERE status='active';",
                answer: "ok",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:02",
                ask: "授权仅暂存并提交推送本次前后端拆分 Phase 4 后端瘦身的 10 个目标文件（scripts/build/stage-runtime.mjs）",
                answer: "收到",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:03",
                ask: "用 /bug-fixing 修复 /Users/libo/.gemini/config/hooks/closed-loop-agy.py 第 68-79 行只读误判",
                answer: "收到",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:04",
                ask: "使用 /develop-closed-loop 轻量修复并核对：1）在 lint_post.py 第 352 行修复分句；2）只读对比",
                answer: "收到",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:05",
                ask: "依据 talking-us-eval-100.md 第六节暴露的 F1–F4 失误模式，修改 SKILL.md",
                answer: "收到",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:06",
                ask: "改错了！不要修改 /Users/libo/projects/Lmemory/src/ops.rs 的锁顺序",
                answer: "已恢复锁顺序",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:07",
                ask: "以后提交前必须先执行 cargo test 定向测试再汇报",
                answer: "明白",
                actions: &[],
            },
            RawTurnRef {
                hm: "10:08",
                ask: "/code-review 以后每次对话都必须先核对完整 diff 再下结论",
                answer: "明白",
                actions: &[],
            },
        ];
        let items = extract_from_turns_local("Lmemory", &turns, 0);
        assert_eq!(items.len(), 3, "items={items:?}");
        assert!(items[0].value.contains("src/ops.rs"));
        assert!(items[1].value.contains("cargo test"));
        assert!(items[2].value.contains("核对完整 diff"));
    }
}
