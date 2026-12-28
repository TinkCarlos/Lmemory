use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use std::collections::BTreeMap;
use std::env;

/// Local-first policy (REQ-02 / user decision A3):
/// By default, all data lives strictly on the local machine and is NEVER redacted or gagged as a secret page.
/// Setting `LMEMORY_REDACT=1` opts into masking for local compatibility. Model exports are filtered independently.
pub fn redact_enabled() -> bool {
    matches!(
        env::var("LMEMORY_REDACT")
            .ok()
            .map(|s| s.trim().to_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

static SECRET_NAME_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)凭据|凭证|密钥|秘钥|私钥|钥匙|口令|credential|secret|password|passwd|api[ _-]?key")
        .unwrap()
});

static KNOWN_KEYS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(^|[^A-Za-z0-9_-])(sk-(?:ant-|proj-|or-)?[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{20,}|hf_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|pplx-[A-Za-z0-9]{20,}|nvapi-[A-Za-z0-9_-]{20,}|csk-[A-Za-z0-9]{20,}|fw_[A-Za-z0-9]{16,})",
    )
    .unwrap()
});

static BEARER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{16,}").unwrap());
static BASIC_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(\bAuthorization\s*:\s*Basic\s+)[A-Za-z0-9+/=_-]{4,}").unwrap());
static QUERY_SECRET_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)([?&](?:key|api_?key|apikey|token|access_token|secret|password|sig|signature|auth)=)([^&#\s]+)")
        .unwrap()
});
static ASSIGN_SECRET_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)((?:[A-Za-z0-9_]*(?:API[_ -]?KEY|APIKEY|ACCESS[_ -]?KEY|SECRET[_ -]?KEY|PRIVATE[_ -]?KEY|SECRET|TOKEN|PASSWORD|PASSWD|CREDENTIALS?)[A-Za-z0-9_]*|\bkey\b|密钥|秘钥|私钥|密码|口令|令牌|凭据|凭证|访问密钥)["'`]?\s*[:=：]\s*["'`]?)([^\s"'`,;|)）]{8,})"#)
        .unwrap()
});

pub fn is_secret_page(canon_rel: &str, meta: &BTreeMap<String, String>) -> bool {
    redact_enabled() && is_outbound_secret_page(canon_rel, meta)
}

pub(crate) fn is_marked_secret(meta: &BTreeMap<String, String>) -> bool {
    let flag = meta.get("secret").and_then(|s| s.split_whitespace().next()).unwrap_or("");
    matches!(flag.trim_matches(['\'', '"']).to_lowercase().as_str(), "true" | "yes" | "1")
}

pub(crate) fn is_outbound_secret_page(canon_rel: &str, meta: &BTreeMap<String, String>) -> bool {
    if canon_rel == "90 系统文件/自动化/自进化钥匙.md" || is_marked_secret(meta) {
        return true;
    }
    let fname = canon_rel.rsplit('/').next().unwrap_or(canon_rel);
    if SECRET_NAME_RE.is_match(fname) {
        return true;
    }
    if let Some(title) = meta.get("title") {
        if SECRET_NAME_RE.is_match(title) {
            return true;
        }
    }
    false
}

fn is_secret_placeholder(v: &str) -> bool {
    v.starts_with("YOUR_")
        || v.starts_with("CHANGE")
        || v.starts_with('<')
        || v.starts_with('$')
        || v.starts_with('{')
        || v.starts_with("***")
}

/// Always mask high-confidence credentials regardless of `LMEMORY_REDACT`, while preserving placeholders (`<DB_PASSWORD>`, `${TOKEN}`, etc.).
pub fn redact_secrets_always(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = KNOWN_KEYS_RE.replace_all(text, "${1}<redacted>").into_owned();
    out = BEARER_RE
        .replace_all(&out, "${1}<redacted>")
        .into_owned();
    out = BASIC_RE
        .replace_all(&out, "${1}<redacted>")
        .into_owned();
    out = QUERY_SECRET_RE
        .replace_all(&out, |caps: &Captures| {
            if is_secret_placeholder(&caps[2]) {
                caps[0].to_string()
            } else {
                format!("{}<redacted>", &caps[1])
            }
        })
        .into_owned();
    out = ASSIGN_SECRET_RE
        .replace_all(&out, |caps: &Captures| {
            if is_secret_placeholder(&caps[2]) {
                caps[0].to_string()
            } else {
                format!("{}<redacted>", &caps[1])
            }
        })
        .into_owned();
    out
}

/// Return true only if `text` still contains an unredacted raw secret value (never triggers on placeholders or benign long IDs).
pub fn contains_raw_secret(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    if KNOWN_KEYS_RE.is_match(text) || BEARER_RE.is_match(text) || BASIC_RE.is_match(text) {
        return true;
    }
    if QUERY_SECRET_RE
        .captures_iter(text)
        .any(|c| !is_secret_placeholder(&c[2]))
    {
        return true;
    }
    ASSIGN_SECRET_RE
        .captures_iter(text)
        .any(|c| !is_secret_placeholder(&c[2]))
}

pub fn redact(text: &str) -> String {
    if !redact_enabled() || text.is_empty() {
        return text.to_string();
    }
    redact_secrets_always(text)
}

// --- Symmetrical IDE / Harness Wrapper Stripping & Machine Noise Detection ---

static USER_REQ_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<(?:USER_REQUEST|user_query)>\s*(.*?)\s*</(?:USER_REQUEST|user_query)>").unwrap());
static META_BLOCKS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE|system-reminder|ide_selection|ide_opened_file|pasted_content|artifact-view-context|skill|paseo-system|in-app-browser-context|codex_internal_context|openbot_saved_memories|editor-context|guardian_tool_descriptions|recommended_plugins|manually_attached_skills|external_codex_apps_open_page|image_files|timestamp|dynamic_tools)(?:\s[^>]*)?>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE|system-reminder|ide_selection|ide_opened_file|pasted_content|artifact-view-context|skill|paseo-system|in-app-browser-context|codex_internal_context|openbot_saved_memories|editor-context|guardian_tool_descriptions|recommended_plugins|manually_attached_skills|external_codex_apps_open_page|image_files|timestamp|dynamic_tools)>|<external_codex_apps_[a-z0-9_]+\b[^>]*>.*?</external_codex_apps_[a-z0-9_]+>")
        .unwrap()
});
static T3_WRAP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)^(?:<(?:t3_code_instructions|runtime_info)\b[^>]*>.*?</(?:t3_code_instructions|runtime_info)>\s*)*<user_request>(.*)</user_request>(?:\s*<(?:t3_code_instructions|runtime_info)\b[^>]*>.*?</(?:t3_code_instructions|runtime_info)>)*\s*$")
        .unwrap()
});
static INLINE_MACHINE_XML_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<~?(?:cross-session-message|task-notification|system-reminder|side-sessions-event|ci-monitor-event|subagent_notification)\b[^>]*>.*?</~?(?:cross-session-message|task-notification|system-reminder|side-sessions-event|ci-monitor-event|subagent_notification)>")
        .unwrap()
});
static CODEX_MY_REQ_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)^#?\s*(?:Files\s+(?:mentioned|pasted)\s+by\s+the\s+user|Chrome\s+tabs|Response\s+annotations|Context\s+from\s+my\s+IDE\s+setup|Active\s+tab)\b.*?##\s*My\s+request(?:\s+for\s+Codex)?\s*:\s*(.+)$")
        .unwrap()
});
static IMAGE_TAG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<image\b[^>]*>(?:\s*</image>)?|</image>|^\s*\[Image\]\s*"#).unwrap()
});

static MACHINE_NOISE_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?is)^\s*(?:<~?(?:environment_context|user_instructions|system-reminder|command-|local-command|task-notification|turn_aborted|permissions|hook_prompt|heartbeat|automation_id|cross-session-message|side-sessions-event|ci-monitor-event|send_user_message_question_reply|subagent_notification|skill|paseo-system|in-app-browser-context|codex_internal_context|openbot_saved_memories|editor-context|guardian_tool_descriptions|recommended_plugins|manually_attached_skills|mcp_meta_tools|external_codex_apps_[a-z0-9_]+)\b|Delegated\s+task\s+node:delegated-task:|# AGENTS\.md|Caveat:\s+The\s+messages\s+below|This\s+session\s+is\s+being\s+continued|\[plan\s+review(?:\s+due)?\]|\[KROUTER_PROACTIVE\]|\[ZeroGrok\s+Child\s+Execution\]|\[SYSTEM\s+NOTIFICATION|Lmemory\s*(?:（|\((?:memory note|standing index|tools|experience|skills))|Read\s+/[^\s]+/worker\.md\s+before\s+anything\s+else|Message\s+from\s+OpenBot\s+teammate|The\s+following\s+is\s+the\s+Codex\s+agent\s+history|TOKEN_AGY_E2E_ROUTE|PASEO-ROLE-|ANTIGRAVITY_SMOKE_OK|/plan\s+\[Mode\s+Constraints\]|##\s+LobeHub\s+CLI|##\s+Cloud\s+Workspace\b|Perform\s+any\s+necessary\s+follow-up\s+actions\s+in\s+response\s+to\s+the\s+subagent\s+completion|Briefly\s+inform\s+the\s+user\s+about\s+the\s+task\s+result|DOM\s+Path:\s+)",
    )
    .unwrap()
});

static SESSION_MESSAGE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(
    r"(?ms)^<session-message [^>]*>.*?^</session-message>[ \t]*\r?$(?:\n\((?:A message from another Mira session|This status was sent automatically by Mira)[^\n]*\))?"
).unwrap());

// A single host message may contain several envelopes followed by the human request.
// Require the host's end marker as well as its header; never split on an arbitrary blank line.
static ORCA_PREFIX: Lazy<Regex> = Lazy::new(|| Regex::new(concat!(
    r"(?ms)\A(?:",
    r"\[Orca: you are in your first run [^\n]*\]\s*## First run\s+.*?^- Don't ask how to check in [^\n]*",
    r"|\[Orca rules update:[^\n]*\]\s+.*?^- Orca may later send [^\n]*",
    r"|\[Your SOUL\.md was updated;[^\n]*\]\s+.*?^## Never\s+- Change anything [^\n]*",
    r"|\[Your MEMORY\.md changed outside this chat[^\n]*\]",
    r"|\[Orca: (?:your MEMORY\.md,|your other chats active )[^\n]*\]\s*<<<\s*.*?^>>>[ \t]*\r?$",
    r"|\[Orca: (?:if you asked your owner |Item \d+ is In progress )[^\n]*\]",
    r"|Orca: you were just created\. Start your first-run setup\.",
    r"|─+ From: ORCA_SESSION_ID:[^\n]*\n.*?^\[Reply: orca orchestration reply [^\n]*\]\s*─{4,}",
    r")(?:\r?\n|\z)"
)).unwrap());

pub(crate) fn strip_host_prompt(mut body: &str) -> &str {
    loop {
        let next = if body.starts_with("<openbot") {
            let Some((tag, rest)) = body.split_once('>') else { break };
            let close = match tag {
                "<openbot-developer-instructions" => "</openbot-developer-instructions>",
                "<openbot_saved_memories" => "</openbot_saved_memories>",
                "<openbot_section_teammates" => "</openbot_section_teammates>",
                "<openbot_steer" => "</openbot_steer>",
                _ => break,
            };
            // Legacy excerpts lost the outer closing tag when the saved-memory block
            // was matched inside the developer instructions.
            rest.split_once(close).or_else(|| {
                if tag == "<openbot-developer-instructions" && rest.contains("</agent_profile>") {
                    rest.split_once("</openbot_section_teammates>")
                } else {
                    None
                }
            }).map(|(_, suffix)| suffix)
        } else if body.starts_with(['[', '─']) || body.starts_with("Orca:") {
            ORCA_PREFIX.find(body).map(|m| &body[m.end()..])
        } else {
            break;
        };
        let Some(tail) = next else { break };
        body = tail.trim_start();
    }
    // OpenCode's review command embeds the actual request between two separators.
    if body.starts_with("You are a code reviewer.") {
        if let Some((_, input)) = body.split_once("\nInput:") {
            if let Some(request) = input.rsplit_once("\n## Determining What to Review")
                .and_then(|(before, _)| before.trim_end().strip_suffix("\n---"))
            {
                return request.trim();
            }
        }
    }
    body
}

/// Also applied at read time: older excerpts contain the transport envelope in the question.
pub(crate) fn strip_transport(text: &str) -> std::borrow::Cow<'_, str> {
    let mut body = text;
    if body.starts_with("Content of urn:pi-bridge:context-digest/")
        || body.starts_with("[The following is the system prompt of the pi session")
        || body.starts_with("[The pi session's system prompt has changed.")
    {
        if let Some((_, tail)) = body.split_once("[END SYSTEM PROMPT]") {
            body = tail.trim_start();
            body = body.strip_prefix("---\n").or_else(|| body.strip_prefix("---\r\n")).unwrap_or(body).trim_start();
        }
    }
    if let Some(rest) = body.strip_prefix("<skill-bridge>") {
        if let Some((_, tail)) = rest.split_once("</skill-bridge>") {
            body = tail.trim_start();
        }
    }
    body = strip_host_prompt(body);
    if body.contains("<session-message ") {
        return SESSION_MESSAGE_RE.replace_all(body, "");
    }
    std::borrow::Cow::Borrowed(body)
}

/// Symmetrically unwrap Antigravity, T3, and Codex IDE wrappers to expose the real human prompt.
pub fn unwrap_user_text(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let human = strip_transport(raw.trim_start());
    let cleaned = META_BLOCKS_RE.replace_all(&human, "");
    let mut s = if USER_REQ_RE.is_match(&cleaned) {
        USER_REQ_RE
            .captures_iter(&cleaned)
            .filter_map(|c| {
                let b = c[1].trim();
                if b.is_empty() { None } else { Some(b.to_string()) }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        cleaned.trim().to_string()
    };

    if s.contains("<user_request>") {
        if let Some(caps) = T3_WRAP_RE.captures(&s) {
            s = caps[1].trim().to_string();
        }
    }
    s = INLINE_MACHINE_XML_RE.replace_all(&s, "").trim().to_string();
    s = IMAGE_TAG_RE.replace_all(&s, "").trim().to_string();

    if let Some(caps) = CODEX_MY_REQ_RE.captures(&s) {
        let req = IMAGE_TAG_RE.replace_all(caps[1].trim(), "").trim().to_string();
        if !req.is_empty() {
            return req;
        }
    }
    // A Pi envelope can itself be wrapped in an Antigravity USER_REQUEST.
    match strip_transport(&s) {
        std::borrow::Cow::Borrowed(body) if body.len() == s.len() => s,
        body => body.into_owned(),
    }
}

pub(crate) fn is_automated_prompt(s: &str) -> bool {
    s.starts_with("Task: You are a delegated subagent running from a fork of the parent session.")
        || (s.starts_with("Act as the ") && s.lines().next().is_some_and(|line| line.ends_with(" sub-agent for this task.")))
        || s.starts_with("Orca restarted. Resume the original unfinished user task")
        || (s.starts_with("Look around: find what is waiting on your owner") && s.contains("end with NO_REPLY"))
        || s.starts_with("Message from OpenBot teammate ")
        || (s.starts_with("Continue this OpenBot conversation.") && s.contains("Previous conversation"))
        || s.starts_with("【Matrix】session title\nWrite a short title for a chat session.")
        || s.starts_with("Perform post-session reflection on this coding/assistant conversation segment")
        || s.starts_with("You are an impartial blind A/B judge ")
        || s.starts_with("You are a blind A/B judge of ")
        || s.starts_with("You are participating in a read-only offline evaluation sandbox ")
        || s.starts_with("You are an independent, neutral routing arbiter (do NOT use any tools)")
        || (s.starts_with("First read ONLY `") && s.contains("then simulate applying it literally to the conversation turn below"))
}

pub fn is_machine_noise(raw_or_unwrapped: &str) -> bool {
    let s = strip_host_prompt(raw_or_unwrapped.trim());
    if s.is_empty() {
        return true;
    }
    if is_automated_prompt(s) || MACHINE_NOISE_HEAD_RE.is_match(s) {
        return true;
    }
    if s.starts_with("# Files mentioned by the user:") && !s.contains("My request") {
        // Pure clipboard attachment dump with no human prompt attached
        let non_path_lines = s
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty()
                    && !t.starts_with("# Files mentioned")
                    && !t.starts_with("## ")
                    && !t.starts_with("/var/folders/")
                    && !t.starts_with("/Users/")
            })
            .count();
        if non_path_lines == 0 {
            return true;
        }
    }
    false
}

/// Extract human-authored text for session import & hook recollection; returns empty string on machine noise.
pub fn human_words(raw: &str) -> String {
    if is_machine_noise(raw) {
        return String::new();
    }
    let unwrapped = unwrap_user_text(raw);
    if is_machine_noise(&unwrapped) {
        return String::new();
    }
    unwrapped
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*SECRET_NAME_RE,
        &*KNOWN_KEYS_RE,
        &*BEARER_RE,
        &*BASIC_RE,
        &*QUERY_SECRET_RE,
        &*ASSIGN_SECRET_RE,
        &*USER_REQ_RE,
        &*META_BLOCKS_RE,
        &*T3_WRAP_RE,
        &*INLINE_MACHINE_XML_RE,
        &*SESSION_MESSAGE_RE,
        &*ORCA_PREFIX,
        &*CODEX_MY_REQ_RE,
        &*IMAGE_TAG_RE,
        &*MACHINE_NOISE_HEAD_RE,
    ] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_envelopes_preserve_the_human_followup() {
        assert_eq!(human_words("Content of urn:pi-bridge:context-digest/8:\n[END SYSTEM PROMPT]\n---\n这是为什么？"), "这是为什么？");
        assert_eq!(human_words("确认\n<session-message from=\"桌面版需求与设计只读复核\">\n</session-message>"), "确认");
        assert_eq!(human_words("【Matrix】session title\nWrite a short title for a chat session."), "");
    }

    #[test]
    fn host_notifications_and_delegation_are_not_human_requests() {
        let reminder = "[Orca: Item 1 is In progress but nothing is running for it: start the work, set Waiting with what wakes you, or set Needs you.]";
        assert!(human_words(reminder).is_empty());
        assert!(strip_transport(reminder).is_empty());
        assert!(human_words("Act as the research sub-agent for this task.").is_empty());
    }

    #[test]
    fn always_redacts_real_secrets_while_preserving_placeholders_and_db_props() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        _env.remove("LMEMORY_REDACT");

        let raw = "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop Bearer eyJhbGciOiJIUzI1NiJ9.abcdef123456 password=SuperSecret123!";
        // Default redact() respects local-first LMEMORY_REDACT=0
        assert_eq!(redact(raw), raw);
        let meta = BTreeMap::from([("secret".into(), "true # local only".into())]);
        assert!(!is_secret_page("notes/ordinary.md", &meta));
        assert!(is_outbound_secret_page("notes/ordinary.md", &meta));

        // redact_secrets_always() masks raw credentials even when LMEMORY_REDACT is unset
        let masked = redact_secrets_always(raw);
        assert!(!masked.contains("sk-proj-1234567890"), "masked={masked}");
        assert!(!masked.contains("eyJhbGciOiJIUzI1NiJ9"), "masked={masked}");
        assert!(!masked.contains("SuperSecret123!"), "masked={masked}");
        assert!(masked.contains("<redacted>"), "masked={masked}");
        assert!(!contains_raw_secret(&masked), "masked still flagged: {masked}");

        // Placeholders, non-secret DB properties, and benign long IDs survive cleanly
        let safe = "连接设置 allowPublicKeyRetrieval=true，密码填 <DB_PASSWORD>，Token 用 ${API_KEY}，ID 为 stiker_179662691956b525b1a0e417b5";
        assert_eq!(redact_secrets_always(safe), safe);
        assert!(!contains_raw_secret(safe));
        assert!(contains_raw_secret("password=RealPass999"));
    }

    #[test]
    fn boundary_safe_redaction_preserves_kebab_identifiers() {
        let benign = "检查 /Users/libo/projects/项目管理/task-frontend-worktree 与容器 phoenix-task-frontend-18089、my-sk-project-helper-tool、flask-admin-dashboard-view";
        assert_eq!(redact_secrets_always(benign), benign);
        assert!(!contains_raw_secret(benign));

        let real = "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop \"sk-ant-1234567890abcdef\" 密钥sk-1234567890abcdef https://hooks.example.com/sk-abcdefghijklmnop1234";
        let masked = redact_secrets_always(real);
        assert_eq!(
            masked,
            "OPENAI_API_KEY=<redacted> \"<redacted>\" 密钥<redacted> https://hooks.example.com/<redacted>",
            "masked={masked}"
        );
        assert!(!contains_raw_secret(&masked));

        let adj = "sk-1111111111111111 sk-2222222222222222";
        assert_eq!(redact_secrets_always(adj), "<redacted> <redacted>");
    }
}
