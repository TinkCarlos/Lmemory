use crate::associate::{self, AssocHit, ConflictInfo};
use crate::config::expand_tilde;
use crate::embed;
use crate::index::{self, load_answer_cards_map, page_card_hashes, RefreshStats};
use crate::markdown::{is_question_text, is_refusal_answer, split_frontmatter};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{
    analyze_query, char_bigrams, compact_norm, dice_similarity, fold_text, identifier_position,
    is_cjk_bigram, is_hiragana_only, separate_identifiers, subword_tokens, tokens, QueryAnalysis,
};
use crate::zones;
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

pub const DEFAULT_LIMIT: usize = 5;
pub const DIRECT_FIRST: usize = 3;
pub const RANK1_ANS_MAX_CHARS: usize = 3600;
pub const RANK1_PASSAGE_MAX_CHARS: usize = 2400;
pub const COMPACT_SNIPPET_MAX_CHARS: usize = 220;

static HISTORY_QUOTE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"「([^\n]{4,512})」|『([^\n]{4,512})』|“([^\n]{4,512})”|"([^"\n]{4,512})"|«([^\n»]{4,512})»"#).unwrap()
});
static HISTORY_CTX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)我问|之前问|当时|那时|那次|历史对话|上次问|问过|问的|怎么答|说过什么|\b(?:asked|said|conversation|chat|previously\s+asked|at\s+the\s+time)\b").unwrap()
});
static HISTORY_PROJECT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?ix)
        (?:(?:项目|\bproject)\s*[:：]\s*|\b(?:in|for)\s+(?:the\s+)?project\s+)([\p{L}\p{N}_.-]+)
        | (?:在|关于)\s*([\p{L}\p{N}_.-]+?)\s*项目
        | (?:^|\s)([a-z][a-z0-9_.-]*)\s+(?:项目|project\b)
        | 在\s*([a-z][a-z0-9_.-]*)\s*[里中]
        | (?:^|[\s，,：:])([\p{L}][\p{L}\p{N}_.-]*?)\s*(?:那次|那天|那回)
        | \b(?:in|for|within|under)\s+(?:the\s+)?([a-z][a-z0-9_.-]*)").unwrap()
});
static EXPLICIT_ISO_DATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?-u:\b)(?:(\d{4})[-/])?(\d{1,2})[-/](\d{1,2})(?-u:\b)").unwrap());
static EXPLICIT_ZH_MD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[^\d])(?:(\d{4})\s*年\s*)?(\d{1,2})\s*月\s*(\d{1,2})\s*[日号]").unwrap());
static EXPLICIT_ZH_PERIOD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[^\d])(\d{1,2})\s*月\s*(初|上旬|中|中旬|底|末|下旬)").unwrap());
static QUOTED_SUBJECT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"「([^」\n]{2,80})」|『([^』\n]{2,80})』|“([^”\n]{2,80})”|《([^》\n]{2,80})》|"([^"\n]{2,80})""#).unwrap()
});
static PROPER_ASCII_WORD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9_]{2,}").unwrap());
static EXPLICIT_TURN_OVERRIDE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:\boverride\b|\binstead\s+of\b|\b(?:change|switch|replace)\b.{1,36}\b(?:to|with)\b|改成|改为|改用|换成|换用|不再用|不要再.{0,12}(?:改|用)|不对[，,！!\s]*(?:改成|改为|改用|换成|用)|→|->)").unwrap()
});

fn is_project_skeleton_page(canon_rel: &str, how: &str) -> bool {
    let cl = canon_rel.trim().to_lowercase();
    let is_skel_path = matches!(
        cl.as_str(),
        "01 项目/项目.md"
            | "01 项目/示例项目/示例项目.md"
            | "01 projects/projects.md"
            | "01 projects/sample project/sample project.md"
    );
    if !is_skel_path {
        return false;
    }
    let h = how.trim().to_lowercase();
    h.is_empty()
        || h.contains("把示例项目换成你自己的")
        || h.contains("正在做的事放这里")
        || h.contains("虚构的项目，只用来演示路由")
        || h.contains("replace the sample project with your own")
        || h.contains("work in progress lives here")
        || h.contains("fictional project. demonstrates routing")
}

fn explicitly_asks_project_skeleton(cleaned_query: &str) -> bool {
    let q = cleaned_query.to_lowercase();
    [
        "示例项目",
        "正在做的事",
        "还在做的事",
        "仓库自带",
        "sample project",
        "projects folder",
        "work in progress",
    ]
    .iter()
    .any(|kw| q.contains(kw))
}

fn is_month_or_weekday(low: &str) -> bool {
    matches!(
        low,
        "january" | "february" | "march" | "april" | "june" | "july"
            | "august" | "september" | "october" | "november" | "december"
            | "monday" | "tuesday" | "wednesday" | "thursday" | "friday" | "saturday" | "sunday"
    )
}

fn extract_proper_entities(cleaned: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in PROPER_ASCII_WORD_RE.find_iter(cleaned) {
        let raw = m.as_str();
        let low = raw.to_lowercase();
        if crate::tokenize::is_en_stopword(&low) || is_month_or_weekday(&low) {
            continue;
        }
        let has_upper = raw.bytes().any(|b| b.is_ascii_uppercase());
        let has_lower = raw.bytes().any(|b| b.is_ascii_lowercase());
        let has_digit_or_us = raw.bytes().any(|b| b.is_ascii_digit() || b == b'_');
        let all_upper = has_upper && !has_lower;
        let is_camel = has_upper && has_lower && raw.as_bytes()[1..].iter().any(|b| b.is_ascii_uppercase());
        let prev_non_ws = cleaned[..m.start()]
            .trim_end_matches(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}'
                            | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』'
                            | '（' | '）' | '【' | '】' | '《' | '》'
                    )
            })
            .chars()
            .next_back();
        let at_sentence_start = matches!(
            prev_non_ws,
            None | Some('.' | '?' | '!' | ':' | ';' | '\n' | '。' | '？' | '！' | '：' | '；')
        );
        let mid_cap = !at_sentence_start && raw.as_bytes()[0].is_ascii_uppercase();
        if all_upper || is_camel || has_digit_or_us || mid_cap {
            if !out.contains(&low) {
                out.push(low);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct SnippetLine {
    pub line: usize,
    pub end_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecallHit {
    pub rel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub tier: String,
    pub status: String,
    pub doc_type: String,
    pub date: String,
    pub title: String,
    pub how: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated_answer: Option<String>,
    pub snippets: Vec<SnippetLine>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KbHit {
    pub rel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub kb: String,
    pub tier: String,
    pub status: String,
    pub score: f64,
    pub title: String,
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub signals: String,
    pub snippets: Vec<SnippetLine>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RecallResult {
    pub hits: Vec<RecallHit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assoc: Vec<AssocHit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kb: Vec<KbHit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kb_confidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<ConflictInfo>,
    pub confidence: String,
    pub margin: f64,
    pub strong: usize,
    pub partial: bool,
    pub clipped: bool,
    pub query_tokens: Vec<String>,
    pub stats: RefreshStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked: Vec<String>,
    pub asked_lead: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_identifiers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_matches: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unseen_note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RecallProjectCtx {
    pub project_root: String,
    pub project_name: String,
}

impl RecallProjectCtx {
    pub fn from_arg(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.is_empty() { return None; }
        if t.contains('/') || t.contains('\\') || t.starts_with('~') {
            let root = crate::config::project_root(t);
            if crate::config::is_container_parent_dir(Path::new(&root)) {
                return None;
            }
            let name = Path::new(&root).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            Some(Self { project_root: root, project_name: name })
        } else {
            if crate::config::is_container_dir_name(t) {
                return None;
            }
            Some(Self { project_root: String::new(), project_name: t.to_string() })
        }
    }
    pub fn matches_doc(&self, doc_project: &str, doc_project_root: &str) -> bool {
        (!self.project_root.is_empty() && !doc_project_root.is_empty() && doc_project_root.eq_ignore_ascii_case(&self.project_root))
            || (!self.project_name.is_empty() && !doc_project.is_empty() && doc_project.eq_ignore_ascii_case(&self.project_name))
    }
}

#[derive(Debug, Clone)]
struct TurnMatch {
    turn_idx: usize,
    ask_raw: String,
    ans_raw: String,
    ask_line: usize,
    ans_line: usize,
    is_refusal: bool,
    is_digest: bool,
    is_exact_ask: bool,
    turn_score: f64,
}

#[derive(Debug, Clone)]
struct PassageHit {
    rid: i64,
    line_start: usize,
    line_end: usize,
    text_raw: String,
    sem_cos: f32,
    fts_score: f64,
}

fn single_line_clean(s: &str, max_chars: usize) -> String {
    let collapsed = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    let red = redact(&collapsed);
    if red.chars().count() <= max_chars {
        red
    } else {
        let cut: String = red.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn parse_hm_minutes(hm: &str) -> Option<u32> {
    let b = hm.as_bytes();
    (b.len() == 5 && b[2] == b':')
        .then(|| hm[0..2].parse::<u32>().ok().zip(hm[3..5].parse::<u32>().ok()).map(|(h, m)| h * 60 + m))
        .flatten()
        .filter(|&m| m < 1440)
}

fn next_prefix_bound(s: &str) -> String {
    let mut chars: Vec<char> = s.chars().collect();
    while let Some(c) = chars.pop() {
        if let Some(nc) = char::from_u32(c as u32 + 1) {
            chars.push(nc);
            return chars.into_iter().collect();
        }
    }
    "\u{10FFFF}".to_string()
}

fn fts_or_query(toks: &[String]) -> Option<String> {
    let parts: Vec<String> = toks.iter().map(|t| t.replace('"', "")).filter(|t| !t.is_empty()).map(|t| format!("\"{t}\"")).collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

fn score_turn_candidate(
    turn_idx: usize, ask_raw: String, ans_raw: String, ask_norm: &str, hm: &str,
    ask_line: usize, ans_line: usize, is_ref: bool, is_dig: bool, fts_sc: f64,
    qa: &QueryAnalysis, tok_weights: &HashMap<String, f64>, total_w: f64, sem_cos: f32,
) -> TurnMatch {
    let ask_set: HashSet<String> = tokens(&ask_raw).into_iter().collect();
    let ans_set: HashSet<String> = tokens(&ans_raw).into_iter().collect();
    let (mut ask_w, mut union_w) = (0.0, 0.0);
    for (qt, &w) in tok_weights {
        let in_ask = ask_set.contains(qt);
        if in_ask { ask_w += w; }
        if in_ask || ans_set.contains(qt) { union_w += w; }
    }
    let ask_cov = (ask_w / total_w).clamp(0.0, 1.0);
    let union_cov = (union_w / total_w).clamp(0.0, 1.0);

    let ask_bgs = char_bigrams(ask_norm);
    let dice = dice_similarity(&qa.char_bgs, &ask_bgs);
    let q_in_ask = if qa.char_bgs.len() >= 4 && !ask_bgs.is_empty() {
        qa.char_bgs.intersection(&ask_bgs).count() as f64 / qa.char_bgs.len() as f64
    } else { dice };
    let mut align = dice.max(q_in_ask * 0.96);
    let exact_eq = !qa.norm.is_empty() && ask_norm == qa.norm;
    let prefix_exact = !qa.norm.is_empty() && qa.norm.chars().count() >= 14 && (exact_eq || ask_norm.starts_with(&qa.norm));
    if prefix_exact { align = align.max(0.96); }

    let is_exact_ask = !is_ref && !is_dig && !ans_raw.trim().is_empty()
        && (exact_eq || prefix_exact || (ask_cov >= 0.68 && align >= 0.68) || align >= 0.85);
    let ans_low = ans_raw.to_lowercase();
    let ans_anchors = qa.anchors.iter().filter(|a| {
        let al = a.to_lowercase();
        ans_low.contains(&al) || ans_set.contains(&al)
    }).count();

    let mut sc = if is_exact_ask { fts_sc.clamp(0.0, 20.0) * 0.25 } else { fts_sc.max(0.0) * (0.55 + union_cov) };
    if ask_cov >= 0.55 || align >= 0.65 {
        sc += 95.0 * ask_cov * align + 35.0 * union_cov + (ans_anchors.min(3) as f64) * 8.0;
    } else if !is_ref && !is_dig && (union_cov >= 0.30 || ans_anchors >= 1) {
        sc += 46.0 * union_cov + (ans_anchors.min(4) as f64) * 14.0;
    }
    if sem_cos > 0.785 && !is_ref && !is_dig {
        sc += ((sem_cos - 0.785) as f64) * 160.0;
    }
    if exact_eq { sc += 260.0; } else if prefix_exact { sc += 220.0; }
    let has_signal = ask_cov >= 0.35 || union_cov >= 0.35 || align >= 0.50 || ans_anchors >= 1 || sem_cos >= 0.785;
    if !is_dig && !is_ref && !ans_raw.is_empty() && has_signal {
        sc += 4.0;
        if is_exact_ask {
            sc += 14.0 * (ans_raw.chars().count().min(120) as f64 / 120.0);
            if let Some(m) = parse_hm_minutes(hm) { sc += 18.0 + 6.0 * (m as f64 / 1440.0); }
            sc += 0.25 * (ask_line.min(4000) as f64 / 4000.0);
        }
    }
    TurnMatch { turn_idx, ask_raw, ans_raw, ask_line, ans_line, is_refusal: is_ref, is_digest: is_dig, is_exact_ask, turn_score: sc }
}

fn is_explicit_turn_override_ask(ask: &str) -> bool {
    let trimmed = ask.trim();
    if trimmed.is_empty() || !EXPLICIT_TURN_OVERRIDE_RE.is_match(trimmed) {
        return false;
    }
    let has_arrow_or_replace = trimmed.contains('→')
        || trimmed.contains("->")
        || trimmed.contains("改成")
        || trimmed.contains("改为")
        || trimmed.contains("改用")
        || trimmed.contains("换成")
        || trimmed.contains("换用")
        || trimmed.to_lowercase().contains("override")
        || trimmed.to_lowercase().contains("instead of");
    has_arrow_or_replace || !is_question_text(trimmed)
}

fn find_intra_session_override(con: &Connection, rid: i64, base: &TurnMatch, qa: &QueryAnalysis) -> Option<TurnMatch> {
    let mut stmt = con.prepare(
        "SELECT turn_idx, ask_raw, ans_raw, ask_line, ans_line, is_refusal, is_digest FROM turns WHERE rid = ?1 AND turn_idx > ?2 AND turn_idx <= ?3 AND is_digest = 0 ORDER BY turn_idx ASC",
    ).ok()?;
    let rows: Vec<_> = stmt.query_map(params![rid, base.turn_idx as i64, (base.turn_idx + 3) as i64], |r| {
        Ok((r.get::<_, i64>(0)? as usize, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, i64>(3)? as usize, r.get::<_, i64>(4)? as usize, r.get::<_, i64>(5)? != 0, r.get::<_, i64>(6)? != 0))
    }).ok()?.filter_map(Result::ok).collect();

    let base_toks: HashSet<String> = tokens(&format!("{} {}", base.ask_raw, base.ans_raw)).into_iter().filter(|t| t.chars().count() >= 2).collect();
    let q_toks: HashSet<&str> = qa.content_tokens.iter().map(String::as_str).collect();
    let mut best = None;
    for (tidx, ask_r, ans_r, al, ansl, is_ref, is_dig) in rows {
        if is_ref || ans_r.trim().is_empty() || !is_explicit_turn_override_ask(&ask_r) {
            continue;
        }
        let ask_toks: HashSet<String> = tokens(&ask_r).into_iter().filter(|t| t.chars().count() >= 2).collect();
        let cur_toks: HashSet<String> = tokens(&format!("{ask_r} {ans_r}")).into_iter().filter(|t| t.chars().count() >= 2).collect();
        let query_aligned = q_toks.iter().any(|qt| ask_toks.contains(*qt));
        let adjacent_base = tidx == base.turn_idx + 1 && base_toks.intersection(&cur_toks).count() >= 1;
        if query_aligned || adjacent_base {
            best = Some(TurnMatch {
                turn_idx: tidx, ask_raw: ask_r, ans_raw: ans_r, ask_line: al, ans_line: ansl,
                is_refusal: is_ref, is_digest: is_dig, is_exact_ask: false, turn_score: base.turn_score + 40.0,
            });
        }
    }
    best
}

fn answer_passage(answer: &str, qa: &QueryAnalysis, limit: usize) -> (usize, String) {
    let head = single_line_clean(answer, limit);
    if !head.ends_with('…') { return (0, head); }
    let head_low = head.to_lowercase();
    let mut terms: Vec<&str> = qa.anchors.iter().map(String::as_str)
        .chain(qa.content_tokens.iter().filter(|t| t.chars().count() >= 3).map(String::as_str))
        .filter(|t| !head_low.contains(&t.to_lowercase())).collect();
    terms.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
    for term in terms {
        let Ok(pat) = regex::RegexBuilder::new(&regex::escape(term)).case_insensitive(true).build() else { continue; };
        let Some(hit) = pat.find(answer) else { continue; };
        let prefix = &answer[..hit.start()];
        let start = prefix.rfind('\n').map_or(0, |i| i + 1).max(prefix.char_indices().rev().nth(limit / 4).map_or(0, |(i, _)| i));
        return (answer[..start].bytes().filter(|b| *b == b'\n').count(), single_line_clean(&answer[start..], limit));
    }
    (0, head)
}

fn build_snippets_for_hit(
    con: &Connection, vault: &Path, rid: i64, rel: &str, canon_rel: &str, doc_type: &str,
    qa: &QueryAnalysis, best_turn: Option<&TurnMatch>, best_passage: Option<&PassageHit>,
    is_rank1: bool, lines_budget: usize,
) -> Vec<SnippetLine> {
    if lines_budget == 0 { return Vec::new(); }
    let Ok(raw_text) = fs::read_to_string(vault.join(rel)) else { return Vec::new(); };
    let (meta, _) = split_frontmatter(&raw_text);
    if is_secret_page(canon_rel, &meta) { return Vec::new(); }
    let vlang = zones::lang(vault);
    let (label, ask_label) = if vlang == "en" { ("**A**: ", "- **Q**: ") } else { ("**答**：", "- **问**：") };
    let ans_cap = if is_rank1 { RANK1_ANS_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };

    if doc_type == "session-excerpt" {
        if let Some(t) = best_turn.filter(|t| !t.ans_raw.trim().is_empty()) {
            let override_turn = is_rank1.then(|| find_intra_session_override(con, rid, t, qa)).flatten();
            let primary = override_turn.as_ref().unwrap_or(t);
            let mut out = Vec::new();
            let ask_snip = single_line_clean(&primary.ask_raw, COMPACT_SNIPPET_MAX_CHARS);
            if !ask_snip.is_empty() && !primary.is_digest {
                out.push(SnippetLine { line: primary.ask_line.max(1), end_line: None, text: format!("{ask_label}{ask_snip}") });
            }
            let (offset, ans_snip) = answer_passage(&primary.ans_raw, qa, ans_cap);
            out.push(SnippetLine {
                line: primary.ans_line.max(primary.ask_line + 1) + offset, end_line: None,
                text: if primary.is_digest { ans_snip } else { format!("{label}{ans_snip}") },
            });
            if is_rank1 && override_turn.is_some() {
                let (_, old_snip) = answer_passage(&t.ans_raw, qa, 200);
                out.push(SnippetLine { line: t.ans_line.max(t.ask_line + 1), end_line: None, text: format!("(superseded earlier turn L{}) {old_snip}", t.ask_line) });
            }
            if !is_rank1 && out.len() > 1 { return vec![out.pop().unwrap()]; }
            return out;
        }
    }

    if let Some(ph) = best_passage {
        let cap = if is_rank1 { RANK1_PASSAGE_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };
        return vec![SnippetLine {
            line: ph.line_start.max(1), end_line: (ph.line_end > ph.line_start).then_some(ph.line_end),
            text: single_line_clean(&ph.text_raw, cap),
        }];
    }

    let qset: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();
    let mut scored = Vec::new();
    let mut in_fm = raw_text.starts_with("---\n");
    for (idx0, raw_l) in raw_text.lines().enumerate() {
        if in_fm { if idx0 > 0 && raw_l.trim() == "---" { in_fm = false; } continue; }
        let s = raw_l.trim();
        if s.is_empty() || s == "---" { continue; }
        let ltoks: HashSet<String> = tokens(s).into_iter().collect();
        let n = qset.iter().filter(|&&qt| ltoks.contains(qt)).count();
        if n > 0 { scored.push((n, idx0 + 1, s.to_string())); }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let cap = if is_rank1 { RANK1_PASSAGE_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };
    scored.into_iter().take(lines_budget).map(|(_, ln, txt)| SnippetLine { line: ln, end_line: None, text: single_line_clean(&txt, cap) }).collect()
}

fn extract_query_date_cues(query: &str) -> (Vec<(Option<u16>, u8, u8)>, Vec<(u8, u8, u8)>) {
    let (mut exact, mut periods) = (Vec::new(), Vec::new());
    for caps in EXPLICIT_ISO_DATE_RE.captures_iter(query).chain(EXPLICIT_ZH_MD_RE.captures_iter(query)) {
        let year = caps.get(1).and_then(|m| m.as_str().parse::<u16>().ok());
        let (Ok(month), Ok(day)) = (caps[2].parse::<u8>(), caps[3].parse::<u8>()) else { continue; };
        if chrono::NaiveDate::from_ymd_opt(year.unwrap_or(2000).into(), month.into(), day.into()).is_some() {
            let item = (year, month, day);
            if !exact.contains(&item) { exact.push(item); }
        }
    }
    for caps in EXPLICIT_ZH_PERIOD_RE.captures_iter(query) {
        if let Ok(m) = caps[1].parse::<u8>() {
            if (1..=12).contains(&m) {
                let (lo, hi) = match &caps[2] { "初" | "上旬" => (1, 10), "中" | "中旬" => (11, 20), _ => (21, 31) };
                let item = (m, lo, hi);
                if !periods.contains(&item) { periods.push(item); }
            }
        }
    }
    (exact, periods)
}

fn parse_doc_ymd(date: &str) -> Option<(u16, u8, u8)> {
    (date.len() == 10).then(|| Some((date.get(0..4)?.parse().ok()?, date.get(5..7)?.parse().ok()?, date.get(8..10)?.parse().ok()?))).flatten()
}

fn doc_matches_exact_query_day(date: &str, exact_days: &[(Option<u16>, u8, u8)]) -> bool {
    parse_doc_ymd(date).is_some_and(|(dy, dm, dd)| exact_days.iter().any(|&(qy, qm, qd)| qm == dm && qd == dd && qy.map_or(true, |y| y == dy)))
}

fn doc_date_alignment_bonus(date: &str, exact_days: &[(Option<u16>, u8, u8)], periods: &[(u8, u8, u8)]) -> f64 {
    let Some((dy, dm, dd)) = parse_doc_ymd(date) else { return 0.0; };
    if exact_days.iter().any(|&(qy, qm, qd)| qm == dm && qd == dd && qy.map_or(true, |y| y == dy)) { return 38.0; }
    if periods.iter().any(|&(pm, lo, hi)| pm == dm && (lo..=hi).contains(&dd)) { return 16.0; }
    0.0
}

fn project_mentions(context: &str) -> impl Iterator<Item = String> + '_ {
    HISTORY_PROJECT_RE.captures_iter(context).filter_map(|caps| {
        let name = caps.iter().skip(1).flatten().next()?.as_str().to_lowercase();
        (!matches!(name.as_str(), "the" | "a" | "an" | "this" | "that" | "my" | "our" | "which" | "project"
            | "conversation" | "chat" | "session" | "record" | "previous" | "prior" | "history"
            | "january" | "february" | "march" | "april" | "may" | "june" | "july" | "august"
            | "september" | "october" | "november" | "december")).then_some(name)
    })
}

fn requested_project(context: &str) -> Option<String> { project_mentions(context).next() }

fn historical_projects(con: &Connection, context: &str) -> Vec<String> {
    let mut projects: Vec<_> = project_mentions(context).collect();
    let low = context.to_lowercase();
    if let Ok(mut stmt) = con.prepare("SELECT DISTINCT project FROM docs_meta WHERE project <> ''") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for name in rows.flatten() {
                let n = name.to_lowercase();
                if n.chars().any(char::is_alphabetic) && identifier_position(&low, &n).is_some() && !projects.contains(&n) {
                    projects.push(n);
                }
            }
        }
    }
    projects
}

fn history_query_subject(query: &str, project: &str) -> Option<QueryAnalysis> {
    let clause = HISTORY_PROJECT_RE.captures_iter(query)
        .find(|caps| caps.iter().skip(1).flatten().any(|n| n.as_str().to_lowercase() == project))?.get(0)?;
    let mut subj = query.to_owned();
    subj.replace_range(clause.range(), " ");
    let subj = EXPLICIT_ISO_DATE_RE.replace_all(&subj, " ");
    let subj = EXPLICIT_ZH_MD_RE.replace_all(&subj, " ");
    let res = analyze_query(&subj);
    (!res.content_tokens.is_empty()).then_some(res)
}

fn try_historical_quoted_recall(
    con: &Connection, vault: &Path, query: &str, scope_rel: &str, stats: &RefreshStats,
) -> Option<RecallResult> {
    let caps = HISTORY_QUOTE_RE.captures(query)?;
    let quoted = (1..=5).find_map(|i| caps.get(i).map(|m| m.as_str()))?;
    let m0 = caps.get(0)?;
    let context = format!("{} {}", &query[..m0.start()], &query[m0.end()..]);
    if !HISTORY_CTX_RE.is_match(&context) { return None; }
    let (days, _) = extract_query_date_cues(&context);
    if days.len() != 1 { return None; }
    let projects = historical_projects(con, &context);
    let q_norm = compact_norm(quoted);
    if q_norm.chars().count() < 6 { return None; }

    let mut stmt = con.prepare(
        "SELECT dm.rel, t.hm, dm.tier, dm.status, dm.doc_type, dm.date, dm.title_raw, dm.how, t.project, t.ans_raw, t.ans_line
         FROM turns t JOIN docs_meta dm ON dm.rid = t.rid
         WHERE t.ask_norm = ?1 AND t.is_digest = 0 AND t.is_refusal = 0
           AND dm.doc_type = 'session-excerpt' AND dm.kb_kind = '' AND dm.tier <> 'dead'
         ORDER BY dm.rel ASC, t.turn_idx ASC",
    ).ok()?;
    let rows: Vec<_> = stmt.query_map(params![q_norm], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?,
            r.get::<_, String>(8)?, r.get::<_, String>(9)?, r.get::<_, i64>(10)? as usize))
    }).ok()?.filter_map(Result::ok).filter(|r| {
        doc_matches_exact_query_day(&r.5, &days)
            && (r.8.is_empty() || r.8 == "general" || projects.iter().all(|p| *p == r.8.to_lowercase()))
            && (scope_rel.is_empty() || r.0 == scope_rel || r.0.starts_with(&format!("{scope_rel}/")))
    }).collect();
    if rows.is_empty() {
        return Some(RecallResult { confidence: "none".into(), stats: stats.clone(), history_matches: Some(0), ..Default::default() });
    }
    let (verified, incomplete): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| {
        if !projects.iter().all(|p| *p == r.8.to_lowercase()) { return false; }
        if parse_hm_minutes(&r.1).is_some() { return true; }
        fs::read_to_string(vault.join(&r.0)).ok().is_some_and(|txt| {
            let (meta, _) = split_frontmatter(&txt);
            meta.get("agent").map(String::as_str) != Some("cursor") && meta.get("undated_turns").map(String::as_str) != Some("file-mtime")
        })
    });
    let verified_scope = !verified.is_empty();
    let rows = if verified_scope { verified } else { incomplete };
    let match_count = rows.len();
    let label = if zones::lang(vault) == "en" { "**A**: " } else { "**答**：" };
    let hits = rows.into_iter().take(DEFAULT_LIMIT).enumerate().map(|(idx, r)| RecallHit {
        rel: r.0, identifier: None, tier: r.2, status: r.3, doc_type: r.4, date: r.5, title: r.6, how: r.7,
        score: 100.0, conflict: None, generated_answer: None,
        snippets: vec![SnippetLine {
            line: r.10, end_line: None,
            text: format!("{label}{}", single_line_clean(&r.9, if idx == 0 { RANK1_ANS_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS })),
        }],
    }).collect();
    Some(RecallResult {
        hits, confidence: if verified_scope && match_count == 1 { "high" } else { "low" }.into(),
        margin: if match_count == 1 { 9.9 } else { 1.0 }, strong: 4, query_tokens: tokens(quoted),
        stats: stats.clone(), history_matches: verified_scope.then_some(match_count),
        unseen_note: (!verified_scope).then(|| if zones::lang(vault) == "en" {
            "The question and answer are recorded, but the excerpt does not verify the requested project or date.".into()
        } else { "原问和回答均有记录，但摘录无法证实所问的项目或日期。".into() }),
        ..Default::default()
    })
}

fn identifier_line(vault: &Path, rel: &str, id: &str, preferred: usize) -> Option<SnippetLine> {
    let raw = fs::read_to_string(vault.join(rel)).ok()?;
    let (meta, body) = split_frontmatter(&raw);
    if is_secret_page(&zones::canon(vault, rel), &meta) { return None; }
    let offset = raw.lines().count() - body.lines().count();
    let (line, content, pos) = body.lines().enumerate()
        .filter_map(|(i, s)| {
            let safe = redact(s);
            identifier_position(&safe, id).map(|pos| (offset + i + 1, safe, pos))
        })
        .min_by_key(|(n, _, _)| n.abs_diff(preferred))?;
    let start = content[..pos].char_indices().rev().nth(60).map_or(0, |(n, _)| n);
    Some(SnippetLine { line, end_line: None, text: single_line_clean(&content[start..], COMPACT_SNIPPET_MAX_CHARS.max(id.len() + 90)) })
}

pub fn recall(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, limit: usize,
    lines_budget: usize, refresh_first: bool, gate: bool,
) -> RecallResult {
    recall_with_project(vault, con, query, scope_rel, (limit, DIRECT_FIRST), lines_budget, refresh_first, gate, None)
}

pub fn recall_with_project(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, slots: (usize, usize),
    lines_budget: usize, refresh_first: bool, gate: bool, project_ctx: Option<&RecallProjectCtx>,
) -> RecallResult {
    let (limit, direct_limit) = slots;
    let stats = if refresh_first { index::refresh(vault, con, false).unwrap_or_default() } else { RefreshStats::default() };
    let scope_clean = scope_rel.replace('\\', "/").trim_matches('/').to_string();
    if gate {
        if let Some(hist) = try_historical_quoted_recall(con, vault, query, &scope_clean, &stats) { return hist; }
    }

    let qa = analyze_query(query);
    let parts = separate_identifiers(&qa.cleaned, &qa.upper_identifiers);
    if gate && limit > 0 && !parts.is_empty() {
        let mut combined = RecallResult { stats, confidence: "none".into(), query_tokens: qa.raw_tokens, ..Default::default() };
        for (id, part_q) in parts {
            let part = recall_with_project(vault, con, &part_q, &scope_clean, slots, lines_budget, false, true, project_ctx);
            let mut matched = false;
            for mut k in part.kb {
                if let Some(ln) = identifier_line(vault, &k.rel, &id, 0) {
                    k.identifier = Some(id.clone()); k.snippets = vec![ln];
                    combined.kb.push(k); combined.kb_confidence = Some("low".into()); matched = true; break;
                }
            }
            if let Some(hit) = part.hits.into_iter().filter(|h| h.tier != "dead").find_map(|mut h| {
                let ln = identifier_line(vault, &h.rel, &id, h.snippets.last().map_or(0, |s| s.line))?;
                if lines_budget > 0 { h.snippets.retain(|s| s.line != ln.line); h.snippets.insert(0, ln); }
                h.identifier = Some(id.clone()); Some(h)
            }) {
                combined.hits.push(hit); combined.confidence = "low".into();
            } else if !matched {
                combined.missing_identifiers.push(id);
            }
        }
        return combined;
    }

    if qa.raw_tokens.is_empty() && qa.subwords.is_empty() {
        return RecallResult { confidence: "none".into(), stats, ..Default::default() };
    }

    let explicitly_asks_skeleton = explicitly_asks_project_skeleton(&qa.cleaned);
    let (exact_query_days, query_month_periods) = extract_query_date_cues(query);
    let history_project = if exact_query_days.len() == 1 && HISTORY_CTX_RE.is_match(query) { requested_project(query) } else { None };
    let history_subject = history_project.as_deref().and_then(|p| history_query_subject(query, p));
    let passage_query = history_subject.as_ref().unwrap_or(&qa);

    let n_live_docs: usize = con.query_row("SELECT COUNT(*) FROM docs_meta WHERE tier <> 'dead' AND kb_kind = ''", [], |r| r.get(0)).unwrap_or(1).max(1);
    let mut df_map: HashMap<String, usize> = HashMap::new();
    if let Ok(mut stmt) = con.prepare("SELECT df FROM term_stats WHERE term = ?1") {
        for tok in &passage_query.raw_tokens {
            df_map.insert(tok.clone(), stmt.query_row(params![tok], |r| r.get(0)).unwrap_or(0));
        }
    }
    let mut tok_weights: HashMap<String, f64> = HashMap::new();
    for tok in &passage_query.content_tokens {
        let df = *df_map.get(tok).unwrap_or(&0);
        let idf = ((n_live_docs as f64 + 1.0) / (df as f64 + 1.0)).ln() + 1.0;
        let mut w = if df > 0 && df * 2 > n_live_docs.max(6) { idf * 0.45 } else { idf };
        if is_hiragana_only(tok) { w *= 0.25; }
        tok_weights.insert(tok.clone(), w);
    }
    let total_w = tok_weights.values().sum::<f64>().max(1.0);

    let (exp_dir, sk_dir) = (zones::experience_rel(vault), zones::skills_rel(vault));
    let scope_special = !scope_clean.is_empty() && (scope_clean.starts_with(&exp_dir) || scope_clean.starts_with(&sk_dir));
    let in_scope = |rel: &str| -> bool {
        (scope_special || (!rel.starts_with(&format!("{exp_dir}/")) && !rel.starts_with(&format!("{sk_dir}/"))))
            && (scope_clean.is_empty() || rel == scope_clean || rel.starts_with(&format!("{scope_clean}/")))
    };

    // Stage 1A: Multilingual E5 semantic vector scan
    let q_vec = embed::embed_query(&passage_query.cleaned);
    let has_vectors = q_vec.is_some();
    let mut passage_hits: HashMap<i64, PassageHit> = HashMap::new();
    let mut best_passage_by_rid: HashMap<i64, PassageHit> = HashMap::new();
    let mut doc_sem_max: HashMap<i64, f32> = HashMap::new();
    let mut turn_sem_map: HashMap<(i64, usize), f32> = HashMap::new();
    let mut bg_sem: f32 = 0.0;

    if let Some(ref qv) = q_vec {
        let mut all_sims = Vec::new();
        let mut top_vecs = Vec::new();
        if let Ok(mut stmt) = con.prepare(
            "SELECT e.unit_id, e.rid, e.vec, p.unit_kind, p.turn_idx FROM embeddings e JOIN passages p ON p.passage_id = e.unit_id WHERE e.unit_kind = 'passage'",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)? as usize))
            }) {
                for (pid, rid, blob, uk, tidx) in rows.flatten() {
                    let sim = embed::cosine_i8(qv, &blob);
                    all_sims.push(sim);
                    let entry = doc_sem_max.entry(rid).or_insert(0.0);
                    if sim > *entry { *entry = sim; }
                    if matches!(uk.as_str(), "turn" | "digest") {
                        let te = turn_sem_map.entry((rid, tidx)).or_insert(0.0);
                        if sim > *te { *te = sim; }
                    }
                    if sim >= 0.58 { top_vecs.push((sim, pid, rid)); }
                }
            }
        }
        if all_sims.len() >= 4 {
            all_sims.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            bg_sem = all_sims[all_sims.len() / 2];
        }
        top_vecs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        top_vecs.truncate(80);
        if let Ok(mut p_stmt) = con.prepare("SELECT line_start, line_end, text_raw FROM passages WHERE passage_id = ?1") {
            for (sim, pid, rid) in top_vecs {
                if let Ok((ls, le, tr)) = p_stmt.query_row(params![pid], |r| {
                    Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize, r.get::<_, String>(2)?))
                }) {
                    passage_hits.insert(pid, PassageHit { rid, line_start: ls, line_end: le, text_raw: tr, sem_cos: sim, fts_score: 0.0 });
                }
            }
        }
    }

    // Stage 1B: Lexical + Subword FTS5 Passage, Turn & Document Retrieval
    let tok_pool = if passage_query.content_tokens.is_empty() { &passage_query.raw_tokens } else { &passage_query.content_tokens };
    let mut ranked_toks: Vec<(usize, &String)> = tok_pool.iter().map(|t| (*df_map.get(t).unwrap_or(&0), t)).collect();
    ranked_toks.sort_by_key(|&(df, t)| (if df == 0 { 1 } else { df }, std::cmp::Reverse(t.len())));
    let mut fts_toks: Vec<String> = ranked_toks.into_iter().take(14).map(|x| x.1.clone()).collect();
    for sw in &passage_query.subwords {
        if fts_toks.len() < 32 && !fts_toks.contains(sw) { fts_toks.push(sw.clone()); }
    }

    if let Some(fts_q) = fts_or_query(&fts_toks) {
        if let Ok(mut stmt) = con.prepare(
            "SELECT p.passage_id, p.rid, p.line_start, p.line_end, p.text_raw, -bm25(passages_fts, 3.0, 2.0, 1.2) AS sc
             FROM passages_fts JOIN passages p ON p.passage_id = passages_fts.rowid
             WHERE passages_fts MATCH ?1 AND p.is_refusal = 0 ORDER BY sc DESC LIMIT 90",
        ) {
            if let Ok(rows) = stmt.query_map(params![&fts_q], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)? as usize, r.get::<_, i64>(3)? as usize, r.get::<_, String>(4)?, r.get::<_, f64>(5)?))
            }) {
                for (pid, rid, ls, le, tr, sc) in rows.flatten() {
                    let entry = passage_hits.entry(pid).or_insert_with(|| PassageHit {
                        rid, line_start: ls, line_end: le, text_raw: tr, sem_cos: 0.0, fts_score: 0.0,
                    });
                    entry.fts_score = sc.max(0.0);
                }
            }
        }
    }

    if embed::rerank_enabled() && !passage_hits.is_empty() {
        let mut cands: Vec<(i64, f64)> = passage_hits.iter().map(|(&pid, ph)| {
            (pid, ((ph.sem_cos as f64 - 0.76).max(0.0)) * 300.0 + ph.fts_score)
        }).collect();
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        cands.truncate(16);
        let texts: Vec<String> = cands.iter().filter_map(|(pid, _)| passage_hits.get(pid).map(|p| p.text_raw.clone())).collect();
        if let Some(scores) = embed::rerank_passages(&qa.cleaned, &texts) {
            for (idx, rscore) in scores {
                if let Some((pid, _)) = cands.get(idx) {
                    if let Some(ph) = passage_hits.get_mut(pid) { ph.fts_score += (rscore as f64).max(0.0) * 80.0; }
                }
            }
        }
    }

    let passage_rank = |ph: &PassageHit| ((ph.sem_cos as f64 - 0.76).max(0.0)) * 300.0 + ph.fts_score;
    for ph in passage_hits.into_values() {
        let comb = passage_rank(&ph);
        if best_passage_by_rid.get(&ph.rid).is_none_or(|prev| comb > passage_rank(prev)) {
            best_passage_by_rid.insert(ph.rid, ph);
        }
    }

    let mut best_turn_by_rid: HashMap<i64, TurnMatch> = HashMap::new();
    let mut turn_cand_rows: HashMap<i64, (i64, usize, String, String, String, String, usize, usize, bool, bool, f64)> = HashMap::new();
    if let Some(fts_q) = fts_or_query(&fts_toks.iter().take(14).cloned().collect::<Vec<_>>()) {
        if let Ok(mut stmt) = con.prepare(
            "SELECT t.turn_id, t.rid, t.turn_idx, t.ask_raw, t.ans_raw, t.ask_norm, t.hm, t.ask_line, t.ans_line, t.is_refusal, t.is_digest, -bm25(turns_fts, 6.0, 1.2) AS sc
             FROM turns_fts JOIN turns t ON t.turn_id = turns_fts.rowid WHERE turns_fts MATCH ?1 ORDER BY sc DESC LIMIT 90",
        ) {
            if let Ok(rows) = stmt.query_map(params![fts_q], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)? as usize, r.get::<_, String>(3)?, r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, i64>(7)? as usize, r.get::<_, i64>(8)? as usize, r.get::<_, i64>(9)? != 0, r.get::<_, i64>(10)? != 0, r.get::<_, f64>(11)?))
            }) {
                for r in rows.flatten() { turn_cand_rows.insert(r.0, (r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8, r.9, r.10, r.11)); }
            }
        }
    }
    if qa.norm.chars().count() >= 4 {
        let probe: String = qa.norm.chars().take(20).collect();
        let bound = next_prefix_bound(&probe);
        if let Ok(mut stmt) = con.prepare(
            "SELECT turn_id, rid, turn_idx, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_refusal, is_digest FROM turns WHERE ask_norm = ?1 OR (ask_norm >= ?2 AND ask_norm < ?3) LIMIT 40",
        ) {
            if let Ok(rows) = stmt.query_map(params![qa.norm, probe, bound], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)? as usize, r.get::<_, String>(3)?, r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, i64>(7)? as usize, r.get::<_, i64>(8)? as usize, r.get::<_, i64>(9)? != 0, r.get::<_, i64>(10)? != 0))
            }) {
                for r in rows.flatten() { turn_cand_rows.entry(r.0).or_insert((r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8, r.9, r.10, 20.0)); }
            }
        }
    }
    for (_, (rid, tidx, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_ref, is_dig, fts_sc)) in turn_cand_rows {
        let sem = turn_sem_map.get(&(rid, tidx)).copied().unwrap_or(0.0);
        let cand = score_turn_candidate(tidx, ask_raw, ans_raw, &ask_norm, &hm, ask_line, ans_line, is_ref, is_dig, fts_sc, passage_query, &tok_weights, total_w, sem);
        let replace = best_turn_by_rid.get(&rid).is_none_or(|prev| (prev.is_refusal && !cand.is_refusal) || (!(!prev.is_refusal && cand.is_refusal) && cand.turn_score > prev.turn_score));
        if replace { best_turn_by_rid.insert(rid, cand); }
    }

    let mut doc_base_scores: HashMap<i64, f64> = HashMap::new();
    if let Some(fts_q) = fts_or_query(&fts_toks.iter().take(16).cloned().collect::<Vec<_>>()) {
        if let Ok(mut stmt) = con.prepare("SELECT rowid, -bm25(docs_fts, 5.0, 4.5, 1.0) AS sc FROM docs_fts WHERE docs_fts MATCH ?1 ORDER BY sc DESC LIMIT 90") {
            if let Ok(rows) = stmt.query_map(params![fts_q], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))) {
                for (rid, sc) in rows.flatten() { doc_base_scores.insert(rid, sc.max(0.0)); }
            }
        }
    }
    for (&rid, tm) in &best_turn_by_rid { doc_base_scores.entry(rid).or_insert(tm.turn_score * 0.25); }
    for (&rid, ph) in &best_passage_by_rid {
        let psc = ((ph.sem_cos as f64 - 0.76).max(0.0)) * 220.0 + ph.fts_score * 0.75;
        let e = doc_base_scores.entry(rid).or_insert(0.0);
        if psc > *e { *e = psc; }
    }
    if let Ok(mut rstmt) = con.prepare(
        "SELECT rid, name_norm, title_raw FROM docs_meta WHERE kb_kind = '' AND tier <> 'dead' AND ((doc_type IN ('correction','guardrail') AND status='active') OR tier='rule')",
    ) {
        if let Ok(rows) = rstmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            for (rrid, rname, rtitle) in rows.flatten() {
                if doc_base_scores.contains_key(&rrid) { continue; }
                let tset: HashSet<String> = tokens(&rtitle).into_iter().collect();
                if (!qa.norm.is_empty() && rname.contains(&qa.norm)) || qa.content_tokens.iter().any(|qt| tset.contains(qt)) {
                    doc_base_scores.insert(rrid, 10.0);
                }
            }
        }
    }

    let mut unverified_history = HashSet::new();
    if let Some(project) = &history_project {
        let mut scoped = HashMap::new();
        if let Ok(mut stmt) = con.prepare("SELECT rid, date, project FROM docs_meta WHERE (project = ?1 COLLATE NOCASE OR project IN ('', 'general')) AND doc_type='session-excerpt' AND tier <> 'dead' AND kb_kind=''") {
            if let Ok(rows) = stmt.query_map([project], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                for (rid, day, sp) in rows.flatten() {
                    if doc_matches_exact_query_day(&day, &exact_query_days) {
                        if *project != sp.to_lowercase() { unverified_history.insert(rid); }
                        scoped.insert(rid, doc_base_scores.get(&rid).copied().unwrap_or_default());
                    }
                }
            }
        }
        doc_base_scores = scoped;
    }

    if history_subject.is_some() { best_turn_by_rid.clear(); }
    if let Ok(mut fstmt) = con.prepare("SELECT turn_idx, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_refusal, is_digest FROM turns WHERE rid = ?1") {
        let rids: Vec<i64> = doc_base_scores.keys().copied().collect();
        for rid in rids {
            if let Ok(rows) = fstmt.query_map(params![rid], |r| {
                Ok((r.get::<_, i64>(0)? as usize, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?, r.get::<_, i64>(5)? as usize, r.get::<_, i64>(6)? as usize, r.get::<_, i64>(7)? != 0, r.get::<_, i64>(8)? != 0))
            }) {
                for (tidx, ask_r, ans_r, ask_n, hm, al, ansl, is_ref, is_dig) in rows.flatten() {
                    let sem = turn_sem_map.get(&(rid, tidx)).copied().unwrap_or(0.0);
                    let cand = score_turn_candidate(tidx, ask_r, ans_r, &ask_n, &hm, al, ansl, is_ref, is_dig, 12.0, passage_query, &tok_weights, total_w, sem);
                    let replace = best_turn_by_rid.get(&rid).is_none_or(|prev| (prev.is_refusal && !cand.is_refusal) || (!(!prev.is_refusal && cand.is_refusal) && cand.turn_score > prev.turn_score));
                    if replace { best_turn_by_rid.insert(rid, cand); }
                }
            }
        }
    }

    #[derive(Debug, Clone)]
    struct ScoredDoc {
        rid: i64, rel: String, canon_rel: String, tier: String, status: String, doc_type: String,
        date: String, title: String, how: String, kb_kind: String, kb_signals: String, source_url: String,
        score: f64, idf_cov: f64, strong_count: usize, anchor_hits: usize, sem_cos: f32,
        exact_memory_hit: bool, matched_terms: HashSet<String>,
    }

    let mut lookup_terms: Vec<String> = passage_query.content_tokens.clone();
    for anc in &passage_query.anchors { for at in tokens(anc) { if !lookup_terms.contains(&at) { lookup_terms.push(at); } } }
    for id in &passage_query.upper_identifiers { let l = id.to_lowercase(); if !lookup_terms.contains(&l) { lookup_terms.push(l); } }
    lookup_terms.truncate(120);
    let dterm_sql = if lookup_terms.is_empty() {
        "SELECT term, in_title FROM doc_terms WHERE rid = ?1 AND 0".to_string()
    } else {
        let ph = (0..lookup_terms.len()).map(|i| format!("?{}", i + 2)).collect::<Vec<_>>().join(",");
        format!("SELECT term, in_title FROM doc_terms WHERE rid = ?1 AND term IN ({ph})")
    };

    let mut meta_stmt = con.prepare("SELECT rel, canon_rel, tier, status, doc_type, scope, date, project, project_root, title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undistilled FROM docs_meta WHERE rid = ?1").unwrap();
    let mut dterm_stmt = con.prepare(&dterm_sql).unwrap();
    let mut doc_turns_stmt = con.prepare("SELECT ask_raw, ans_raw, is_refusal FROM turns WHERE rid = ?1 AND is_digest = 0").unwrap();

    let (mut mem_cands, mut kb_cands, mut asked_pages) = (Vec::new(), Vec::new(), Vec::new());
    let (mut anchor_present, mut raw_doc_cache) = (HashSet::new(), HashMap::new());
    let qset_all: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();

    for (&rid, &base_sc) in &doc_base_scores {
        let Ok((rel, canon_rel, tier, status, doc_type, doc_scope, date, project, doc_root, title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undist)) = meta_stmt.query_row(params![rid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?,
                r.get::<_, String>(8)?, r.get::<_, String>(9)?, r.get::<_, String>(10)?, r.get::<_, String>(11)?,
                r.get::<_, String>(12)?, r.get::<_, String>(13)?, r.get::<_, String>(14)?, r.get::<_, i64>(15)? != 0))
        }) else { continue; };
        if !in_scope(&rel) { continue; }
        let mut guardrail_matches_ctx = false;
        if doc_type == "guardrail" && doc_scope == "project" {
            if let Some(ctx) = project_ctx {
                let matched = ctx.matches_doc(&project, &doc_root);
                let explicit = !project.is_empty() && query.to_lowercase().contains(&project.to_lowercase());
                if !matched && !explicit { continue; }
                guardrail_matches_ctx = matched;
            }
        }
        if scope_clean.is_empty() && status == "generated" { continue; }

        if kb_kind.is_empty() && is_undist && doc_type == "session-excerpt"
            && !best_turn_by_rid.get(&rid).is_some_and(|tm| !tm.is_refusal && !tm.is_digest && tm.ans_raw.trim().chars().count() >= 2)
        {
            let (mut saw_q, mut saw_sub) = (false, false);
            if let Ok(rows) = doc_turns_stmt.query_map(params![rid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? != 0))) {
                for (ar, ansr, ir) in rows.flatten() {
                    let ok_ans = !ir && !is_refusal_answer(&ansr);
                    if ok_ans && tokens(&ansr).iter().any(|t| qset_all.contains(t.as_str())) { saw_sub = true; break; }
                    let atoks: HashSet<String> = tokens(&ar).into_iter().collect();
                    let mq = qa.content_tokens.iter().filter(|t| atoks.contains(*t)).count();
                    if mq >= 2 || (mq >= 1 && mq * 2 >= qa.content_tokens.len().max(1)) {
                        if !is_question_text(&ar) || (ok_ans && ansr.trim().chars().count() >= 2) { saw_sub = true; break; }
                        saw_q = true;
                    }
                }
            }
            if saw_q && !saw_sub { asked_pages.push((rel, base_sc)); continue; }
        }

        let mut dmap: HashMap<String, bool> = HashMap::new();
        if kb_kind.is_empty() && tier != "dead" && !lookup_terms.is_empty() {
            let mut ps: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(1 + lookup_terms.len());
            ps.push(&rid);
            for lt in &lookup_terms { ps.push(lt); }
            if let Ok(rows) = dterm_stmt.query_map(rusqlite::params_from_iter(ps), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))) {
                for (t, it) in rows.flatten() { dmap.insert(t, it); }
            }
        } else if !kb_kind.is_empty() || tier == "dead" {
            let raw = raw_doc_cache.entry(rid).or_insert_with(|| fs::read_to_string(vault.join(&rel)).unwrap_or_default());
            for t in tokens(raw) { dmap.entry(t).or_insert(false); }
        }

        let (mut matched_w, mut strong_count, mut title_hits, mut matched_terms) = (0.0, 0usize, 0usize, HashSet::new());
        for (qt, &w) in &tok_weights {
            if let Some(&in_t) = dmap.get(qt) {
                matched_w += w;
                matched_terms.insert(qt.clone());
                if in_t { title_hits += 1; }
                let df = *df_map.get(qt).unwrap_or(&0);
                if !is_hiragana_only(qt) && (in_t || w >= 1.5 || df * 4 <= n_live_docs.max(8)) {
                    strong_count += 1;
                }
            }
        }
        // Per-token subword matching bridges compounds & inflections across scripts and exempts matched tokens from unseen_entities.
        if !passage_query.subwords.is_empty() {
            let sub_src = best_passage_by_rid.get(&rid).map(|p| p.text_raw.as_str()).unwrap_or_else(|| {
                raw_doc_cache.entry(rid).or_insert_with(|| fs::read_to_string(vault.join(&rel)).unwrap_or_default()).as_str()
            });
            let p_subs: HashSet<String> = subword_tokens(sub_src).into_iter().collect();
            for (qt, &w) in &tok_weights {
                if dmap.contains_key(qt) || is_hiragana_only(qt) { continue; }
                let q_subs = subword_tokens(qt);
                if q_subs.is_empty() { continue; }
                let hits = q_subs.iter().filter(|s| p_subs.contains(*s)).count();
                let ok = if qt.is_ascii() {
                    q_subs.len() >= 2 && hits * 3 >= q_subs.len() * 2
                } else {
                    let need = if q_subs.len() <= 2 { 1 } else { 2 };
                    hits >= need
                };
                if ok {
                    matched_terms.insert(qt.clone());
                    matched_w += w * 0.85;
                    strong_count += 1;
                }
            }
        }
        let idf_cov = (matched_w / total_w).clamp(0.0, 1.0);

        let mut anchor_hits = 0usize;
        if !passage_query.anchors.is_empty() {
            let meta_low = format!("{} {}", rel.to_lowercase(), title_raw.to_lowercase());
            let bt_low = best_turn_by_rid.get(&rid).map(|tm| format!("{} {}", tm.ask_raw.to_lowercase(), tm.ans_raw.to_lowercase()));
            let bp_low = best_passage_by_rid.get(&rid).map(|p| p.text_raw.to_lowercase());
            for anc in &passage_query.anchors {
                let al = anc.to_lowercase();
                let atoks = tokens(&al);
                let ok = meta_low.contains(&al)
                    || bt_low.as_ref().is_some_and(|s| s.contains(&al))
                    || bp_low.as_ref().is_some_and(|s| s.contains(&al))
                    || (!atoks.is_empty() && atoks.iter().all(|t| dmap.contains_key(t)));
                if ok { anchor_hits += 1; anchor_present.insert(al); }
            }
        }

        let skel_demote = !explicitly_asks_skeleton && is_project_skeleton_page(&canon_rel, &how);
        let mut tier_mult: f64 = match tier.as_str() {
            "rule" => 1.42,
            "topic" => if title_hits > 0 { 1.55 } else { 1.20 },
            "project" => 1.18,
            "dead" => 0.06,
            _ => 1.0,
        };
        if doc_type == "correction" && status == "active" { tier_mult = tier_mult.max(1.48); }
        if doc_type == "guardrail" && status == "active" { tier_mult = tier_mult.max(if guardrail_matches_ctx { 1.62 } else { 1.55 }); }
        if status == "provisional" || rel.ends_with("纠正候选.md") || rel.ends_with("Correction candidates.md") { tier_mult *= 0.35; }
        if skel_demote { tier_mult *= 0.15; }

        let exact_turn = best_turn_by_rid.get(&rid).is_some_and(|tm| tm.is_exact_ask);
        let sem_cos = doc_sem_max.get(&rid).copied().unwrap_or(0.0);
        let sem_above = (sem_cos as f64 - 0.76).max(0.0);
        let eff_base = if exact_turn && doc_type == "session-excerpt" { 12.0 + base_sc.clamp(0.0, 20.0) * 0.05 } else { base_sc.min(120.0) };
        let mut score = if exact_turn && doc_type == "session-excerpt" {
            eff_base * tier_mult
        } else {
            eff_base * tier_mult * (0.55 + 0.95 * idf_cov) + sem_above * 260.0 * tier_mult
        };
        let mut exact_memory_hit = false;

        if !skel_demote && (doc_type != "session-excerpt" || !exact_turn) {
            if !qa.norm.is_empty() && name_norm.contains(&qa.norm) && qa.norm.chars().count() >= 4 {
                score = score * 1.75 + 35.0; exact_memory_hit = true;
            } else if !name_norm.is_empty() && qa.norm.contains(&name_norm) && name_norm.chars().count() >= 10 {
                score = score * 1.65 + 40.0; exact_memory_hit = true;
            }
        }
        if !skel_demote && ((doc_type == "correction" && status == "active") || tier == "rule") {
            let tnorm = compact_norm(&title_raw);
            let qhit = QUOTED_SUBJECT_RE.captures_iter(&qa.cleaned).filter_map(|c| {
                (1..=5).find_map(|i| c.get(i)).map(|m| compact_norm(m.as_str()))
            }).any(|qn| qn.chars().count() >= 4 && (name_norm.contains(&qn) || tnorm.contains(&qn)));
            if qhit { score += 140.0; exact_memory_hit = true; strong_count = strong_count.max(3); }
        }
        if !project.is_empty() && qa.cleaned.to_lowercase().contains(&project.to_lowercase()) { score += 14.0; }
        if strong_count >= 2 || anchor_hits >= 1 || exact_turn || sem_cos >= 0.79 {
            score += doc_date_alignment_bonus(&date, &exact_query_days, &query_month_periods);
        }
        if let Some(tm) = best_turn_by_rid.get(&rid).filter(|t| !t.is_refusal) {
            if tm.turn_score >= 4.0 { score += tm.turn_score; }
            if tm.is_exact_ask {
                exact_memory_hit = true; strong_count = strong_count.max(3);
                if let Ok(d) = chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    score += (d - chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()).num_days().max(0) as f64 * 6.0;
                }
            }
        }
        score += (anchor_hits as f64) * 26.0;

        let sd = ScoredDoc {
            rid, rel, canon_rel, tier, status, doc_type, date, title: title_raw, how,
            kb_kind: kb_kind.clone(), kb_signals, source_url, score, idf_cov, strong_count,
            anchor_hits, sem_cos, exact_memory_hit, matched_terms,
        };
        if kb_kind.is_empty() { mem_cands.push(sd); } else { kb_cands.push(sd); }
    }

    if !anchor_present.is_empty() {
        for sd in &mut mem_cands {
            if sd.anchor_hits == 0 && !sd.exact_memory_hit && sd.sem_cos < 0.79 { sd.score *= 0.45; }
        }
    }

    let mut missing_identifiers = Vec::new();
    if !qa.upper_identifiers.is_empty() {
        for ident in &qa.upper_identifiers {
            let low = ident.to_lowercase();
            let any_has = mem_cands.iter().any(|sd| {
                (sd.matched_terms.contains(&low) || sd.rel.to_lowercase().contains(&low))
                    && identifier_position(raw_doc_cache.entry(sd.rid).or_insert_with(|| fs::read_to_string(vault.join(&sd.rel)).unwrap_or_default()), ident).is_some()
            });
            if !any_has { missing_identifiers.push(ident.clone()); }
        }
        if missing_identifiers.is_empty() {
            mem_cands.retain(|sd| {
                let txt = raw_doc_cache.entry(sd.rid).or_insert_with(|| fs::read_to_string(vault.join(&sd.rel)).unwrap_or_default());
                qa.upper_identifiers.iter().all(|id| identifier_position(txt, id).is_some())
            });
        } else if gate {
            mem_cands.clear();
        }
    }

    let (mut live_cands, mut dead_cands): (Vec<_>, Vec<_>) = mem_cands.into_iter().partition(|d| d.tier != "dead");

    let mut sup_involved = HashSet::new();
    if let Ok(mut st) = con.prepare(
        "SELECT DISTINCT rel FROM edges WHERE kind='supersedes' UNION SELECT DISTINCT n.rel FROM edges e JOIN names n ON n.key=e.key WHERE e.kind='supersedes'",
    ) {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) { for r in rows.flatten() { sup_involved.insert(r); } }
    }
    if !sup_involved.is_empty() {
        let live_sc: HashMap<String, (f64, f64)> = live_cands.iter().map(|d| (d.rel.clone(), (d.score, d.idf_cov))).collect();
        let mut boost_targets: HashMap<String, f64> = HashMap::new();
        for sd in &mut live_cands {
            if !sup_involved.contains(&sd.rel) { continue; }
            let (_, replaced_by) = associate::supersede_sides(con, vault, &sd.rel);
            if replaced_by.is_empty() { continue; }
            let should_demote = sd.doc_type != "session-excerpt" || replaced_by.iter().any(|rb| {
                live_sc.get(rb).is_some_and(|&(rb_sc, rb_cov)| if sd.exact_memory_hit { rb_cov >= 0.45 && rb_sc >= 18.0 } else { rb_cov >= 0.35 || rb_sc >= sd.score * 0.25 })
            });
            if should_demote {
                for rb in &replaced_by {
                    if live_sc.contains_key(rb) {
                        let e = boost_targets.entry(rb.clone()).or_insert(0.0);
                        *e = e.max(sd.score + 50.0);
                    }
                }
                let keep_hist = sd.doc_type == "session-excerpt" && doc_matches_exact_query_day(&sd.date, &exact_query_days)
                    && replaced_by.iter().any(|rb| !rb.contains(&sd.date));
                if keep_hist { sd.status = "superseded".into(); sd.score *= 0.72; }
                else { sd.tier = "dead".into(); sd.status = "superseded".into(); sd.score *= 0.08; }
            }
        }
        for sd in &mut live_cands {
            if let Some(&min_sc) = boost_targets.get(&sd.rel) {
                if sd.tier != "dead" && sd.score < min_sc { sd.score = min_sc; sd.exact_memory_hit = true; }
            }
        }
    }
    let newly_dead: Vec<_> = live_cands.iter().filter(|d| d.tier == "dead").cloned().collect();
    live_cands.retain(|d| d.tier != "dead");
    if !explicitly_asks_skeleton {
        live_cands.retain(|d| !(is_project_skeleton_page(&d.canon_rel, &d.how) && d.idf_cov < 0.45));
    }
    dead_cands.extend(newly_dead);

    live_cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b.date.cmp(&a.date)).then_with(|| b.rel.cmp(&a.rel)));
    dead_cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    asked_pages.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let top_live_sc = live_cands.first().map_or(0.0, |d| d.score);
    let top_auth = live_cands.first().is_some_and(|d| d.exact_memory_hit || d.tier == "rule" || (d.doc_type == "correction" && d.status == "active"));
    let asked_lead = !top_auth && !asked_pages.is_empty() && asked_pages[0].1 > top_live_sc;
    let asked_list: Vec<String> = asked_pages.into_iter().take(3).map(|x| x.0).collect();

    kb_cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.rel.cmp(&b.rel)));
    let kb_hits: Vec<KbHit> = kb_cands.into_iter().filter(|d| d.score >= 5.0 && (d.strong_count >= 1 || d.idf_cov >= 0.45 || d.sem_cos >= 0.79))
        .take(3).map(|d| KbHit {
            snippets: build_snippets_for_hit(con, vault, d.rid, &d.rel, &d.canon_rel, &d.doc_type, &qa, None, best_passage_by_rid.get(&d.rid), false, 1),
            rel: d.rel, identifier: None, kb: d.kb_kind, tier: d.tier, status: d.status,
            score: (d.score * 1000.0).round() / 1000.0, title: redact(&d.title), source: redact(&d.source_url), signals: d.kb_signals,
        }).collect();
    let kb_confidence = (!kb_hits.is_empty()).then(|| "medium".to_string());

    if live_cands.is_empty() {
        return RecallResult {
            kb: kb_hits, kb_confidence, confidence: "none".into(), query_tokens: qa.raw_tokens,
            stats, asked: asked_list, asked_lead, missing_identifiers, ..Default::default()
        };
    }

    let top = &live_cands[0];
    let second_sc = live_cands.get(1).map_or(0.0, |d| d.score).max(kb_hits.first().map_or(0.0, |k| k.score * 0.6));
    let margin = if second_sc > 0.001 { ((top.score / second_sc) * 100.0).round() / 100.0 } else { 9.9 };
    let scale = ((n_live_docs as f64 / 200.0).ln_1p() / 6.0_f64.ln()).clamp(0.25, 1.0);

    // Stage 3: Calibrated Multilingual Honest Refusal Gate
    let (mut unseen_entities, mut total_distinctive, mut top_missing, mut unseen_cjk, mut matched_cjk) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for tok in &passage_query.content_tokens {
        if is_hiragana_only(tok) || tok.chars().all(|c| c.is_ascii_digit()) { continue; }
        let df = *df_map.get(tok).unwrap_or(&0);
        let is_cjk_bg = is_cjk_bigram(tok);
        let top_hit = top.matched_terms.contains(tok);
        if is_cjk_bg {
            if df == 0 { unseen_cjk += 1; }
            if top_hit { matched_cjk += 1; }
        } else if df == 0 && tok.chars().count() >= 3 && !top_hit {
            unseen_entities += 1;
        }
        let is_rare = (df > 0 && df * 6 <= n_live_docs.max(12)) || (!is_cjk_bg && df == 0);
        if is_rare || tok.is_ascii() {
            total_distinctive += 1;
            if !top_hit { top_missing += 1; }
        }
    }
    let proper_entities = extract_proper_entities(&passage_query.cleaned);
    let mut unseen_proper = 0usize;
    let mut matched_proper_in_top = 0usize;
    if !proper_entities.is_empty() {
        let mut df_stmt = con.prepare("SELECT df FROM term_stats WHERE term = ?1").ok();
        let top_norm = compact_norm(&format!(
            "{} {} {}",
            top.rel,
            top.title,
            raw_doc_cache.entry(top.rid).or_insert_with(|| fs::read_to_string(vault.join(&top.rel)).unwrap_or_default())
        ));
        for pe in &proper_entities {
            let mut df = df_map.get(pe).copied().unwrap_or_else(|| {
                df_stmt.as_mut().and_then(|st| st.query_row(params![pe], |r| r.get(0)).ok()).unwrap_or(0)
            });
            if df == 0 {
                if let Some(stem) = crate::tokenize::english_stem(pe) {
                    df = df_map.get(&stem).copied().unwrap_or_else(|| {
                        df_stmt.as_mut().and_then(|st| st.query_row(params![stem], |r| r.get(0)).ok()).unwrap_or(0)
                    });
                }
            }
            let pe_norm = compact_norm(pe);
            let in_top = top.matched_terms.contains(pe) || (!pe_norm.is_empty() && pe_norm.len() >= 4 && top_norm.contains(&pe_norm));
            if in_top {
                matched_proper_in_top += 1;
            } else if df == 0 {
                unseen_proper += 1;
            }
        }
    }
    let hard_unseen_proper = unseen_proper >= 2
        || (unseen_proper >= 1 && unseen_entities >= 2)
        || (unseen_proper >= 1 && matched_proper_in_top == 0 && top.anchor_hits == 0);

    let sem_strong = has_vectors
        && (top.sem_cos >= 0.845
            || (top.sem_cos >= 0.810 && (top.sem_cos - bg_sem) >= 0.040)
            || (top.sem_cos >= 0.790 && (top.anchor_hits >= 1 || top.strong_count >= 2)));
    let sem_weak = has_vectors && top.sem_cos < 0.805 && (top.sem_cos - bg_sem) < 0.035;
    let mut refuse = false;
    if gate && !top.exact_memory_hit {
        if hard_unseen_proper {
            refuse = true;
        } else if asked_lead && top.idf_cov < 0.55 && margin < 1.35 && !sem_strong {
            refuse = true;
        } else if unseen_cjk >= 2 && matched_cjk == 0 && top.sem_cos < 0.825 && top.strong_count == 0 {
            refuse = true;
        } else if sem_strong && (unseen_entities == 0 || (unseen_entities <= 1 && top.sem_cos >= 0.855)) {
            refuse = false;
        } else if has_vectors && sem_weak && top.strong_count < 2 && top.anchor_hits == 0 {
            refuse = true;
        } else if unseen_entities >= 1 && !sem_strong && (top.strong_count <= 1 || top.idf_cov < 0.28) {
            refuse = true;
        } else {
            if top.strong_count == 0 && passage_query.content_tokens.len() > 1 && !sem_strong { refuse = true; }
            if top.score < 5.5 * scale && !sem_strong { refuse = true; }
            if unseen_entities >= 2 && top.strong_count < unseen_entities && top.idf_cov < 0.36 && top.sem_cos < 0.82 { refuse = true; }
            if !has_vectors
                && top.strong_count < 4
                && !(history_project.is_some() && top.strong_count >= 2 && unseen_entities == 0)
                && total_distinctive >= 3
                && top_missing * 2 > total_distinctive
                && top.idf_cov < 0.44
                && margin < 2.4
            {
                refuse = true;
            }
        }
    }
    if refuse {
        return RecallResult {
            kb: kb_hits, kb_confidence, confidence: "none".into(), margin, strong: top.strong_count,
            query_tokens: qa.raw_tokens, stats, asked: asked_list, asked_lead, missing_identifiers, ..Default::default()
        };
    }

    if live_cands[0].strong_count >= 1 {
        let top_sc = live_cands[0].score;
        let mut idx = 0usize;
        live_cands.retain(|d| {
            let keep = idx == 0
                || d.strong_count > 0
                || d.exact_memory_hit
                || d.anchor_hits > 0
                || d.sem_cos >= 0.79
                || d.score >= top_sc * 0.25;
            idx += 1;
            keep
        });
    }

    let mut top_tuples: Vec<_> = live_cands.iter().take(2).map(|d| (d.rel.clone(), d.tier.clone(), d.status.clone(), d.date.clone(), d.score)).collect();
    let strong_pair = (live_cands[0].strong_count, live_cands.get(1).map_or(0, |d| d.strong_count));
    let conflict_info = associate::resolve_top_conflict(vault, con, &mut top_tuples, strong_pair);
    if conflict_info.as_ref().is_some_and(|ci| ci.reorder) && live_cands.len() >= 2 { live_cands.swap(0, 1); }

    let top_after = &live_cands[0];
    let partial = passage_query.content_tokens.len() > 1 && top_after.strong_count < 2 && !top_after.exact_memory_hit && !sem_strong;
    let confidence = if partial { "low" }
        else if (margin >= 1.5 && matches!(top_after.tier.as_str(), "rule" | "topic")) || top_after.sem_cos >= 0.84 { "high" }
        else if margin >= 1.15 || top_after.exact_memory_hit || sem_strong { "medium" }
        else { "low" };

    let unseen_note = unverified_history.contains(&top_after.rid).then(|| {
        if zones::lang(vault) == "en" { "The top excerpt matches the date but lacks project metadata; verify its project before attributing this answer.".into() }
        else { "首条摘录的日期匹配，但旧记录没有项目字段，引用时请先核对项目归属。".into() }
    });

    // Stage 4: Associative Spread & Complete Evidence Receipt
    let keep_direct = limit.min(direct_limit).min(live_cands.len());
    let mut exclude_rels: HashSet<String> = live_cands.iter().take(keep_direct).map(|d| d.rel.clone()).collect();
    exclude_rels.extend(asked_list.iter().cloned());
    let seeds: Vec<_> = live_cands.iter().take(keep_direct).map(|d| (d.rel.clone(), d.score)).collect();
    let assoc_slots = if history_project.is_none() && !partial && limit > keep_direct { limit - keep_direct } else { 0 };
    let assoc_hits = associate::spread(con, &seeds, &exclude_rels, &scope_clean, assoc_slots);
    exclude_rels.extend(assoc_hits.iter().map(|a| a.rel.clone()));

    let mut chosen_docs: Vec<ScoredDoc> = live_cands.iter().take(keep_direct).cloned().collect();
    let rem = limit.saturating_sub(chosen_docs.len() + assoc_hits.len());
    for d in live_cands.iter().skip(keep_direct) {
        if chosen_docs.len() >= keep_direct + rem { break; }
        if !exclude_rels.contains(&d.rel) { chosen_docs.push(d.clone()); }
    }
    if !dead_cands.is_empty() && chosen_docs.len() < limit { chosen_docs.push(dead_cands[0].clone()); }

    let cards_map = load_answer_cards_map(vault);
    let mut final_hits = Vec::new();
    for (idx, d) in chosen_docs.into_iter().enumerate() {
        let is_rank1 = idx == 0 && d.tier != "dead";
        let snips = build_snippets_for_hit(
            con, vault, d.rid, &d.rel, &d.canon_rel, &d.doc_type, passage_query,
            best_turn_by_rid.get(&d.rid), best_passage_by_rid.get(&d.rid), is_rank1, lines_budget,
        );
        let mut gen_ans = None;
        if !partial && d.tier != "dead" {
            if let Some(cards) = cards_map.get(&d.rel) {
                if let Ok(bytes) = fs::read(vault.join(&d.rel)) {
                    let hashes = page_card_hashes(&bytes);
                    for c in cards {
                        if hashes.contains(&c.sha) {
                            let ctoks: HashSet<String> = tokens(&format!("{} {} {}", c.q, c.alts.join(" "), c.a)).into_iter().collect();
                            if qa.content_tokens.iter().any(|qt| ctoks.contains(qt))
                                || fold_text(&c.alts.join(" ")).contains(&fold_text(&qa.cleaned))
                            {
                                gen_ans = Some(redact(&c.a));
                                break;
                            }
                        }
                    }
                }
            }
        }
        let conf_tag = conflict_info.as_ref().and_then(|ci| if d.rel == ci.newer { Some("newer".into()) } else if d.rel == ci.older { Some("older".into()) } else { None });
        final_hits.push(RecallHit {
            rel: d.rel, identifier: None, tier: d.tier, status: d.status, doc_type: d.doc_type,
            date: d.date, title: d.title, how: d.how, score: (d.score * 1000.0).round() / 1000.0,
            conflict: conf_tag, generated_answer: gen_ans, snippets: snips,
        });
    }

    RecallResult {
        hits: final_hits, assoc: assoc_hits, kb: kb_hits, kb_confidence, conflict: conflict_info,
        confidence: confidence.into(), margin, strong: top_after.strong_count, partial, clipped: false,
        query_tokens: qa.raw_tokens, stats, asked: asked_list, asked_lead, missing_identifiers,
        history_matches: None, unseen_note,
    }
}

pub fn cli_recall(args: &[String]) -> i32 {
    let (mut vault, mut query, mut scope, mut proj_arg) = (None, String::new(), String::new(), String::new());
    let (mut limit, mut lines, mut as_json, mut rebuild, mut stats_only) = (DEFAULT_LIMIT, 1usize, false, false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--query" if i + 1 < args.len() => { query = args[i + 1].clone(); i += 2; }
            "--scope" if i + 1 < args.len() => { scope = args[i + 1].clone(); i += 2; }
            "--project" | "--cwd" if i + 1 < args.len() => { proj_arg = args[i + 1].clone(); i += 2; }
            "--limit" if i + 1 < args.len() => { limit = args[i + 1].parse().unwrap_or(DEFAULT_LIMIT); i += 2; }
            "--lines" if i + 1 < args.len() => { lines = args[i + 1].parse().unwrap_or(1); i += 2; }
            "--json" => { as_json = true; i += 1; }
            "--rebuild" => { rebuild = true; i += 1; }
            "--stats" => { stats_only = true; i += 1; }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault"); return 2;
    };
    if !v.is_dir() { eprintln!("memory folder not found: {}", v.display()); return 1; }
    let Ok(mut con) = index::connect(&index::cache_path(&v)) else { eprintln!("failed to open index db"); return 1; };
    if stats_only || query.trim().is_empty() {
        return match index::refresh(&v, &mut con, rebuild) {
            Ok(st) => { println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default()); 0 }
            Err(e) => { eprintln!("{e}"); 1 }
        };
    }
    if rebuild { let _ = index::refresh(&v, &mut con, true); }
    let proj_ctx = RecallProjectCtx::from_arg(&proj_arg);
    let res = recall_with_project(&v, &mut con, &query, &scope, (limit, DIRECT_FIRST), lines, true, true, proj_ctx.as_ref());
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
    } else {
        println!("confidence: {}", res.confidence);
        for h in &res.hits {
            println!("- {} tier={} score={}", h.rel, h.tier, h.score);
            if !h.how.is_empty() { println!("  how: {}", h.how); }
            for sn in &h.snippets { println!("  L{}: {}", sn.line, sn.text); }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_vault(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("lmemory_test_{name}_{nanos}"));
        fs::create_dir_all(dir.join("02 经验与方法")).unwrap();
        fs::create_dir_all(dir.join("90 系统文件/自动化")).unwrap();
        dir
    }

    #[test]
    fn historical_project_and_year_survive_adjacent_chinese() {
        for ctx in ["我在2025-12-02问过", "在2025年12月2日 的历史对话"] {
            let (days, _) = extract_query_date_cues(ctx);
            assert!(doc_matches_exact_query_day("2025-12-02", &days));
            assert!(!doc_matches_exact_query_day("2026-12-02", &days));
        }
        assert_eq!(requested_project("我在 PlanOps 项目问过").as_deref(), Some("planops"));
        assert_eq!(requested_project("On 2026-12-02 in PlanOps I asked").as_deref(), Some("planops"));
    }

    #[test]
    fn separate_identifier_evidence_keeps_its_source_kind() {
        let vault = make_temp_vault("identifier_evidence");
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        fs::create_dir_all(vault.join("Clippings")).unwrap();
        fs::copy(docs.join("INSTALL.zh.md"), vault.join("Clippings/INSTALL.zh.md")).unwrap();
        fs::copy(docs.join("SKILLS.md"), vault.join("SKILLS.md")).unwrap();
        let mut con = index::connect(Path::new(":memory:")).unwrap();
        let result = recall(&vault, &mut con, "HERMES_HOME和WITHDRAW_DAYS分别出现在哪条记录？", "", 1, 1, true, true);
        assert!(result.missing_identifiers.is_empty());
        assert_eq!(result.hits[0].identifier.as_deref(), Some("WITHDRAW_DAYS"));
        assert_eq!(result.kb[0].identifier.as_deref(), Some("HERMES_HOME"));
        fs::remove_dir_all(vault).unwrap();
    }

    #[test]
    fn intra_session_override_and_multilingual_passage_line() {
        let vault = make_temp_vault("override_and_passage");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::write(
            vault.join("02 经验与方法/rules.md"),
            "---\ntitle: Rules\nstatus: active\n---\n# Rules\n\n- Japanese: 接続プール上限は50\n- Bengali: প্রোডাকশন সার্ভারে রেট লিমিট চালু রাখতে হবে\n",
        ).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-01｜订单超时（s1）.md"),
            "---\ntitle: \"订单超时\"\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-12-01\nturns: 2\n---\n\n## 摘录\n\n- **问**（10:00）：订单超时取消怎么定？\n  **答**：先设为 30 分钟。\n\n- **问**（10:15）：不对，改成 15 分钟，换成 Redis 延迟队列。\n  **答**：已改为 15 分钟，使用 Redis ZSET 延迟队列。\n",
        ).unwrap();
        let mut con = index::connect(&vault.join(".t.sqlite")).unwrap();
        let r_bn = recall(&vault, &mut con, "প্রোডাকশন সার্ভারে রেট লিমিট", "", 3, 1, true, true);
        assert!(!r_bn.hits.is_empty());
        assert_eq!(r_bn.hits[0].snippets[0].line, 8);
        assert!(r_bn.hits[0].snippets[0].text.contains("Bengali"));

        let r_ov = recall(&vault, &mut con, "订单超时取消怎么定", "", 3, 1, false, true);
        assert!(!r_ov.hits.is_empty());
        let joined: String = r_ov.hits[0].snippets.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("15 分钟") && joined.contains("Redis"), "got: {joined}");
        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn explicit_date_keeps_superseded_session_in_compact_top3_behind_correction() {
        let vault = make_temp_vault("supersede_hist_day");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        let target_rel = "05 时间日志/会话摘录/2026-11-28｜ZeroGrok双Bot侧栏核对（7a1294de）.md";
        let target_stem = "05 时间日志/会话摘录/2026-11-28｜ZeroGrok双Bot侧栏核对（7a1294de）";
        fs::write(vault.join(target_rel), "---\ntitle: \"ZeroGrok双Bot侧栏核对\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-11-28\nturns: 2\n---\n\n# ZeroGrok双Bot侧栏核对\n\n- **问**（22:01）：重装 ZeroGrok 并重启 MCP 服务，核对 styles.css 美化。\n  **答**：validate 零告警通过。\n").unwrap();
        fs::write(vault.join("05 时间日志/会话摘录/2026-11-29｜纠正｜ZeroGrok当前运行面板.md"),
                  format!("---\ntitle: \"纠正：ZeroGrok当前运行面板\"\ntype: correction\nstatus: active\ndate: 2026-11-29\nsupersedes: \"[[{target_stem}]]\"\n---\n\n- 现在：ZeroGrok 面板改为按项目切换统计卡片。\n")).unwrap();
        let mut con = index::connect(&vault.join(".ts.sqlite")).unwrap();
        let res = recall(&vault, &mut con, "2026-11-28 重装 ZeroGrok 插件并重启 MCP 服务，styles.css validate", "", DIRECT_FIRST, 1, true, true);
        assert!(res.hits.len() >= 2);
        assert!(res.hits[0].rel.contains("2026-11-29｜纠正"));
        assert!(res.hits.iter().take(DIRECT_FIRST).any(|h| h.rel == target_rel));
        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn project_route_demotes_skeleton_and_widens_to_real_project_rules() {
        let vault = make_temp_vault("project_skeleton_widen");
        fs::create_dir_all(vault.join("01 项目/示例项目")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/planops")).unwrap();
        fs::write(
            vault.join("01 项目/项目.md"),
            "---\ntitle: 项目\nstatus: active\n---\n\n# 项目\n\n正在做的事放这里。把示例项目换成你自己的。\n\n- [[01 项目/示例项目/示例项目]]\n",
        ).unwrap();
        fs::write(
            vault.join("01 项目/示例项目/示例项目.md"),
            "---\ntitle: 示例项目\nstatus: active\n---\n\n# 示例项目\n\n虚构的项目，只用来演示路由，不是真实业务。\n",
        ).unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/planops/2026-12-10｜E2E验收规范.md"),
            "---\ntitle: \"防错规则：PlanOps 运营策略额外要求页面 E2E 验收必须带时间戳绕过旧静态资源缓存\"\ntype: guardrail\nscope: project\nproject: \"planops\"\nproject_root: \"/Users/dev/repos/planops\"\nstatus: active\n---\n\n# 防错规则\n\n- 正确规则：修改 PlanOps 运营策略额外要求页面后，E2E 验收须校验新增章节不带「客户指定」标签并清理旧构建缓存。\n",
        ).unwrap();

        let mut con = index::connect(&vault.join(".tskel.sqlite")).unwrap();
        let ctx = RecallProjectCtx { project_root: "/Users/dev/repos/planops".into(), project_name: "planops".into() };
        let res_p = crate::route::execute_route_with_project(
            &vault, &mut con, "project",
            "请确认 planops 项目在修改运营策略额外要求页面后的 E2E 验收注意事项与关键验证点。",
            true, true, Some(&ctx),
        ).unwrap();
        assert!(!res_p.contains("01 项目/项目.md") && !res_p.contains("01 项目/示例项目/示例项目.md"), "skeleton page leaked into project route:\n{res_p}");
        assert!(res_p.contains("E2E验收规范") || res_p.contains("planops"), "must widen to real planops rule:\n{res_p}");

        // Explicit queries about the sample project / projects folder must still return those pages
        let res_sample = recall(&vault, &mut con, "示例项目是做什么的", "", 3, 1, false, true);
        assert!(res_sample.hits.iter().any(|h| h.rel == "01 项目/示例项目/示例项目.md"), "got: {:?}", res_sample.hits);
        let res_folder = recall(&vault, &mut con, "正在做的事", "", 3, 1, false, true);
        assert!(res_folder.hits.iter().any(|h| h.rel == "01 项目/项目.md"), "got: {:?}", res_folder.hits);

        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn unseen_proper_nouns_force_honest_refusal_without_breaking_cross_lingual() {
        let vault = make_temp_vault("proper_refusal_gate");
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/通用")).unwrap();
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/通用/2026-12-10｜通用集群配置规范.md"),
            "---\ntitle: \"防错规则：共享集群接入新服务配置规范\"\ntype: guardrail\nscope: global\nstatus: active\n---\n\n# 防错规则\n\n- 共享集群接入配置规范要求先核对账号权限与连接状态，并在界面 click button 后检查 links。\n",
        ).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-10｜备份恢复规范（s9）.md"),
            "---\ntitle: \"数据库备份与恢复规范\"\ntype: session-excerpt\nstatus: imported\ndate: 2026-12-10\nhow: \"每天凌晨执行 database backup 全量备份与校验\"\n---\n\n- **问**（10:00）：database backup 备份规范是什么？\n  **答**：每天凌晨执行 database backup 全量备份并校验。\n",
        ).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-12-10｜AWS集群基础记录（s10）.md"),
            "---\ntitle: \"集群迁移与账号核对记录\"\ntype: session-excerpt\nstatus: imported\ndate: 2026-12-10\nhow: \"记录项目集群迁入 AWS 的基础账号校验与升级前检查\"\n---\n\n- **问**（11:00）：AWS 基础集群迁移规范是什么？\n  **答**：AWS 集群迁移前先核对账号与权限，记录现有窗口说明。\n",
        ).unwrap();

        let mut con = index::connect(&vault.join(".tprop.sqlite")).unwrap();
        // Out-of-vault proper nouns with high-frequency Chinese & ASCII distractor tokens ("click", "links", "集群", "配置", "规范") MUST refuse!
        // Including partial-overlap where "AWS" exists elsewhere in vault but top hit does not cover AWS/EKS/eksctl (R18 regression).
        for q in [
            "查找此前项目中关于 AWS EKS eksctl 集群 Terraform 状态锁规范的约定。",
            "确认当前项目对 AWS EKS eksctl 集群的升级窗口规范。",
            "核实跨项目用 Pulumi 管理 ClickHouse 集群副本和 ZooKeeper 节点配置定过什么规范。",
            "请找此前使用 Apache Flink + Debezium CDC 同步的配置记录，确认 Checkpoint 间隔和反压参数的具体设置。",
        ] {
            let r = recall(&vault, &mut con, q, "", 3, 1, true, true);
            assert_eq!(r.confidence, "none", "expected honest refusal for out-of-vault query {q:?}, got hits={:?}", r.hits);
        }

        // Positive query matching a seen proper noun in top hit ("AWS") + one single unseen proper noun ("K8s") must NOT falsely refuse
        let r_aws_pos = recall(&vault, &mut con, "AWS 集群迁移 K8s 规范", "", 3, 1, true, true);
        assert_ne!(r_aws_pos.confidence, "none", "query grounded by seen proper noun in top hit should not refuse");

        // Cross-lingual generic English lowercase query & sentence-initial capitals (including quotes/brackets) & months MUST NOT extract proper entities or be falsely refused
        for non_proper in [
            "database backup",
            "数据库 备份 backup 恢复 规范",
            "How do we run backups? Please confirm in December.",
            "\"Please confirm backups.\"",
            "He said: \"Verify the backup.\"",
            "How do we run backups? \"Please confirm.\"",
            "(Check the backup policy.)",
            "「Database backup」",
            "He said \"Done.\" Please check.",
            "(\"Aside.\") Confirm later.",
        ] {
            assert!(extract_proper_entities(non_proper).is_empty(), "unexpected proper entities for {non_proper:?}: {:?}", extract_proper_entities(non_proper));
        }
        assert_eq!(extract_proper_entities("使用「Terraform」管理集群"), vec!["terraform"]);
        assert_eq!(extract_proper_entities("I use \"Pulumi\" for infra."), vec!["pulumi"]);
        let r_en = recall(&vault, &mut con, "database backup", "", 3, 1, false, true);
        assert_ne!(r_en.confidence, "none", "generic lowercase cross-lingual query must not be refused");
        let r_mix = recall(&vault, &mut con, "数据库 备份 backup 恢复 规范", "", 3, 1, false, true);
        assert_ne!(r_mix.confidence, "none", "Chinese query with generic lowercase English word must not be falsely refused");
        let r_quote_pos = recall(&vault, &mut con, "\"Please confirm database backup.\"", "", 3, 1, false, true);
        assert_ne!(r_quote_pos.confidence, "none", "quoted sentence-start query must not refuse");
        let r_cjk_quote_pos = recall(&vault, &mut con, "「Database backup」规范", "", 3, 1, false, true);
        assert_ne!(r_cjk_quote_pos.confidence, "none", "CJK-quoted sentence-start query must not refuse");

        let _ = fs::remove_dir_all(&vault);
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*HISTORY_QUOTE_RE, &*HISTORY_CTX_RE, &*HISTORY_PROJECT_RE, &*EXPLICIT_ISO_DATE_RE, &*EXPLICIT_ZH_MD_RE, &*EXPLICIT_ZH_PERIOD_RE, &*QUOTED_SUBJECT_RE, &*PROPER_ASCII_WORD_RE, &*EXPLICIT_TURN_OVERRIDE_RE] {
        let _ = re.as_str();
    }
}
