use crate::redact::{is_secret_page, redact};
use crate::tokenize::compact_norm;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEAD_STATUSES: &[&str] = &[
    "superseded", "retired", "rejected", "deprecated", "archived", "generated",
];

pub(crate) static ASK_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^- \*\*(?:问|Q|User|質問|질문)\*\*(?:\s*[（(]([^）)\n]*)[）)])?\s*[：:]\s?(.*)$").unwrap()
});
static ANSWER_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s+\*\*(?:答|A|Assistant|回答|답변)\*\*[：:]\s?(.*)$").unwrap());
static CAPTURE_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^## (?:摘录(?:[（( ]|$)|Excerpt(?:[（( ]|$)|补录原对话\s*$)").unwrap()
});
static DIGEST_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^## (?:定了什么|What was decided|现在有效的)").unwrap()
});
static QUESTION_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)[?？؟¿]|^\s*(?:what|which|how|when|where|who|why|whose|is|are|do|does|did|can|could|should|would|will)\b|吗|什么|怎么|怎样|哪|是否|多少|有没有|几|为何|为什么").unwrap()
});
static EXPLICIT_VAULT_REFUSAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)recall:\s*none|(?:(?:the|your|this)\s+)?(?:vault|memory|notes)\s+(?:has\s+(?:nothing|no\s+(?:direct\s+answer|record|mention|info(?:rmation)?|evidence))\b|does(?:\s+not|n['’]t)\s+(?:have|cover|say|know))|not\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|(?:there\s+is\s+)?no\s+record\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|(?:我的|你的|该|当前)?(?:记忆|知识)库(?:里|中)?没有(?:这件事|这方面|相关|记录)?|记忆里没有(?:这件事|记录)?",
    ).unwrap()
});
static SHORT_REFUSAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)no record\b|nothing (?:about|on) (?:it|this|that)|(?:does(?:n't| not)|i\s+(?:don't|do\s+not))\s+(?:have|cover|say|know)|库里没有|没有(?:这方面的)?记录|没有记下|查不到|没找到|没有找到|找不到|不知道").unwrap()
});
static NON_ANSWER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:ok|okay|noted|got it|sure|yes|no|thanks|thank you|好的|收到|明白|了解|好|嗯|是|不是|行|没问题|谢谢|承知しました|はい|알겠습니다|d'accord|verstanden|entendido)[.!。！…]*$").unwrap()
});
static STATUS_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:active|provisional|candidate|superseded|retired|rejected|status|状态)\b").unwrap()
});
static WIKILINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[\[([^\]|#\n]+)(?:[|#][^\]]*)?\]\]").unwrap());
static ARROW_FACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:[-*]\s+)?(?:原来\s*|Previously\s*:?\s*)?(.+?)\s*(?:→|->)\s*(?:改成\s*|改为\s*|Now\s*:?\s*)?(.+?)(?:[（(](\d{1,2}:\d{2})[）)])?\s*$").unwrap()
});
static INLINE_CHANGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*-\s*⚠\s*(?:已改|changed)(?:[（(]([^）)]*)[）)])?[：:]\s*(.+)$").unwrap()
});
pub(crate) static ITEM_META_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"<!--\s*lmemory-item:(\{.*?\})\s*-->").unwrap());

pub(crate) fn pending_evidence(line: &str) -> bool {
    line.contains("evidence_status") && ITEM_META_RE.captures(line)
        .and_then(|m| serde_json::from_str::<Value>(&m[1]).ok())
        .is_some_and(|v| v["evidence_status"] == "needs_review")
}

pub fn split_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !normalized.starts_with("---\n") && !normalized.starts_with("---\r\n") {
        return (BTreeMap::new(), normalized);
    }
    let after_open = if normalized.starts_with("---\r\n") { &normalized[5..] } else { &normalized[4..] };
    let (mut end_offset, mut body_offset, mut pos) = (None, None, 0);
    for line in after_open.split_inclusive('\n') {
        if line.trim_end_matches(&['\r', '\n'][..]) == "---" {
            end_offset = Some(pos);
            body_offset = Some(pos + line.len());
            break;
        }
        pos += line.len();
    }
    let (Some(end), Some(b_off)) = (end_offset, body_offset) else {
        return (BTreeMap::new(), normalized);
    };
    let mut meta = BTreeMap::new();
    let mut cur_list_key: Option<String> = None;
    for raw_line in after_open[..end].lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') { continue; }
        if (raw_line.starts_with("  - ") || raw_line.starts_with("- ")) && cur_list_key.is_some() {
            let item = trimmed.trim_start_matches('-').trim().trim_matches('"').trim_matches('\'');
            if !item.is_empty() {
                let entry = meta.entry(cur_list_key.clone().unwrap()).or_insert_with(String::new);
                if !entry.is_empty() { entry.push_str("; "); }
                entry.push_str(item);
            }
            continue;
        }
        if let Some((k, v)) = raw_line.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if val.is_empty() {
                cur_list_key = Some(key.clone());
                meta.entry(key).or_default();
            } else {
                cur_list_key = None;
                meta.insert(key, val);
            }
        }
    }
    (meta, &after_open[b_off..])
}

pub fn tier_of(canon_rel: &str, status: &str) -> &'static str {
    let st = status.trim().to_lowercase();
    if DEAD_STATUSES.contains(&st.as_str()) { return "dead"; }
    if canon_rel.starts_with("02 经验与方法/主题档案/") { return "topic"; }
    if matches!(canon_rel, "AGENTS.md" | "Agent第二大脑.md" | "01 项目/项目.md")
        || canon_rel.starts_with("02 经验与方法/")
        || canon_rel.starts_with("90 系统文件/Agent记忆/")
        || canon_rel.starts_with("90 系统文件/自动化/")
        || (canon_rel.starts_with("90 系统文件/") && canon_rel.contains("协作/"))
    { return "rule"; }
    if canon_rel.starts_with("05 时间日志/") { return "log"; }
    if canon_rel.starts_with("01 项目/") || canon_rel.starts_with("04 已完成与复盘/") { return "project"; }
    "other"
}

pub fn in_force(meta: &BTreeMap<String, String>, today: &str) -> bool {
    let st = meta.get("status").map(|s| s.trim().to_lowercase()).unwrap_or_default();
    if DEAD_STATUSES.iter().any(|d| *d != "generated" && *d == st) { return false; }
    in_valid_window(meta.get("valid_from").map_or("",String::as_str),meta.get("invalid_at").map_or("",String::as_str),today)
}

pub(crate) fn in_valid_window(from: &str, until: &str, today: &str) -> bool {
    let valid_date = |s: &str| s.len() == 10 && chrono::NaiveDate::parse_from_str(s,"%Y-%m-%d").is_ok();
    (from.is_empty() || (valid_date(from) && from <= today))
        && (until.is_empty() || (valid_date(until) && until > today))
}

pub(crate) fn restricted_excerpt(meta:&BTreeMap<String,String>)->bool{
    meta.contains_key("coverage_pending") || meta.get("turn_evidence").is_some_and(|e|e.contains("interrupted"))
}

// A bounded MCP view retains the physical line numbers used by citations while
// withholding unverifiable summaries, tool rows and incomplete turns.
pub(crate) fn verified_lines(meta:&BTreeMap<String,String>,raw:&str)->String{
    let mut keep=std::collections::HashSet::new();
    for t in parse_page_turns(meta,raw).into_iter().filter(|t|!t.is_digest_bullet && !t.ans_raw.trim().is_empty()){
        keep.extend(t.ask_line..t.ask_line+t.ask_raw.lines().count());
        keep.extend(t.ans_line..t.ans_line+t.ans_raw.lines().count());
    }
    raw.lines().enumerate().map(|(i,line)|if keep.contains(&(i+1)){line}else{""}).collect::<Vec<_>>().join("\n")
}

pub(crate) fn model_source_allowed(rel: &str, meta: &BTreeMap<String, String>, allow_sessions: bool) -> bool {
    let field = |key: &str| meta.get(key).map_or("", String::as_str);
    if rel.starts_with("03 资料与证据/") || rel.starts_with("Clippings/")
        || field("type") == "correction-candidates" || field("local_only")=="true"
        || crate::redact::is_outbound_secret_page(rel, meta)
        || (!field("project_root").is_empty() && crate::import::excluded_project(field("project_root")))
    { return false; }
    let session = rel.starts_with("05 时间日志/会话摘录/") || field("type") == "session-excerpt";
    let sid = field("session");
    (!session || (allow_sessions && !restricted_excerpt(meta) && crate::import::agent_allowed(field("agent")) && !crate::import::local_only_agent(field("agent")))) && (sid.is_empty() || !crate::capture::session_opted_out(field("agent"), sid))
}

pub(crate) fn page_scope(canon_rel: &str, meta: &BTreeMap<String, String>) -> String {
    if let Some(scope) = meta.get("scope").map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
        return scope;
    }
    if canon_rel.starts_with("02 经验与方法/防错规则/通用/") { "global".into() }
    else if meta.get("type").is_some_and(|s| s == "guardrail")
        || canon_rel.starts_with("02 经验与方法/防错规则/项目/")
        || meta.get("project_root").is_some_and(|s| !s.is_empty()) { "project".into() }
    else { String::new() }
}

// Exact evidence must preserve numbers, operators, negation and word boundaries.
pub(crate) fn evidence_key(text: &str) -> String {
    text.trim().trim_end_matches(['?', '？', '。']).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn first_heading(body: &str) -> String {
    body.lines()
        .find_map(|l| l.strip_prefix("# ").map(str::trim).filter(|t| !t.is_empty()))
        .unwrap_or("")
        .to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars { return s.to_string(); }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

pub fn extract_how(canon_rel: &str, meta: &BTreeMap<String, String>, body: &str, vault_lang: &str) -> String {
    if is_secret_page(canon_rel, meta) {
        return if vault_lang == "en" { "(secret page: path only, never quoted)" } else { "（机密页：只给路径，不引用原文）" }.into();
    }
    if let Some(h) = meta.get("how").filter(|s| !s.trim().is_empty()) {
        return truncate_chars(&redact(h.trim()), 80);
    }
    let (mut in_fence, mut bold_pick, mut plain_pick) = (false, None, None);
    for raw in body.lines() {
        let s = raw.trim();
        if s.starts_with("```") || s.starts_with("~~~") { in_fence = !in_fence; continue; }
        if in_fence || s.is_empty() || s.starts_with('#') || s.starts_with('|') || s.starts_with("---") || s.starts_with("<!--") {
            continue;
        }
        let cleaned = s.trim_start_matches(&['-', '*', '>'][..]).trim().replace("**", "")
            .split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.chars().count() < 8 || STATUS_WORD_RE.is_match(&cleaned) { continue; }
        if s.contains("**") && bold_pick.is_none() { bold_pick = Some(cleaned); break; }
        if plain_pick.is_none() { plain_pick = Some(cleaned); }
    }
    truncate_chars(&redact(&bold_pick.or(plain_pick).unwrap_or_default()), 80)
}

pub fn is_question_text(ask: &str) -> bool { QUESTION_CUE_RE.is_match(ask) }

pub fn is_refusal_answer(answer: &str) -> bool {
    let s = answer.trim();
    if s.is_empty() || NON_ANSWER_RE.is_match(s) { return true; }
    let char_len = s.chars().count();
    let head80: String = s.chars().take(80).collect();
    let head240: String = s.chars().take(240).collect();
    let head80_low = head80.to_lowercase();
    if head80_low.contains("recall: none") || head80_low.starts_with("memory: none") { return true; }
    if char_len < 260 {
        if EXPLICIT_VAULT_REFUSAL_RE.is_match(&head240) { return true; }
        for (idx, _) in head240.match_indices("库里没有").chain(head240.match_indices("库中没有")) {
            if !head240[..idx].chars().next_back().is_some_and(crate::tokenize::is_cjk) {
                return true;
            }
        }
    }
    if char_len >= 120 { return false; }
    if let Some(m) = SHORT_REFUSAL_RE.find(&head80) {
        if m.as_str().contains("库里没有") && head80[..m.start()].chars().next_back().is_some_and(crate::tokenize::is_cjk) {
            return false;
        }
        return head80[..m.start()].chars().count() < 12;
    }
    false
}

#[derive(Debug, Clone)]
pub struct ParsedTurn {
    pub turn_idx: usize,
    pub hm: String,
    pub ask_raw: String,
    pub ans_raw: String,
    pub ask_norm: String,
    pub ask_line: usize,
    pub ans_line: usize,
    pub is_refusal: bool,
    pub is_digest_bullet: bool,
}

// Evidence covers the redacted role text, not the Markdown labels or tool output.
#[derive(Serialize, serde::Deserialize, PartialEq)]
pub(crate) struct TurnEvidence {
    pub timestamp: Option<String>,
    user_lines: usize,
    user_sha256: String,
    assistant_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}

impl TurnEvidence {
    pub fn capture(timestamp: &str, ask: &str, answer: &str) -> Self {
        use crate::config::sha256_hex;
        Self {
            timestamp: chrono::DateTime::parse_from_rfc3339(timestamp).ok().map(|_| timestamp.to_owned()),
            user_lines: ask.lines().count(),
            user_sha256: sha256_hex(ask.as_bytes()),
            assistant_sha256: (!answer.is_empty()).then(|| sha256_hex(answer.as_bytes())),
            interrupted: false,
        }
    }

    fn matches(&self, turn: &ParsedTurn) -> bool {
        let mut proof=Self::capture(self.timestamp.as_deref().unwrap_or(""), &turn.ask_raw, &turn.ans_raw);
        proof.interrupted=self.interrupted;
        *self==proof
    }
}

pub(crate) fn turn_evidence(meta: &BTreeMap<String, String>) -> Option<Vec<TurnEvidence>> {
    serde_json::from_str(meta.get("turn_evidence")?).ok()
}

#[derive(Debug, Clone)]
pub struct ParsedPassage {
    pub unit_kind: &'static str, // turn | digest | item | section
    pub turn_idx: usize,
    pub line_start: usize,
    pub line_end: usize,
    pub heading: String,
    pub text_raw: String,
    pub is_refusal: bool,
}

pub fn parse_page_turns(meta: &BTreeMap<String, String>, full_text: &str) -> Vec<ParsedTurn> {
    let mut out=archived_turns(meta,full_text);
    if meta.get("turn_evidence").is_some_and(|e| e.contains("interrupted")) {
        let Some(proofs)=turn_evidence(meta) else{return Vec::new()};
        let mut iter=proofs.iter();
        out.retain(|t| t.is_digest_bullet || iter.next().is_none_or(|row|!row.interrupted));
    }
    if meta.get("coverage_pending").is_some_and(|v|v=="true") {out.retain(|t|!t.is_digest_bullet);}
    out
}

pub(crate) fn archived_turns(meta: &BTreeMap<String, String>, full_text: &str) -> Vec<ParsedTurn> {
    let is_excerpt = meta.get("type").map(|s| s.as_str()) == Some("session-excerpt");
    let role_lines = meta.get("excerpt_format").map(|s| s.as_str()) == Some("role-lines-v2");
    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = Vec::new();
    let mut turn_counter = 0usize;

    if is_excerpt {
        let evidence = turn_evidence(meta);
        if meta.contains_key("turn_evidence") || meta.contains_key("turn_start") {
            let Some(rows) = &evidence else { return out };
            if rows.is_empty() || !role_lines
                || meta.get("turn_start").and_then(|n| n.parse::<usize>().ok()).unwrap_or(0) == 0
                || meta.get("turns").and_then(|n| n.parse().ok()) != Some(rows.len()) {
                return out;
            }
        }
        let mut source_index = 0;
        let mut generated_end = None;
        let mut answer_line = None;
        let (mut in_digest, mut in_capture, mut explicit_roles) = (false, !role_lines, role_lines);
        let (mut cur_ask, mut cur_hm, mut cur_ask_line) = (None::<String>, String::new(), 0usize);
        let (mut cur_ans, mut cur_ans_line, mut in_ans) = (Vec::<String>::new(), 0usize, false);

        let flush = |out: &mut Vec<ParsedTurn>, tc: &mut usize, ask: &mut Option<String>,
                     hm: &mut String, al: usize, ans_l: &mut Vec<String>, ansl: usize| {
            if let Some(a) = ask.take() {
                while ans_l.last().is_some_and(|l| l.trim().is_empty()) { ans_l.pop(); }
                let ans = ans_l.join("\n").trim().to_string();
                let ask_clean = a.trim().to_string();
                if !ask_clean.is_empty() {
                    out.push(ParsedTurn {
                        turn_idx: *tc, hm: std::mem::take(hm), ask_norm: compact_norm(&ask_clean),
                        ask_raw: ask_clean, is_refusal: is_refusal_answer(&ans), ans_raw: ans,
                        ask_line: al, ans_line: if ansl > 0 { ansl } else { al }, is_digest_bullet: false,
                    });
                    *tc += 1;
                }
                ans_l.clear();
            }
        };

        let mut in_fm = lines.first().is_some_and(|l| l.trim() == "---");
        for (idx0, &line) in lines.iter().enumerate() {
            let lno = idx0 + 1;
            if in_fm { if idx0 > 0 && line.trim() == "---" { in_fm = false; } continue; }
            if line.starts_with("## ") {
                flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
                if in_capture && generated_end.is_none() { generated_end = Some(out.len()); }
                in_ans = false;
                in_digest = DIGEST_HEAD_RE.is_match(line);
                in_capture = CAPTURE_HEAD_RE.is_match(line);
                explicit_roles = role_lines || line.trim_end() == "## 补录原对话";
                continue;
            }
            if in_digest {
                let s = line.trim();
                if let Some(bullet) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
                    if pending_evidence(s) { continue; }
                    let clean_b = ITEM_META_RE.replace_all(bullet.trim(), "").trim().to_string();
                    if clean_b.chars().count() >= 4 && !clean_b.contains("还没提炼") && !clean_b.contains("没有定下来的事") {
                        out.push(ParsedTurn {
                            turn_idx: turn_counter, hm: String::new(), ask_norm: compact_norm(&clean_b),
                            ask_raw: clean_b.clone(), ans_raw: clean_b, ask_line: lno, ans_line: lno,
                            is_refusal: false, is_digest_bullet: true,
                        });
                        turn_counter += 1;
                    }
                }
                continue;
            }
            if !in_capture && !(role_lines && !in_digest && (ASK_LINE_RE.is_match(line) || cur_ask.is_some())) { continue; }
            if let Some(caps) = ASK_LINE_RE.captures(line) {
                flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
                cur_hm = caps.get(1).map(|m| m.as_str().to_string()).unwrap_or_default();
                cur_ask = Some(caps[2].to_string());
                cur_ask_line = lno; cur_ans_line = 0; in_ans = false;
                answer_line = evidence.as_ref().filter(|_| generated_end.is_none()).and_then(|rows| rows.get(source_index))
                    .and_then(|row| lno.checked_add(row.user_lines));
                source_index += 1;
                continue;
            }
            if cur_ask.is_none() { continue; }
            // A quoted answer marker inside a multiline question is still user text.
            let ac = if answer_line.is_none_or(|n| n == lno) && (!explicit_roles || line.starts_with("  **")) {
                ANSWER_LINE_RE.captures(line)
            } else { None };
            if let Some(ac) = ac {
                in_ans = true;
                if cur_ans_line == 0 { cur_ans_line = lno; }
                if !ac[1].trim().is_empty() {
                    cur_ans.push(if answer_line.is_some() { ac[1].to_string() } else { ac[1].trim().to_string() });
                }
            } else if in_ans {
                if answer_line.is_some() && line.starts_with("  ") { cur_ans.push(line[2..].to_string()); }
                else if line.trim().is_empty() { cur_ans.push(String::new()); }
                else if line.starts_with("  ") { cur_ans.push(line[2..].trim_end().to_string()); }
                else {
                    flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
                    in_ans = false;
                }
            } else if answer_line.is_some_and(|n| lno < n) && line.starts_with("  ") {
                if let Some(a) = cur_ask.as_mut() { a.push('\n'); a.push_str(&line[2..]); }
            } else if line.starts_with("  ") && !line.trim().is_empty() {
                if let Some(ref mut a) = cur_ask { a.push('\n'); a.push_str(line.trim()); }
            }
        }
        flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
        // A damaged role boundary must never turn a quoted reply into a user rule.
        if let Some(rows) = evidence {
            let mut turns = out[..generated_end.unwrap_or(out.len())].iter().filter(|t| !t.is_digest_bullet);
            if !rows.iter().all(|row| turns.next().is_some_and(|turn| row.matches(turn))) || turns.next().is_some() {
                return Vec::new();
            }
        }
    } else {
        let mut in_fm = lines.first().is_some_and(|l| l.trim() == "---");
        let mut cur_head = first_heading(full_text);
        let (mut sec_lines, mut sec_start) = (Vec::<String>::new(), 1usize);
        let flush_sec = |out: &mut Vec<ParsedTurn>, tc: &mut usize, head: &str, sl: &mut Vec<String>, start: usize| {
            let body = sl.join("\n").trim().to_string();
            if body.chars().count() >= 6 {
                let q = if head.is_empty() { body.lines().next().unwrap_or("").to_string() } else { format!("{head} {}", body.lines().next().unwrap_or("")) };
                out.push(ParsedTurn {
                    turn_idx: *tc, hm: String::new(), ask_norm: compact_norm(&q), ask_raw: head.to_string(),
                    ans_raw: body, ask_line: start, ans_line: start, is_refusal: false, is_digest_bullet: false,
                });
                *tc += 1;
            }
            sl.clear();
        };
        for (idx0, &line) in lines.iter().enumerate() {
            let lno = idx0 + 1;
            if in_fm { if idx0 > 0 && line.trim() == "---" { in_fm = false; } continue; }
            if line.starts_with('#') {
                flush_sec(&mut out, &mut turn_counter, &cur_head, &mut sec_lines, sec_start);
                cur_head = line.trim_start_matches('#').trim().to_string();
                sec_start = lno;
            } else if !line.trim().is_empty() {
                if sec_lines.is_empty() { sec_start = lno; }
                sec_lines.push(line.to_string());
            }
        }
        flush_sec(&mut out, &mut turn_counter, &cur_head, &mut sec_lines, sec_start);
    }
    out
}

/// Fine-grained atomic passages for hybrid vector + passage FTS indexing.
/// Splits non-excerpt bullet lists into per-item passages with exact line numbers so multilingual sections never clip at line 1.
pub fn parse_page_passages(meta: &BTreeMap<String, String>, full_text: &str, turns: &[ParsedTurn]) -> Vec<ParsedPassage> {
    let is_excerpt = meta.get("type").map(|s| s.as_str()) == Some("session-excerpt");
    let title = meta.get("title").cloned().unwrap_or_else(|| first_heading(full_text));
    if is_excerpt {
        return turns.iter().map(|t| {
            let text_raw = if t.is_digest_bullet || t.ans_raw.is_empty() {
                t.ask_raw.clone()
            } else {
                format!("{}\n{}", t.ask_raw, t.ans_raw)
            };
            ParsedPassage {
                unit_kind: if t.is_digest_bullet { "digest" } else { "turn" },
                turn_idx: t.turn_idx,
                line_start: t.ask_line.max(1),
                line_end: t.ans_line.max(t.ask_line).max(1),
                heading: title.clone(),
                text_raw,
                is_refusal: t.is_refusal,
            }
        }).collect();
    }

    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = Vec::new();
    let mut in_fm = lines.first().is_some_and(|l| l.trim() == "---");
    let mut cur_head = title.clone();
    let mut buf: Vec<(usize, &str)> = Vec::new();
    let flush_prose = |out: &mut Vec<ParsedPassage>, head: &str, buf: &mut Vec<(usize, &str)>| {
        if buf.is_empty() { return; }
        let ls = buf.first().unwrap().0;
        let le = buf.last().unwrap().0;
        let text = buf.iter().map(|x| x.1.trim()).collect::<Vec<_>>().join("\n");
        if text.chars().count() >= 6 {
            out.push(ParsedPassage {
                unit_kind: "section", turn_idx: out.len(), line_start: ls, line_end: le,
                heading: head.to_string(), text_raw: text, is_refusal: false,
            });
        }
        buf.clear();
    };
    for (idx0, &raw_l) in lines.iter().enumerate() {
        let lno = idx0 + 1;
        if in_fm { if idx0 > 0 && raw_l.trim() == "---" { in_fm = false; } continue; }
        let s = raw_l.trim();
        if s.starts_with('#') {
            flush_prose(&mut out, &cur_head, &mut buf);
            cur_head = s.trim_start_matches('#').trim().to_string();
        } else if s.starts_with("- ") || s.starts_with("* ") {
            flush_prose(&mut out, &cur_head, &mut buf);
            let clean_item = ITEM_META_RE.replace_all(s, "").trim().to_string();
            if clean_item.chars().count() >= 8 {
                out.push(ParsedPassage {
                    unit_kind: "item", turn_idx: out.len(), line_start: lno, line_end: lno,
                    heading: cur_head.clone(), text_raw: clean_item, is_refusal: false,
                });
            }
        } else if s.is_empty() {
            if buf.iter().map(|x| x.1.chars().count()).sum::<usize>() >= 350 {
                flush_prose(&mut out, &cur_head, &mut buf);
            }
        } else {
            buf.push((lno, raw_l));
        }
    }
    flush_prose(&mut out, &cur_head, &mut buf);
    out
}

pub fn extract_wikilinks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for caps in WIKILINK_RE.captures_iter(text) {
        let target = caps[1].trim().to_string();
        if !target.is_empty() && !out.contains(&target) { out.push(target); }
    }
    out
}

#[derive(Debug, Clone)]
pub struct ExtractedFact {
    pub project_root: String,
    pub entity: String,
    pub slot: String,
    pub value: String,
    pub old_value: String,
    pub status: String,
    pub confidence: String,
    pub day: String,
    pub hm: String,
    pub rel: String,
    pub line_no: usize,
    pub scope: String,
    pub fact_kind: String,
    pub occurrences: usize,
    pub aliases: String,
}

pub fn extract_facts_from_page(
    rel: &str,
    canon_rel: &str,
    meta: &BTreeMap<String, String>,
    full_text: &str,
    tier: &str,
    status: &str,
) -> Vec<ExtractedFact> {
    if tier == "dead" || DEAD_STATUSES.contains(&status.to_lowercase().as_str()) { return Vec::new(); }
    let doc_type = meta.get("type").map(|s| s.as_str()).unwrap_or("");
    let project_root = meta.get("project_root").cloned().unwrap_or_default();
    let project = meta.get("project").cloned().unwrap_or_default();
    let day = meta.get("date").cloned().unwrap_or_default();

    if doc_type == "guardrail" {
        let scope = page_scope(canon_rel, meta);
        let (eff_root, eff_entity) = if scope == "global" { (String::new(), String::new()) } else { (project_root, project) };
        let occ = meta.get("occurrences").and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(1).max(1);
        let (mut rule_val, mut wrong_val, mut rule_line) = (String::new(), String::new(), 1usize);
        let normalized = full_text.replace("\r\n", "\n");
        let mut in_fm = normalized.starts_with("---\n");
        for (idx0, line) in normalized.split('\n').enumerate() {
            if in_fm { if idx0 > 0 && line.trim() == "---" { in_fm = false; } continue; }
            let s = line.trim();
            if let Some(r) = s.strip_prefix("- 正确规则：").or_else(|| s.strip_prefix("- Rule:")).or_else(|| s.strip_prefix("- 现在：")).or_else(|| s.strip_prefix("- Now:")) {
                if rule_val.is_empty() { rule_val = r.trim().to_string(); rule_line = idx0 + 1; }
            } else if let Some(w) = s.strip_prefix("- 曾犯错误：").or_else(|| s.strip_prefix("- Mistake:")).or_else(|| s.strip_prefix("- 原来：")).or_else(|| s.strip_prefix("- Was:")) {
                if wrong_val.is_empty() { wrong_val = w.trim().to_string(); }
            }
        }
        if rule_val.is_empty() {
            rule_val = meta.get("how").cloned().unwrap_or_default()
                .trim_start_matches("[通用]").trim_start_matches("[项目]").trim_start_matches("[global]").trim_start_matches("[project]").trim_start_matches("现在：").trim().to_string();
        }
        if rule_val.is_empty() { return Vec::new(); }
        let slot_src = meta.get("when").filter(|s| !s.trim().is_empty()).map(String::as_str).unwrap_or(&rule_val);
        let slot_key: String = compact_norm(slot_src).chars().take(24).collect();
        return vec![ExtractedFact {
            project_root: eff_root, entity: eff_entity,
            slot: if slot_key.is_empty() { compact_norm(&rule_val).chars().take(24).collect() } else { slot_key },
            value: rule_val, old_value: wrong_val, status: "active".into(), confidence: "high".into(),
            day, hm: "00:00".into(), rel: rel.into(), line_no: rule_line, scope, fact_kind: "guardrail".into(),
            occurrences: occ, aliases: meta.get("aliases").cloned().unwrap_or_default(),
        }];
    }

    let is_excerpt = doc_type == "session-excerpt";
    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let (mut out, mut in_fm, mut in_capture) = (Vec::new(), lines.first().is_some_and(|l| l.trim() == "---"), false);
    for (idx0, &line) in lines.iter().enumerate() {
        let lno = idx0 + 1;
        if in_fm { if idx0 > 0 && line.trim() == "---" { in_fm = false; } continue; }
        if line.starts_with("## ") { in_capture = CAPTURE_HEAD_RE.is_match(line); continue; }
        if is_excerpt && in_capture { continue; }
        let s = line.trim();
        if (!s.starts_with("- ") && !s.starts_with("* ")) || INLINE_CHANGE_RE.is_match(s) { continue; }
        if lines.get(idx0 + 1).is_some_and(|nl| INLINE_CHANGE_RE.is_match(nl)) { continue; }

        if let Some(mc) = ITEM_META_RE.captures(s) {
            if let Ok(v) = serde_json::from_str::<Value>(&mc[1]) {
                if v["evidence_status"] == "needs_review" { continue; }
                let val_s = v.get("val").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if !val_s.is_empty() {
                    let slot = v.get("slot").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let ent = v.get("entity").and_then(Value::as_str).unwrap_or(&project).trim().to_string();
                    let old_s = v.get("old").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let sc = v.get("scope").and_then(Value::as_str).unwrap_or("project").trim().to_string();
                    let kind = v.get("kind").and_then(Value::as_str).unwrap_or("fact").trim().to_string();
                    let ts = v.get("ts").and_then(Value::as_str).unwrap_or("00:00").trim().to_string();
                    let aliases = v.get("aliases").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    out.push(ExtractedFact {
                        project_root: project_root.clone(), entity: ent,
                        slot: evidence_key(&slot),
                        value: val_s, old_value: old_s, status: "active".into(), confidence: "high".into(),
                        day: day.clone(), hm: if ts.is_empty() { "00:00".into() } else { ts },
                        rel: rel.into(), line_no: lno, scope: sc, fact_kind: kind, occurrences: 1, aliases,
                    });
                    continue;
                }
            }
        }

        let bullet = ITEM_META_RE.replace_all(s[2..].trim(), "").trim().to_string();
        if bullet.is_empty() || bullet.contains("还没提炼") || bullet.contains("没有定下来的事") { continue; }
        if let Some(caps) = ARROW_FACT_RE.captures(&bullet) {
            let (old_v, new_v) = (caps[1].trim().to_string(), caps[2].trim().to_string());
            let hm = caps.get(3).map_or_else(|| "00:00".to_string(), |m| m.as_str().to_string());
            out.push(ExtractedFact {
                project_root: project_root.clone(), entity: project.clone(),
                slot: String::new(),
                value: format!("原来 {old_v} → 改成 {new_v}"), old_value: old_v, status: "active".into(),
                confidence: "high".into(), day: day.clone(), hm, rel: rel.into(), line_no: lno,
                scope: "project".into(), fact_kind: "fact".into(), occurrences: 1, aliases: String::new(),
            });
        } else if is_excerpt || doc_type == "correction" {
            let slot_k: String = compact_norm(&bullet).chars().take(24).collect();
            if slot_k.len() >= 4 {
                out.push(ExtractedFact {
                    project_root: project_root.clone(), entity: project.clone(), slot: String::new(),
                    value: bullet, old_value: String::new(), status: "active".into(), confidence: "medium".into(),
                    day: day.clone(), hm: "00:00".into(), rel: rel.into(), line_no: lno,
                    scope: "project".into(), fact_kind: "fact".into(), occurrences: 1, aliases: String::new(),
                });
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct OutlineSection {
    pub section_id: String,
    pub level: usize,
    pub title: String,
    pub line_start: usize,
    pub line_end: usize,
    pub char_len: usize,
    pub byte_len: usize,
}

/// Parse ATX H1-H6 headings outside YAML frontmatter and fenced code blocks.
/// Returns `(OutlineSection, byte_start, byte_end)` slices referencing `raw` directly.
pub fn parse_markdown_outline(raw: &str) -> Vec<(OutlineSection, usize, usize)> {
    let scan_from = if raw.starts_with('\u{feff}') { 3 } else { 0 };
    let mut body_start = scan_from;
    let mut start_line_no = 1usize;
    let rest = &raw[scan_from..];
    if rest.starts_with("---\n") || rest.starts_with("---\r\n") {
        let open_len = if rest.starts_with("---\r\n") { 5 } else { 4 };
        let mut pos = open_len;
        let mut fm_lines = 1usize;
        for line in rest[open_len..].split_inclusive('\n') {
            fm_lines += 1;
            if line.trim_end_matches(&['\r', '\n'][..]) == "---" {
                body_start = scan_from + pos + line.len();
                start_line_no = fm_lines + 1;
                break;
            }
            pos += line.len();
        }
    }

    let mut headings: Vec<(usize, usize, usize, String)> = Vec::new(); // (byte_offset, line_no, level, title)
    let (mut pos, mut line_no, mut in_fence, mut fence_char, mut fence_len) = (body_start, start_line_no, false, '\0', 0usize);
    for line in raw[body_start..].split_inclusive('\n') {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        let lead = trimmed.trim_start();
        let lead_fc = lead.chars().next().filter(|&c| c == '`' || c == '~');
        let run_len = lead_fc.map_or(0, |fc| lead.chars().take_while(|&c| c == fc).count());
        if let Some(fc) = lead_fc.filter(|_| run_len >= 3) {
            let rest_after = lead[run_len..].trim();
            if !in_fence {
                // CommonMark: backtick fence info strings cannot contain backtick characters (avoids inline ```code``` false fence).
                if fc != '`' || !rest_after.contains('`') {
                    in_fence = true;
                    fence_char = fc;
                    fence_len = run_len;
                }
            } else if fc == fence_char && run_len >= fence_len && rest_after.is_empty() {
                in_fence = false;
                fence_len = 0;
            }
        } else if !in_fence && trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&level) {
                let after = &trimmed[level..];
                if after.starts_with(' ') || after.starts_with('\t') {
                    let mut title = after.trim();
                    let stripped = title.trim_end_matches('#');
                    if stripped.len() < title.len() && (stripped.is_empty() || stripped.ends_with(' ') || stripped.ends_with('\t')) {
                        title = stripped.trim_end();
                    }
                    headings.push((pos, line_no, level, title.to_string()));
                }
            }
        }
        pos += line.len();
        line_no += 1;
    }

    let total_lines = raw.lines().count().max(1);
    let mut out = Vec::new();
    let first_h_byte = headings.first().map_or(raw.len(), |h| h.0);
    if first_h_byte > body_start && !raw[body_start..first_h_byte].trim().is_empty() {
        let slice = &raw[body_start..first_h_byte];
        let l_end = headings.first().map_or(total_lines, |h| h.1.saturating_sub(1)).max(start_line_no);
        out.push((
            OutlineSection {
                section_id: "s0000".into(),
                level: 0,
                title: String::new(),
                line_start: start_line_no,
                line_end: l_end,
                char_len: slice.chars().count(),
                byte_len: slice.len(),
            },
            body_start,
            first_h_byte,
        ));
    }

    for (idx, (b_start, l_start, level, title)) in headings.iter().enumerate() {
        let b_end = headings.get(idx + 1).map_or(raw.len(), |h| h.0);
        let l_end = headings.get(idx + 1).map_or(total_lines, |h| h.1.saturating_sub(1)).max(*l_start);
        let slice = &raw[*b_start..b_end];
        out.push((
            OutlineSection {
                section_id: format!("s{:04}", idx + 1),
                level: *level,
                title: title.clone(),
                line_start: *l_start,
                line_end: l_end,
                char_len: slice.chars().count(),
                byte_len: slice.len(),
            },
            *b_start,
            b_end,
        ));
    }
    out
}

/// Lossless UTF-8 character-offset paging bounded by `max_bytes` (no ellipsis injected).
pub fn slice_utf8_lossless(text: &str, offset_chars: usize, max_bytes: usize) -> Result<(String, usize, bool), &'static str> {
    let total_chars = text.chars().count();
    if offset_chars > total_chars {
        return Err("offset_chars out of range");
    }
    if offset_chars == total_chars {
        return Ok((String::new(), total_chars, false));
    }
    let start_byte = text.char_indices().nth(offset_chars).map_or(text.len(), |(i, _)| i);
    let mut end_byte = start_byte;
    let mut taken = 0usize;
    let cap = max_bytes.max(4);
    for ch in text[start_byte..].chars() {
        let clen = ch.len_utf8();
        if taken > 0 && (end_byte - start_byte) + clen > cap {
            break;
        }
        end_byte += clen;
        taken += 1;
    }
    let next_offset = offset_chars + taken;
    Ok((text[start_byte..end_byte].to_string(), next_offset, next_offset < total_chars))
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*ASK_LINE_RE, &*ANSWER_LINE_RE, &*CAPTURE_HEAD_RE, &*DIGEST_HEAD_RE,
        &*QUESTION_CUE_RE, &*EXPLICIT_VAULT_REFUSAL_RE, &*SHORT_REFUSAL_RE,
        &*NON_ANSWER_RE, &*STATUS_WORD_RE, &*WIKILINK_RE, &*ARROW_FACT_RE, &*INLINE_CHANGE_RE, &*ITEM_META_RE,
    ] { let _ = re.as_str(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_ignores_frontmatter_and_fences_and_lossless_paging_reassembles() {
        let doc = "---\ntitle: 测试文档\nstatus: active\n---\n\n前置简介。\n\n# 第一章\n\n```bash\n# 代码注释不是标题\n```\n\n中文多字节内容测试一二三四五六七八九十，第二段继续补充细节。\n\n## 子节 1.1\n\n结束行。\n";
        let secs = parse_markdown_outline(doc);
        let ids: Vec<&str> = secs.iter().map(|(s, _, _)| s.section_id.as_str()).collect();
        assert_eq!(ids, vec!["s0000", "s0001", "s0002"]);
        assert_eq!(secs[1].0.title, "第一章");
        assert_eq!(secs[2].0.title, "子节 1.1");

        let sec1 = &doc[secs[1].1..secs[1].2];
        let mut rebuilt = String::new();
        let mut off = 0usize;
        loop {
            let (chunk, next, more) = slice_utf8_lossless(sec1, off, 32).unwrap();
            assert!(chunk.len() <= 32);
            rebuilt.push_str(&chunk);
            off = next;
            if !more { break; }
        }
        assert_eq!(rebuilt, sec1);
        assert!(slice_utf8_lossless(sec1, sec1.chars().count() + 1, 32).is_err());

        // UTF-8 BOM without frontmatter, 4-backtick fence containing 3-backtick, and `# C#` title.
        let bom_doc = "\u{feff}# C#\n\n````md\n```\n# FakeInside4Fence\n```\n````\n\n## RealAfter\nbody\n";
        let bom_secs = parse_markdown_outline(bom_doc);
        assert_eq!(bom_secs.len(), 2, "bom_secs={bom_secs:?}");
        assert_eq!(bom_secs[0].0.title, "C#");
        assert_eq!(bom_secs[1].0.title, "RealAfter");
    }
}
