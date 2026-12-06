use crate::redact::{is_secret_page, redact};
use crate::tokenize::compact_norm;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::BTreeMap;

pub const DEAD_STATUSES: &[&str] = &[
    "superseded",
    "retired",
    "rejected",
    "deprecated",
    "archived",
    "generated",
];

static ASK_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^- \*\*(?:问|Q)\*\*(?:\s*[（(]([^）)\n]*)[）)])?\s*[：:]\s?(.*)$").unwrap()
});
static ANSWER_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s+\*\*(?:答|A)\*\*[：:]\s?(.*)$").unwrap());
static CAPTURE_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^## (?:摘录(?:[（( ]|$)|Excerpt(?:[（( ]|$)|补录原对话\s*$)").unwrap()
});
static DIGEST_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^## (?:定了什么|What was decided|现在有效的)").unwrap()
});
static QUESTION_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)[?？]|^\s*(?:what|which|how|when|where|who|why|whose|is|are|do|does|did|can|could|should|would|will)\b|吗|什么|怎么|怎样|哪|是否|多少|有没有|几|为何|为什么|查一下|查查|look (?:it )?up")
        .unwrap()
});
static EXPLICIT_VAULT_REFUSAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)recall:\s*none|(?:(?:the|your|this)\s+)?(?:vault|memory|notes)\s+(?:has\s+(?:nothing|no\s+(?:direct\s+answer|record|mention|info(?:rmation)?|evidence))\b|does(?:\s+not|n['’]t)\s+(?:have|cover|say|know))|not\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|(?:there\s+is\s+)?no\s+record\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|(?:couldn't|could\s+not|can't|cannot)\s+find\s+[^.!?;,\n]{0,40}\bin\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|(?:(?:我的|你的|该|当前)?(?:记忆|知识)库(?:里|中)?|(?:我的|你的|该|当前)库(?:里|中))没有(?:这件事|这方面|相关|记录)?|记忆里没有(?:这件事|记录)?",
    )
    .unwrap()
});
static SHORT_REFUSAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)no record\b|nothing (?:about|on) (?:it|this|that)|(?:does(?:n't| not)|i\s+(?:don't|do\s+not))\s+(?:have|cover|say|know)|库里没有|没有(?:这方面的)?记录|没有记下|查不到|没找到|没有找到|找不到|不知道",
    )
    .unwrap()
});
static UNCONDITIONAL_SHORT_REFUSAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)no record\b|nothing (?:about|on) (?:it|this|that)|i (?:don't|do not) know|库里没有|没有(?:这方面的)?记录|没有记下|查不到|不知道",
    )
    .unwrap()
});
static NON_ANSWER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:ok|okay|noted|got it|sure|yes|no|thanks|thank you|好的|收到|明白|了解|好|嗯|是|不是|行|没问题|谢谢)[.!。！…]*$",
    )
    .unwrap()
});
static STATUS_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:active|provisional|candidate|superseded|retired|rejected|status|状态)\b")
        .unwrap()
});
static WIKILINK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[\[([^\]|#\n]+)(?:[|#][^\]]*)?\]\]").unwrap());
static ARROW_FACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:[-*]\s+)?(?:原来\s*|Previously\s*:?\s*)?(.+?)\s*(?:→|->)\s*(?:改成\s*|改为\s*|Now\s*:?\s*)?(.+?)(?:[（(](\d{1,2}:\d{2})[）)])?\s*$")
        .unwrap()
});
static INLINE_CHANGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*-\s*⚠\s*(?:已改|changed)(?:[（(]([^）)]*)[）)])?[：:]\s*(.+)$").unwrap()
});

pub fn split_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !normalized.starts_with("---\n") && !normalized.starts_with("---\r\n") {
        return (BTreeMap::new(), normalized);
    }
    let after_open = if normalized.starts_with("---\r\n") {
        &normalized[5..]
    } else {
        &normalized[4..]
    };
    let mut end_offset = None;
    let mut body_offset = None;
    let mut pos = 0;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed == "---" {
            end_offset = Some(pos);
            body_offset = Some(pos + line.len());
            break;
        }
        pos += line.len();
    }
    let (Some(end), Some(b_off)) = (end_offset, body_offset) else {
        return (BTreeMap::new(), normalized);
    };
    let fm_block = &after_open[..end];
    let body = &after_open[b_off..];
    let mut meta = BTreeMap::new();
    let mut current_list_key: Option<String> = None;
    for raw_line in fm_block.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if (raw_line.starts_with("  - ") || raw_line.starts_with("- ")) && current_list_key.is_some()
        {
            let item = trimmed
                .trim_start_matches('-')
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !item.is_empty() {
                let k = current_list_key.as_ref().unwrap();
                let entry = meta.entry(k.clone()).or_insert_with(String::new);
                if !entry.is_empty() {
                    entry.push_str("; ");
                }
                entry.push_str(item);
            }
            continue;
        }
        if let Some((k, v)) = raw_line.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if val.is_empty() {
                current_list_key = Some(key.clone());
                meta.entry(key).or_default();
            } else {
                current_list_key = None;
                meta.insert(key, val);
            }
        }
    }
    (meta, body)
}

pub fn tier_of(canon_rel: &str, status: &str) -> &'static str {
    let st = status.trim().to_lowercase();
    if DEAD_STATUSES.contains(&st.as_str()) {
        return "dead";
    }
    if canon_rel.starts_with("02 经验与方法/主题档案/") {
        return "topic";
    }
    if matches!(
        canon_rel,
        "AGENTS.md" | "Agent第二大脑.md" | "01 项目/项目.md"
    ) || canon_rel.starts_with("02 经验与方法/")
        || canon_rel.starts_with("90 系统文件/Agent记忆/")
        || canon_rel.starts_with("90 系统文件/自动化/")
        || (canon_rel.starts_with("90 系统文件/") && canon_rel.contains("协作/"))
    {
        return "rule";
    }
    if canon_rel.starts_with("05 时间日志/") {
        return "log";
    }
    if canon_rel.starts_with("01 项目/") || canon_rel.starts_with("04 已完成与复盘/") {
        return "project";
    }
    "other"
}

pub fn in_force(meta: &BTreeMap<String, String>, today: &str) -> bool {
    let st = meta
        .get("status")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    if DEAD_STATUSES.iter().any(|d| *d != "generated" && *d == st) {
        return false;
    }
    if let Some(vf) = meta.get("valid_from") {
        let vf = vf.trim();
        if vf.len() == 10 && vf > today {
            return false;
        }
    }
    if let Some(ia) = meta.get("invalid_at") {
        let ia = ia.trim();
        if ia.len() == 10 && ia <= today {
            return false;
        }
    }
    true
}

pub fn first_heading(body: &str) -> String {
    for line in body.lines() {
        if let Some(h) = line.strip_prefix("# ") {
            let t = h.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

fn clean_rule_line(line: &str) -> String {
    let s = line
        .trim()
        .trim_start_matches(&['-', '*', '>'][..])
        .trim()
        .replace("**", "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

pub fn extract_how(
    canon_rel: &str,
    meta: &BTreeMap<String, String>,
    body: &str,
    vault_lang: &str,
) -> String {
    if is_secret_page(canon_rel, meta) {
        return if vault_lang == "en" {
            "(secret page: path only, never quoted)".to_string()
        } else {
            "（机密页：只给路径，不引用原文）".to_string()
        };
    }
    if let Some(h) = meta.get("how") {
        let t = h.trim();
        if !t.is_empty() {
            return truncate_chars(&redact(t), 80);
        }
    }
    let mut in_fence = false;
    let mut bold_pick: Option<String> = None;
    let mut plain_pick: Option<String> = None;
    for raw in body.lines() {
        let s = raw.trim();
        if s.starts_with("```") || s.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence
            || s.is_empty()
            || s.starts_with('#')
            || s.starts_with('|')
            || s.starts_with("---")
            || s.starts_with("<!--")
        {
            continue;
        }
        let cleaned = clean_rule_line(s);
        if cleaned.chars().count() < 8 || STATUS_WORD_RE.is_match(&cleaned) {
            continue;
        }
        if s.contains("**") && bold_pick.is_none() {
            bold_pick = Some(cleaned.clone());
            break;
        }
        if plain_pick.is_none() {
            plain_pick = Some(cleaned);
        }
    }
    let chosen = bold_pick.or(plain_pick).unwrap_or_default();
    truncate_chars(&redact(&chosen), 80)
}

pub fn is_question_text(ask: &str) -> bool {
    QUESTION_CUE_RE.is_match(ask)
}

pub fn is_refusal_answer(answer: &str) -> bool {
    let s = answer.trim();
    if s.is_empty() || NON_ANSWER_RE.is_match(s) {
        return true;
    }
    let char_len = s.chars().count();
    let head80: String = s.chars().take(80).collect();
    let head240: String = s.chars().take(240).collect();
    let head80_low = head80.to_lowercase();
    if head80_low.contains("recall: none") || head80_low.starts_with("memory: none") {
        return true;
    }
    // Substantive long answers (>=260 chars) may open with a brief parenthetical disclaimer like
    // "(Lmemory 记忆库中没有关于...的既有规定；以下基于源码/日志说明：...)" — never treat them as refusals!
    if char_len < 260 {
        if EXPLICIT_VAULT_REFUSAL_RE.is_match(&head240) {
            return true;
        }
        // Check standalone `库里没有` not preceded by CJK char (so `数据库里没有` is NEVER flagged)
        for (idx, _) in head240.match_indices("库里没有").chain(head240.match_indices("库中没有")) {
            let prev = head240[..idx].chars().next_back();
            if !prev.map_or(false, crate::tokenize::is_cjk) {
                return true;
            }
        }
    }
    if char_len >= 120 {
        return false;
    }
    if let Some(m) = SHORT_REFUSAL_RE.find(&head80) {
        if m.as_str().contains("库里没有") {
            let prev = head80[..m.start()].chars().next_back();
            if prev.map_or(false, crate::tokenize::is_cjk) {
                return false;
            }
        }
        let char_offset = head80[..m.start()].chars().count();
        return char_offset < 12 || UNCONDITIONAL_SHORT_REFUSAL_RE.is_match(m.as_str());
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

/// Parse all `(ask, answer)` turns AND distilled digest bullets from a page.
/// Preserves multi-paragraph answers across blank lines inside `## 摘录` / `## Excerpt` / `## 补录原对话`!
pub fn parse_page_turns(meta: &BTreeMap<String, String>, full_text: &str) -> Vec<ParsedTurn> {
    let is_excerpt = meta.get("type").map(|s| s.as_str()) == Some("session-excerpt");
    let role_lines = meta.get("excerpt_format").map(|s| s.as_str()) == Some("role-lines-v2");
    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut out = Vec::new();
    let mut turn_counter = 0usize;

    if is_excerpt {
        let mut in_digest = false;
        let mut in_capture = !role_lines;
        let mut explicit_roles = role_lines;

        let mut cur_ask: Option<String> = None;
        let mut cur_hm = String::new();
        let mut cur_ask_line = 0usize;
        let mut cur_ans_lines: Vec<String> = Vec::new();
        let mut cur_ans_line = 0usize;
        let mut in_ans = false;

        let flush = |out: &mut Vec<ParsedTurn>,
                     turn_counter: &mut usize,
                     cur_ask: &mut Option<String>,
                     cur_hm: &mut String,
                     cur_ask_line: usize,
                     cur_ans_lines: &mut Vec<String>,
                     cur_ans_line: usize| {
            if let Some(ask) = cur_ask.take() {
                // Trim trailing empty lines from answer while preserving internal paragraph breaks
                while cur_ans_lines.last().map_or(false, |l| l.trim().is_empty()) {
                    cur_ans_lines.pop();
                }
                let ans = cur_ans_lines.join("\n").trim().to_string();
                let ask_clean = ask.trim().to_string();
                if !ask_clean.is_empty() {
                    let is_ref = is_refusal_answer(&ans);
                    out.push(ParsedTurn {
                        turn_idx: *turn_counter,
                        hm: std::mem::take(cur_hm),
                        ask_norm: compact_norm(&ask_clean),
                        ask_raw: ask_clean,
                        ans_raw: ans,
                        ask_line: cur_ask_line,
                        ans_line: if cur_ans_line > 0 {
                            cur_ans_line
                        } else {
                            cur_ask_line
                        },
                        is_refusal: is_ref,
                        is_digest_bullet: false,
                    });
                    *turn_counter += 1;
                }
                cur_ans_lines.clear();
            }
        };

        let mut in_fm = lines.first().map_or(false, |l| l.trim() == "---");
        for (idx0, &line) in lines.iter().enumerate() {
            let lno = idx0 + 1;
            if in_fm {
                if idx0 > 0 && line.trim() == "---" {
                    in_fm = false;
                }
                continue;
            }
            if line.starts_with("## ") {
                flush(
                    &mut out,
                    &mut turn_counter,
                    &mut cur_ask,
                    &mut cur_hm,
                    cur_ask_line,
                    &mut cur_ans_lines,
                    cur_ans_line,
                );
                in_ans = false;
                in_digest = DIGEST_HEAD_RE.is_match(line);
                in_capture = CAPTURE_HEAD_RE.is_match(line);
                explicit_roles = role_lines || line.trim_end() == "## 补录原对话";
                continue;
            }
            if in_digest {
                let s = line.trim();
                if let Some(bullet) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
                    let clean_b = bullet.trim();
                    if clean_b.chars().count() >= 4
                        && !clean_b.contains("还没提炼")
                        && !clean_b.contains("没有定下来的事")
                    {
                        out.push(ParsedTurn {
                            turn_idx: turn_counter,
                            hm: String::new(),
                            ask_norm: compact_norm(clean_b),
                            ask_raw: clean_b.to_string(),
                            ans_raw: clean_b.to_string(),
                            ask_line: lno,
                            ans_line: lno,
                            is_refusal: false,
                            is_digest_bullet: true,
                        });
                        turn_counter += 1;
                    }
                }
                continue;
            }
            if !in_capture {
                continue;
            }
            if let Some(caps) = ASK_LINE_RE.captures(line) {
                flush(
                    &mut out,
                    &mut turn_counter,
                    &mut cur_ask,
                    &mut cur_hm,
                    cur_ask_line,
                    &mut cur_ans_lines,
                    cur_ans_line,
                );
                cur_hm = caps
                    .get(1)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default();
                cur_ask = Some(caps[2].to_string());
                cur_ask_line = lno;
                cur_ans_line = 0;
                in_ans = false;
                continue;
            }
            if cur_ask.is_none() {
                continue;
            }
            let ans_caps = if !explicit_roles || line.starts_with("  **") {
                ANSWER_LINE_RE.captures(line)
            } else {
                None
            };
            if let Some(ac) = ans_caps {
                in_ans = true;
                if cur_ans_line == 0 {
                    cur_ans_line = lno;
                }
                let said = ac[1].trim();
                if !said.is_empty() {
                    cur_ans_lines.push(said.to_string());
                }
            } else if in_ans {
                if line.trim().is_empty() {
                    cur_ans_lines.push(String::new());
                } else if line.starts_with("  ") {
                    cur_ans_lines.push(line[2..].trim_end().to_string());
                } else {
                    flush(
                        &mut out,
                        &mut turn_counter,
                        &mut cur_ask,
                        &mut cur_hm,
                        cur_ask_line,
                        &mut cur_ans_lines,
                        cur_ans_line,
                    );
                    in_ans = false;
                }
            } else if line.starts_with("  ") && !line.trim().is_empty() {
                if let Some(ref mut a) = cur_ask {
                    a.push('\n');
                    a.push_str(line.trim());
                }
            }
        }
        flush(
            &mut out,
            &mut turn_counter,
            &mut cur_ask,
            &mut cur_hm,
            cur_ask_line,
            &mut cur_ans_lines,
            cur_ans_line,
        );
    } else {
        // For non-session rule/topic/project pages, index heading-delimited sections as logical units
        let mut in_fm = lines.first().map_or(false, |l| l.trim() == "---");
        let mut cur_head = first_heading(full_text);
        let mut sec_lines: Vec<String> = Vec::new();
        let mut sec_start = 1usize;
        let flush_sec = |out: &mut Vec<ParsedTurn>,
                         turn_counter: &mut usize,
                         head: &str,
                         sec_lines: &mut Vec<String>,
                         start: usize| {
            let body = sec_lines.join("\n").trim().to_string();
            if body.chars().count() >= 6 {
                let q_text = if head.is_empty() {
                    body.lines().next().unwrap_or("").to_string()
                } else {
                    format!("{head} {}", body.lines().next().unwrap_or(""))
                };
                out.push(ParsedTurn {
                    turn_idx: *turn_counter,
                    hm: String::new(),
                    ask_norm: compact_norm(&q_text),
                    ask_raw: head.to_string(),
                    ans_raw: body,
                    ask_line: start,
                    ans_line: start,
                    is_refusal: false,
                    is_digest_bullet: false,
                });
                *turn_counter += 1;
            }
            sec_lines.clear();
        };
        for (idx0, &line) in lines.iter().enumerate() {
            let lno = idx0 + 1;
            if in_fm {
                if idx0 > 0 && line.trim() == "---" {
                    in_fm = false;
                }
                continue;
            }
            if line.starts_with('#') {
                flush_sec(
                    &mut out,
                    &mut turn_counter,
                    &cur_head,
                    &mut sec_lines,
                    sec_start,
                );
                cur_head = line.trim_start_matches('#').trim().to_string();
                sec_start = lno;
            } else if !line.trim().is_empty() {
                if sec_lines.is_empty() {
                    sec_start = lno;
                }
                sec_lines.push(line.to_string());
            }
        }
        flush_sec(
            &mut out,
            &mut turn_counter,
            &cur_head,
            &mut sec_lines,
            sec_start,
        );
    }
    out
}

pub fn extract_wikilinks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for caps in WIKILINK_RE.captures_iter(text) {
        let target = caps[1].trim().to_string();
        if !target.is_empty() && !out.contains(&target) {
            out.push(target);
        }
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
}

pub fn extract_facts_from_page(
    rel: &str,
    canon_rel: &str,
    meta: &BTreeMap<String, String>,
    full_text: &str,
    tier: &str,
    status: &str,
) -> Vec<ExtractedFact> {
    if tier == "dead" || DEAD_STATUSES.contains(&status.to_lowercase().as_str()) {
        return Vec::new();
    }
    let doc_type = meta.get("type").map(|s| s.as_str()).unwrap_or("");
    let project_root = meta.get("project_root").cloned().unwrap_or_default();
    let day = meta.get("date").cloned().unwrap_or_default();

    if doc_type == "guardrail" {
        let scope = meta
            .get("scope")
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if canon_rel.starts_with("02 经验与方法/防错规则/通用/") {
                    "global".to_string()
                } else {
                    "project".to_string()
                }
            });
        let eff_root = if scope == "global" {
            String::new()
        } else {
            project_root
        };
        let eff_entity = if scope == "global" {
            String::new()
        } else {
            meta.get("project").cloned().unwrap_or_default()
        };
        let occ = meta
            .get("occurrences")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let mut rule_val = String::new();
        let mut wrong_val = String::new();
        let mut rule_line = 1usize;
        let normalized = full_text.replace("\r\n", "\n");
        let mut in_fm = normalized.starts_with("---\n");
        for (idx0, line) in normalized.split('\n').enumerate() {
            let lno = idx0 + 1;
            if in_fm {
                if idx0 > 0 && line.trim() == "---" {
                    in_fm = false;
                }
                continue;
            }
            let s = line.trim();
            if let Some(r) = s
                .strip_prefix("- 正确规则：")
                .or_else(|| s.strip_prefix("- Rule:"))
                .or_else(|| s.strip_prefix("- 现在："))
                .or_else(|| s.strip_prefix("- Now:"))
            {
                if rule_val.is_empty() {
                    rule_val = r.trim().to_string();
                    rule_line = lno;
                }
            } else if let Some(w) = s
                .strip_prefix("- 曾犯错误：")
                .or_else(|| s.strip_prefix("- Mistake:"))
                .or_else(|| s.strip_prefix("- 原来："))
                .or_else(|| s.strip_prefix("- Was:"))
            {
                if wrong_val.is_empty() {
                    wrong_val = w.trim().to_string();
                }
            }
        }
        if rule_val.is_empty() {
            rule_val = meta
                .get("how")
                .cloned()
                .unwrap_or_default()
                .trim_start_matches("[通用]")
                .trim_start_matches("[项目]")
                .trim_start_matches("[global]")
                .trim_start_matches("[project]")
                .trim_start_matches("现在：")
                .trim()
                .to_string();
        }
        if rule_val.is_empty() {
            return Vec::new();
        }
        let slot_src = meta
            .get("when")
            .filter(|s| !s.trim().is_empty())
            .map(String::as_str)
            .unwrap_or(&rule_val);
        let slot_key: String = compact_norm(slot_src).chars().take(24).collect();
        return vec![ExtractedFact {
            project_root: eff_root,
            entity: eff_entity,
            slot: if slot_key.is_empty() {
                compact_norm(&rule_val).chars().take(24).collect()
            } else {
                slot_key
            },
            value: rule_val,
            old_value: wrong_val,
            status: "active".to_string(),
            confidence: "high".to_string(),
            day,
            hm: "00:00".to_string(),
            rel: rel.to_string(),
            line_no: rule_line,
            scope,
            fact_kind: "guardrail".to_string(),
            occurrences: occ,
        }];
    }

    let is_excerpt = doc_type == "session-excerpt";
    let normalized = full_text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();

    let mut out = Vec::new();
    let mut in_fm = lines.first().map_or(false, |l| l.trim() == "---");
    let mut in_capture = false;
    for (idx0, &line) in lines.iter().enumerate() {
        let lno = idx0 + 1;
        if in_fm {
            if idx0 > 0 && line.trim() == "---" {
                in_fm = false;
            }
            continue;
        }
        if line.starts_with("## ") {
            in_capture = CAPTURE_HEAD_RE.is_match(line);
            continue;
        }
        if is_excerpt && in_capture {
            // Raw conversation turns are not distilled facts unless in digest section
            continue;
        }
        let s = line.trim();
        if !s.starts_with("- ") && !s.starts_with("* ") {
            continue;
        }
        if INLINE_CHANGE_RE.is_match(s) {
            continue;
        }
        // Check if next line marks this line as `⚠ 已改`
        if let Some(next_line) = lines.get(idx0 + 1) {
            if INLINE_CHANGE_RE.is_match(next_line) {
                continue;
            }
        }
        let bullet = s[2..].trim();
        if bullet.is_empty()
            || bullet.contains("还没提炼")
            || bullet.contains("没有定下来的事")
        {
            continue;
        }
        if let Some(caps) = ARROW_FACT_RE.captures(bullet) {
            let old_v = caps[1].trim().to_string();
            let new_v = caps[2].trim().to_string();
            let hm = caps
                .get(3)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| "00:00".to_string());
            let slot_key = compact_norm(&old_v).chars().take(24).collect::<String>();
            out.push(ExtractedFact {
                project_root: project_root.clone(),
                entity: meta.get("project").cloned().unwrap_or_default(),
                slot: if slot_key.is_empty() {
                    compact_norm(&new_v).chars().take(24).collect()
                } else {
                    slot_key
                },
                value: format!("原来 {old_v} → 改成 {new_v}"),
                old_value: old_v,
                status: "active".to_string(),
                confidence: "high".to_string(),
                day: day.clone(),
                hm,
                rel: rel.to_string(),
                line_no: lno,
                scope: "project".to_string(),
                fact_kind: "fact".to_string(),
                occurrences: 1,
            });
        } else if is_excerpt || doc_type == "correction" {
            let slot_key: String = compact_norm(bullet).chars().take(24).collect();
            if slot_key.len() >= 4 {
                out.push(ExtractedFact {
                    project_root: project_root.clone(),
                    entity: meta.get("project").cloned().unwrap_or_default(),
                    slot: slot_key,
                    value: bullet.to_string(),
                    old_value: String::new(),
                    status: "active".to_string(),
                    confidence: "medium".to_string(),
                    day: day.clone(),
                    hm: "00:00".to_string(),
                    rel: rel.to_string(),
                    line_no: lno,
                    scope: "project".to_string(),
                    fact_kind: "fact".to_string(),
                    occurrences: 1,
                });
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*ASK_LINE_RE,
        &*ANSWER_LINE_RE,
        &*CAPTURE_HEAD_RE,
        &*DIGEST_HEAD_RE,
        &*QUESTION_CUE_RE,
        &*EXPLICIT_VAULT_REFUSAL_RE,
        &*SHORT_REFUSAL_RE,
        &*UNCONDITIONAL_SHORT_REFUSAL_RE,
        &*NON_ANSWER_RE,
        &*STATUS_WORD_RE,
        &*WIKILINK_RE,
        &*ARROW_FACT_RE,
        &*INLINE_CHANGE_RE,
    ] {
        let _ = re.as_str();
    }
}
