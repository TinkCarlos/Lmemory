use crate::redact::{is_secret_page, redact};
use crate::tokenize::compact_norm;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEAD_STATUSES: &[&str] = &[
    "superseded", "retired", "rejected", "deprecated", "archived", "generated",
];

static ASK_LINE_RE: Lazy<Regex> = Lazy::new(|| {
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
static ITEM_META_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"<!--\s*lmemory-item:(\{.*?\})\s*-->").unwrap());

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
    if meta.get("valid_from").is_some_and(|v| v.trim().len() == 10 && v.trim() > today) { return false; }
    if meta.get("invalid_at").is_some_and(|v| v.trim().len() == 10 && v.trim() <= today) { return false; }
    true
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
    let is_excerpt = meta.get("type").map(|s| s.as_str()) == Some("session-excerpt");
    let role_lines = meta.get("excerpt_format").map(|s| s.as_str()) == Some("role-lines-v2");
    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = Vec::new();
    let mut turn_counter = 0usize;

    if is_excerpt {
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
                in_ans = false;
                in_digest = DIGEST_HEAD_RE.is_match(line);
                in_capture = CAPTURE_HEAD_RE.is_match(line);
                explicit_roles = role_lines || line.trim_end() == "## 补录原对话";
                continue;
            }
            if in_digest {
                let s = line.trim();
                if let Some(bullet) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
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
                continue;
            }
            if cur_ask.is_none() { continue; }
            let ac = if !explicit_roles || line.starts_with("  **") { ANSWER_LINE_RE.captures(line) } else { None };
            if let Some(ac) = ac {
                in_ans = true;
                if cur_ans_line == 0 { cur_ans_line = lno; }
                if !ac[1].trim().is_empty() { cur_ans.push(ac[1].trim().to_string()); }
            } else if in_ans {
                if line.trim().is_empty() { cur_ans.push(String::new()); }
                else if line.starts_with("  ") { cur_ans.push(line[2..].trim_end().to_string()); }
                else {
                    flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
                    in_ans = false;
                }
            } else if line.starts_with("  ") && !line.trim().is_empty() {
                if let Some(ref mut a) = cur_ask { a.push('\n'); a.push_str(line.trim()); }
            }
        }
        flush(&mut out, &mut turn_counter, &mut cur_ask, &mut cur_hm, cur_ask_line, &mut cur_ans, cur_ans_line);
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
        let scope = meta.get("scope").map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
            .unwrap_or_else(|| if canon_rel.starts_with("02 经验与方法/防错规则/通用/") { "global".into() } else { "project".into() });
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
                        slot: if slot.is_empty() { compact_norm(&val_s).chars().take(24).collect() } else { compact_norm(&slot) },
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
            let slot_k: String = compact_norm(&old_v).chars().take(24).collect();
            out.push(ExtractedFact {
                project_root: project_root.clone(), entity: project.clone(),
                slot: if slot_k.is_empty() { compact_norm(&new_v).chars().take(24).collect() } else { slot_k },
                value: format!("原来 {old_v} → 改成 {new_v}"), old_value: old_v, status: "active".into(),
                confidence: "high".into(), day: day.clone(), hm, rel: rel.into(), line_no: lno,
                scope: "project".into(), fact_kind: "fact".into(), occurrences: 1, aliases: String::new(),
            });
        } else if is_excerpt || doc_type == "correction" {
            let slot_k: String = compact_norm(&bullet).chars().take(24).collect();
            if slot_k.len() >= 4 {
                out.push(ExtractedFact {
                    project_root: project_root.clone(), entity: project.clone(), slot: slot_k,
                    value: bullet, old_value: String::new(), status: "active".into(), confidence: "medium".into(),
                    day: day.clone(), hm: "00:00".into(), rel: rel.into(), line_no: lno,
                    scope: "project".into(), fact_kind: "fact".into(), occurrences: 1, aliases: String::new(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*ASK_LINE_RE, &*ANSWER_LINE_RE, &*CAPTURE_HEAD_RE, &*DIGEST_HEAD_RE,
        &*QUESTION_CUE_RE, &*EXPLICIT_VAULT_REFUSAL_RE, &*SHORT_REFUSAL_RE,
        &*NON_ANSWER_RE, &*STATUS_WORD_RE, &*WIKILINK_RE, &*ARROW_FACT_RE, &*INLINE_CHANGE_RE, &*ITEM_META_RE,
    ] { let _ = re.as_str(); }
}
