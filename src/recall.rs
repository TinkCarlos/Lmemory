pub(crate) mod project;
use crate::associate::{self, AssocHit, ConflictInfo};
use crate::config::expand_tilde;
use crate::embed;
use crate::index::{self, load_answer_cards_map, page_card_hashes, RefreshStats};
use crate::markdown::{evidence_key, extract_how, in_force, is_question_text, is_refusal_answer, page_scope, split_frontmatter, tier_of};
use crate::redact::{is_secret_page, redact, strip_transport};
use crate::tokenize::{
    analyze_query, char_bigrams, compact_norm, dice_similarity, fold_text, identifier_position,
    is_cjk_bigram, is_hiragana_only, separate_identifiers, subword_tokens, tokens, QueryAnalysis,
};
use crate::zones;
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::rc::Rc;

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
static PRIOR_ANSWER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)当时|那时|原话|最初|原先|怎么答|(?:旧|原来的|以前的|之前的)(?:规则|决定|约定|要求)|(?:上次|之前|曾经|以前|昨天|昨晚)[^。！？\n]*(?:怎么|如何)回答|说过什么|\b(?:originally|at the time|previously asked|(?:previous|last|earlier|old) (?:chat|conversation|rule|policy|decision)|what did .{1,24} say)\b").unwrap()
});
static CURRENT_DECISION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)现在|目前|最新|现行|仍然|还要|如今|\b(?:current(?:ly)?|now|latest|still|today)\b").unwrap()
});
fn wants_prior_answer(query: &str) -> bool {
    PRIOR_ANSWER_RE.is_match(query) && !CURRENT_DECISION_RE.is_match(query)
}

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
const STRONG_SEMANTIC:f32=0.845;
static PROPER_ASCII_WORD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9_]{2,}").unwrap());
static EXPLICIT_TURN_OVERRIDE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:\boverride\b|\binstead\s+of\b|\b(?:change|switch|replace)\b.{1,36}\b(?:to|with)\b|改成|改为|改用|换成|换用|不再用|不要再.{0,12}(?:改|用)|^(?:不对|不行|错了)[，,！!\s]+|不对[，,！!\s]*(?:改成|改为|改用|换成|用)|→|->)").unwrap()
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
    let dialogue = embed::dialogue_enabled();
    for m in PROPER_ASCII_WORD_RE.find_iter(cleaned) {
        let raw = m.as_str();
        // ASCII fragments inside accented words are not distinct technology names.
        if dialogue && cleaned[..m.start()].chars().next_back().into_iter()
            .chain(cleaned[m.end()..].chars().next()).any(|c| matches!(c, '\u{00c0}'..='\u{024f}') && c.is_alphabetic()) {
            continue;
        }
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
                            | '（' | '）' | '【' | '】' | '《' | '》' | '¿' | '¡'
                    ) || (dialogue && matches!(c, '«' | '»' | '>'))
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
pub struct RefusalReason {
    pub gate_code: &'static str,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ScoreBreakdown {
    pub lexical_fts: f64,
    pub turn_score: f64,
    pub sem_cos: f32,
    pub bg_sem: f32,
    pub sem_boost: f64,
    pub subword_bonus: f64,
    pub rerank_delta: f64,
    pub tier_mult: f64,
    pub date_bonus: f64,
    pub project_bonus: f64,
    pub anchor_adj: f64,
    pub supersede_mult: f64,
    pub guardrail_fast_lane: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_match: Option<&'static str>,
    pub stale_revalidated: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RuleTrace {
    checked: usize,
    valid: usize,
    filtered: HashMap<&'static str, usize>,
    matches: Vec<(String, &'static str)>,
}

impl RuleTrace {
    pub(crate) fn explain(&self, hits: &[RecallHit], locked: bool, strict: bool) -> serde_json::Value {
        let candidates = self.matches.iter().enumerate().map(|(n, (rel, channel))| {
            let rank = hits.iter().position(|h| h.rel == *rel).map(|i| i + 1);
            let output = if locked { "alias_lock" } else if strict { "strict" } else if rank.is_some() { "selected" }
                else if *channel == "rephrased" {
                    ["exact_evidence", "ambiguous", "missing_evidence", "preserve_evidence"].into_iter()
                        .find(|s| self.filtered.contains_key(s)).unwrap_or("output_limit")
                } else { "output_limit" };
            serde_json::json!({ "rel": rel, "channel": channel, "candidate_rank": n+1, "rank": rank, "output": output })
        }).collect::<Vec<_>>();
        serde_json::json!({ "checked": self.checked, "valid": self.valid, "filtered": self.filtered, "matches": candidates })
    }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score_breakdown: Option<ScoreBreakdown>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) supplemental_rule: Option<RecallHit>,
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
    #[serde(skip)]
    pub(crate) whole_question: bool,
    #[serde(skip)]
    pub(crate) project_report: Option<(String, usize)>,
    #[serde(skip)]
    pub(crate) focus: Option<project::Focus>,
    // Independent of the top hit. An off-project result can itself rank first.
    #[serde(skip)]
    pub(crate) other_project_logs: Option<HashSet<String>>,
    #[serde(skip)]
    pub(crate) deferred_link: bool,
    #[serde(skip)]
    pub(crate) recheck_cards: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unseen_note: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refusal_reasons: Vec<RefusalReason>,
    #[serde(skip)]
    pub(crate) stale_index_detected: bool,
    #[serde(skip)]
    pub(crate) project_context_unknown_excluded: usize,
    #[serde(skip)]
    pub(crate) rule_trace: RuleTrace,
    #[serde(skip)]
    pub(crate) relations: associate::Relations,
}

impl RecallResult {
    // Keep the caller's original direct and associated slots intact. Receipt
    // views lead with the extra rule, while raw recall preserves its limit.
    pub(crate) fn present_rule_supplement(&mut self) -> bool {
        if let Some(rule) = self.supplemental_rule.take() {
            self.hits.insert(0,rule);
            self.confidence = "low".into();
            self.whole_question = false;
            true
        } else { false }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RecallProjectCtx {
    pub project_root: String,
    pub project_name: String,
    pub(crate) history: Vec<String>,
    pub(crate) context_day: Option<String>,
    pub(crate) topic: Vec<String>,
    pub(crate) adjacent: Option<project::Prior>,
}

impl RecallProjectCtx {
    pub fn from_arg(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.is_empty() { return None; }
        if t.contains('/') || t.contains('\\') || t.starts_with('~') {
            let root = crate::config::project_root(t);
            if crate::config::is_container_parent_dir(Path::new(&root)) || Path::new(&root).file_name().is_none() {
                // An explicitly invalid scope must not become an unrestricted lookup.
                return Some(Self::default());
            }
            let name = Path::new(&root).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
            Some(Self { project_root: root, project_name: name, ..Default::default() })
        } else {
            if crate::config::is_container_dir_name(t) || matches!(t, "." | "..") {
                return Some(Self::default());
            }
            Some(Self { project_root: String::new(), project_name: t.to_string(), ..Default::default() })
        }
    }
    // Only a local Git checkout is an implicit project. An HTTP server's cwd is not its client's.
    pub(crate) fn local(raw: &str) -> Option<Self> {
        if !raw.trim().is_empty() { return Self::from_arg(raw); }
        let ctx = Self::from_arg(std::env::current_dir().ok()?.to_str()?)?;
        (!ctx.project_root.is_empty() && Path::new(&ctx.project_root).join(".git").exists()).then_some(ctx)
    }

    pub(crate) fn matches_rule(&self, name: &str, root: &str) -> bool {
        (root.is_empty() || !self.project_root.is_empty()) && self.matches_doc(name, root)
    }

    pub fn matches_doc(&self, doc_project: &str, doc_project_root: &str) -> bool {
        if !self.project_root.is_empty() && !doc_project_root.is_empty() {
            return doc_project_root == self.project_root
                || (cfg!(windows) && doc_project_root.eq_ignore_ascii_case(&self.project_root));
        }
        !self.project_name.is_empty() && !doc_project.is_empty() && doc_project.eq_ignore_ascii_case(&self.project_name)
    }
}

#[derive(Debug, Clone)]
struct TurnMatch {
    turn_idx: usize,
    minute: Option<u32>,
    ask_raw: String,
    ans_raw: String,
    ask_line: usize,
    ans_line: usize,
    is_refusal: bool,
    is_digest: bool,
    is_exact_ask: bool,
    aligned_question: bool,
    project_question: bool,
    turn_score: f64,
}

#[derive(Debug, Clone)]
struct PassageHit {
    rid: i64,
    pid: i64,
    turn: Option<usize>,
    window: bool,
    fusion: f64,
    line_start: usize,
    line_end: usize,
    text_raw: String,
    sem_cos: f32,
    fts_score: f64,
}

fn passage_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PassageHit> {
    let kind: String = r.get(5)?;
    Ok(PassageHit {
        pid: r.get(0)?, rid: r.get(1)?, line_start: r.get(2)?, line_end: r.get(3)?, text_raw: r.get(4)?,
        turn: matches!(kind.as_str(), "turn" | "digest" | "answer").then_some(r.get(6)?),
        window: kind == "answer", sem_cos: 0.0, fts_score: 0.0, fusion: 0.0,
    })
}

#[derive(Default)]
struct QuestionMatches {
    ranks: HashMap<(i64, usize), usize>,
    isolated: bool,
    aligned: Option<(i64, usize)>,
    repeated: bool,
    link: Option<TurnLink>,
}

struct TurnLink {
    key: (i64, usize),
    previous: Vec<usize>,
}

fn different_scripts(a: &str, b: &str) -> bool {
    let share = |text: &str| {
        let letters = text.chars().filter(|c| c.is_alphabetic()).count().max(1);
        text.chars().filter(|&c| crate::tokenize::is_cjk(c)).count() as f32 / letters as f32
    };
    (share(a) - share(b)).abs() > 0.18
}

// When one turn adds an extra numbered constraint or command, the shared prefix is not decisive.
fn distinguishing_turn(question: &str, asks: &[String]) -> Option<usize> {
    if asks.len() != 2 { return None; }
    let (a,b) = if asks[0].len() <= asks[1].len() { (0,1) } else { (1,0) };
    let shorter = compact_norm(&asks[a]);
    let mut longer = compact_norm(&asks[b]).chars().collect::<Vec<_>>().into_iter();
    if shorter.chars().count() < 8 || !shorter.chars().all(|c| longer.any(|x| x == c)) { return None; }
    static DETAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"/[A-Za-z][A-Za-z0-9._-]+|[0-9]+").unwrap());
    let details = |s: &str| DETAIL.find_iter(s).map(|m| m.as_str().to_lowercase()).collect::<HashSet<_>>();
    let (q, left, right) = (details(question), details(&asks[a]), details(&asks[b]));
    if left == right || !left.is_subset(&right) { return None; }
    if q == left { Some(a) } else if q == right { Some(b) } else { None }
}

// Same-session ties: compare the questions, not the most keyword-rich answer on that page.
fn resolve_turn_tie(con: &Connection, question: &str, rid: i64, turns: &[usize]) -> Option<usize> {
    let mut stmt = con.prepare_cached("SELECT ask_raw FROM turns WHERE rid=?1 AND turn_idx=?2
        AND is_refusal=0 AND is_digest=0").ok()?;
    let mut asks = Vec::new();
    for turn in turns {
        let ask: String = stmt.query_row(params![rid,turn], |r| r.get(0)).ok()?;
        let human = strip_transport(&ask);
        if !different_scripts(&human, question) || crate::redact::is_automated_prompt(human.trim()) { return None; }
        asks.push(human.trim().to_owned());
    }
    if embed::dialogue_enabled() {
        if let Some(index) = distinguishing_turn(question, &asks) { return turns.get(index).copied(); }
        if question.chars().count() > 320 { return None; }
    }
    let asks: Vec<String> = asks.iter().map(|s| s.chars().take(192).collect()).collect();
    if asks.iter().collect::<HashSet<_>>().len() != asks.len() { return None; }
    let scores = embed::rerank_passages(question, &asks)?;
    let &(winner, best) = scores.first()?;
    if best < 0.0 || best - scores.get(1)?.1 < std::f32::consts::LN_10 { return None; }
    turns.get(winner).copied()
}

// A previous user utterance can break a semantic tie, but never supply a new candidate.
fn adjacent_followup(con: &Connection, ctx: &RecallProjectCtx, scores: &[(f32,(i64,usize))]) -> Option<TurnLink> {
    if ctx.history.is_empty() { return None; }
    let mut stmt = con.prepare_cached("SELECT p.ask_raw,d.project,d.project_root,d.date,p.ans_line
        FROM turns p JOIN docs_meta d USING(rid)
        WHERE p.rid=?1 AND p.turn_idx=?2 AND p.is_refusal=0 AND p.is_digest=0 AND p.ans_raw<>''
          AND d.tier<>'dead' AND d.status<>'superseded' AND d.kb_kind=''").ok()?;
    let mut found = None;
    let mut best = 0;
    // A translated ellipsis can have many near-duplicates. Never resolve a partial tie.
    let tied = scores.iter().take_while(|(score, _)| *score >= 0.62 && scores[0].0 - score <= 0.08);
    for (rank, &(_, (rid, turn))) in tied.enumerate() {
        if rank == 32 { return None; }
        let mut previous = Vec::new();
        for (idx, hash) in (0..turn).rev().zip(&ctx.history) {
            let Ok((raw,name,root,date,line)) = stmt.query_row(params![rid,idx], |row| Ok((
                row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,usize>(4)?,
            ))) else { break; };
            let ask = strip_transport(&raw);
            if !ctx.matches_doc(&name,&root) || (!ctx.project_root.is_empty() && !ctx.project_root.eq_ignore_ascii_case(&root))
                || ctx.context_day.as_ref().is_some_and(|day| day != &date)
                || crate::redact::is_automated_prompt(ask.trim()) || crate::config::sha256_hex(ask.trim().as_bytes()) != *hash {
                break;
            }
            previous.push(line);
        }
        if previous.len() > best {
            best = previous.len();
            found = Some(TurnLink { key: (rid,turn), previous });
        } else if previous.len() == best {
            found = None;
        }
    }
    found
}

// Exact duplicates bypass question vectors. Use the same continuity test.
fn continued_exact(con: &Connection, ctx: &RecallProjectCtx, norm: &str, question:&str) -> Option<TurnLink> {
    // Scope *before* the tie budget. Repeated short phrases in other projects
    // must not consume all slots and obscure a uniquely matched prior turn.
    if ctx.project_root.is_empty() && ctx.project_name.is_empty() { return None; }
    let mut stmt = con.prepare_cached("SELECT t.rid,t.turn_idx,t.ask_raw FROM turns t JOIN docs_meta d USING(rid)
        WHERE t.ask_norm=?1 AND t.is_digest=0 AND t.is_refusal=0 AND d.doc_type='session-excerpt'
        AND d.tier<>'dead' AND d.status<>'superseded' AND d.kb_kind='' AND t.turn_idx>0
        AND ((?2<>'' AND (d.project_root=?2 OR (?4 AND d.project_root=?2 COLLATE NOCASE)))
             OR (?2='' AND d.project=?3 COLLATE NOCASE))
        AND (?5 IS NULL OR d.date=?5) LIMIT 33").ok()?;
    let rows = stmt.query_map(params![norm,ctx.project_root,ctx.project_name,cfg!(windows),ctx.context_day],
        |row| Ok((row.get::<_,i64>(0)?,row.get::<_,usize>(1)?,row.get::<_,String>(2)?))).ok()?
        .collect::<rusqlite::Result<Vec<_>>>().ok()?;
    if rows.len() > 32 { return None; }
    let key=evidence_key(question);
    let matches:Vec<_>=rows.into_iter().filter(|(_,_,q)| evidence_key(q)==key)
        .map(|(rid,turn,_)|(1.0,(rid,turn))).collect();
    adjacent_followup(con,ctx,&matches)
}

fn similar_questions(con: &Connection, question: &str, project: Option<&RecallProjectCtx>, blocked: &HashSet<i64>) -> QuestionMatches {
    let mut primary = question_view(con, question, project, true, blocked);
    if !embed::dialogue_enabled() || primary.isolated || primary.ranks.is_empty() || question.chars().count() > 96
        || question.contains(crate::tokenize::is_cjk) || question.chars().any(|c| c.is_ascii_digit())
        || !extract_proper_entities(question).is_empty() || primary.link.is_some()
        || (primary.aligned.is_some() && question.split_whitespace().count() > 5) {
        return primary;
    }
    // Punctuation and case can dominate a very short translation. Require support in the original shortlist.
    let plain = question.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty())
        .collect::<Vec<_>>().join(" ").to_lowercase();
    if !plain.is_empty() && plain != question {
        let alternate = question_view(con, &plain, project, false, blocked);
        if let Some(link) = alternate.link.filter(|link| primary.ranks.contains_key(&link.key)) {
            primary.aligned = Some(link.key);
            primary.link = Some(link);
            return primary;
        }
        if let Some(key) = alternate.aligned.filter(|k| primary.ranks.contains_key(k)) {
            if primary.aligned.is_none() || (!primary.isolated && !primary.repeated && primary.ranks[&key] == 1) {
                primary.aligned = Some(key);
                primary.repeated = alternate.repeated;
            }
        }
    }
    primary
}

fn repeated_clause(text: &str) -> bool {
    let mut parts = text.split(['\n','。','！','？','.','!','?']).map(str::trim).filter(|s| !s.is_empty());
    let Some(first) = parts.next() else { return false; };
    first.chars().count() >= 3 && parts.next() == Some(first) && parts.all(|s| s == first)
}

// Re-normalise after int8 rounding. Closely related questions can be only a few points apart.
fn question_cosine(vector: &[f32], bytes: &[u8]) -> Option<f32> {
    if bytes.len() != vector.len() { return None; }
    let mut dot = 0.0;
    let mut norm = 0.0_f32;
    for (&q, &byte) in vector.iter().zip(bytes) {
        let v = (byte as i8) as f32;
        dot += q*v;
        norm += v*v;
    }
    (norm > 0.0).then(|| dot/norm.sqrt())
}

fn question_view(con: &Connection, question: &str, project: Option<&RecallProjectCtx>, pair: bool, blocked: &HashSet<i64>) -> QuestionMatches {
    let Some(mut vector) = embed::question_query(question) else { return QuestionMatches::default() };
    let intent = embed::intent_enabled();
    let len = question.chars().count();
    if intent && len > 94 {
        match embed::intent_vector(question, &vector) {
            Some(pooled) => vector = pooled,
            None => {
                eprintln!("lmemory: long question encoding failed; using hybrid recall");
                return QuestionMatches::default();
            }
        }
    }
    let scan = con.prepare_cached("SELECT rid,turn_idx,vec FROM temp.hot_vectors
            WHERE unit_kind='question' AND model=?1 AND dim=?2")
        .or_else(|_| con.prepare_cached("SELECT e.rid,t.turn_idx,e.vec FROM embeddings e
            JOIN turns t ON t.turn_id=e.unit_id AND t.rid=e.rid
            WHERE e.unit_kind='question' AND e.model=?1 AND e.dim=?2"));
    let Ok(mut stmt) = scan else { return QuestionMatches::default() };
    let Ok(mut rows) = stmt.query(params![embed::QUESTION_MODEL, vector.len()]) else { return QuestionMatches::default() };
    let mut scores = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let (Ok(id),Ok(turn),Ok(rusqlite::types::ValueRef::Blob(bytes))) =
            (row.get::<_,i64>(0),row.get::<_,usize>(1),row.get_ref(2)) else { continue };
        if blocked.contains(&id) { continue; }
        if let Some(sim) = question_cosine(&vector, bytes) { scores.push((sim,(id,turn))); }
    }
    scores.sort_unstable_by(|a,b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut result = QuestionMatches::default();
    // A high raw CLS cosine alone also occurs for unrelated inputs. Require local separation.
    if scores.len() >= 10 {
        let top = scores[0].0;
        let mut runner = 1;
        // Multiple workspaces can record the same request. Only identical source text is one intent.
        if intent && top >= 0.72 && top - scores[1].0 < 0.012 {
            if let Ok(mut stmt) = con.prepare_cached("SELECT t.ask_raw, length(t.ans_raw), d.project, d.project_root
                FROM turns t JOIN docs_meta d USING(rid) WHERE t.rid=?1 AND t.turn_idx=?2
                AND t.is_refusal=0 AND t.is_digest=0 AND d.status<>'superseded' AND d.tier<>'dead'") {
                let mut first = None;
                let mut best = (false, 0);
                for i in 0..scores.len().min(8) {
                    let (score, (id, idx)) = scores[i];
                    if top - score >= 0.012 { break; }
                    let Ok((ask,size,name,root)) = stmt.query_row(params![id,idx], |row| Ok((
                        row.get::<_,String>(0)?,row.get::<_,usize>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,
                    ))) else { break; };
                    if !different_scripts(&ask, question) || first.get_or_insert_with(|| ask.clone()) != &ask { break; }
                    let priority = (project.is_some_and(|p| p.matches_doc(&name,&root)), size);
                    if priority > best { scores.swap(0, i); best = priority; }
                    runner = i + 1;
                }
            }
        }
        let (_, (rid,turn)) = scores[0];
        result.repeated = runner > 1;
        let margin = top - scores[runner].0;
        let separation = top - scores[9].0;
        // Quantization can depress absolute scores. A large gap is only a tie-breaker, never a direct match.
        result.isolated = top >= 0.60 && margin >= 0.08;
        if pair && embed::budget_rerank() && top >= 0.72 && margin < 0.012 && separation >= 0.06
            && (len <= 320 || embed::dialogue_enabled())
        {
            let tied = &scores[..scores.partition_point(|(score,_)| top - score < 0.035)];
            // Never choose from an incomplete tie: fall back to the full hybrid pass instead.
            if tied.len() <= 3 && tied.iter().all(|(_, (id,_))| *id == rid) {
                let turns: Vec<_> = tied.iter().map(|(_, (_,idx))| *idx).collect();
                result.aligned = resolve_turn_tie(con, question, rid, &turns).map(|t| (rid, t));
            }
        }
        let separated = intent && top >= 0.65 && margin >= 0.04 && separation >= 0.10;
        if (top >= 0.72 && margin >= 0.012 && separation >= 0.035) || separated {
            let source = con.query_row("SELECT ask_raw FROM turns WHERE rid=?1 AND turn_idx=?2
                AND is_refusal=0 AND is_digest=0", params![rid,turn], |r| r.get::<_,String>(0));
            if let Ok(source) = source {
                let human = strip_transport(&source);
                let cross_script = different_scripts(&human, question);
                let distinct = if cross_script { top >= 0.82 || (margin >= 0.018 && separation >= 0.04)
                        || separated || (intent && top >= 0.75 && separation >= 0.055) }
                    else { top >= 0.90 && margin >= 0.04 && separation >= 0.06 };
                let same_session = scores[runner].1.0 == rid && top >= 0.82
                    && scores.iter().take(10).all(|(score,(id,_))| *id == rid || top - score >= 0.035);
                let long_ok = len <= 320 || (cross_script && separation >= 0.06
                    && (margin >= 0.04 || (intent && same_session)));
                if distinct && long_ok && !crate::redact::is_automated_prompt(human.trim()) {
                    result.aligned = Some((rid,turn));
                }
            }
        }
    }
    // Repeated, identical utterances are a distinct intent cue across writing systems.
    if embed::dialogue_enabled() && len <= 192 && !result.isolated && repeated_clause(question) {
        let mut matching = Vec::new();
        for &(score, (rid, turn)) in scores.iter().take(5) {
            if score < 0.75 || scores[0].0 - score > 0.05 { continue; }
            if let Ok((ask, size)) = con.query_row("SELECT ask_raw, length(ans_raw) FROM turns
                WHERE rid=?1 AND turn_idx=?2 AND is_digest=0 AND is_refusal=0", params![rid,turn],
                |row| Ok((row.get::<_,String>(0)?,row.get::<_,usize>(1)?))) {
                if different_scripts(&ask,question) && repeated_clause(&ask) && !crate::redact::is_automated_prompt(&ask) {
                    matching.push((size, rid, turn, ask));
                }
            }
        }
        if let Some((_, rid, turn, first)) = matching.iter().max() {
            if matching.iter().all(|(_,_,_,ask)| ask == first) {
                result.aligned = Some((*rid,*turn));
                result.repeated = matching.len() > 1;
            }
        }
    }
    if intent && len <= 192 && !result.isolated {
        if let Some(link) = project.and_then(|ctx| adjacent_followup(con, ctx, &scores)) {
            result.aligned = Some(link.key);
            if let Some(rank) = scores.iter().position(|(_, key)| *key == link.key) {
                result.ranks.insert(link.key, rank);
            }
            result.link = Some(link);
        }
    }
    for (rank,&(_,key)) in scores.iter().take(8).enumerate() {
        result.ranks.insert(key,rank);
    }
    if !scores.is_empty() && crate::config::env_flag_on("LMEMORY_PROGRESS", false) {
        eprintln!("[progress] question-search: {} candidates, aligned={}", scores.len(), result.aligned.is_some());
    }
    result
}

// Zero-based reciprocal rank, normalised to one for the first item in each short list.
fn reciprocal(rank: usize) -> f64 { 12.0 / (12.0 + rank as f64) }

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
    let [h1 @ b'0'..=b'2', h2 @ b'0'..=b'9', b':', m1 @ b'0'..=b'5', m2 @ b'0'..=b'9'] = *hm.as_bytes() else { return None };
    let hour = (h1 - b'0') * 10 + h2 - b'0';
    (hour < 24).then(|| u32::from(hour) * 60 + u32::from((m1 - b'0') * 10 + m2 - b'0'))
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

pub(crate) fn fts_or_query(toks: &[String]) -> Option<String> {
    let parts: Vec<String> = toks.iter().map(|t| t.replace('"', "")).filter(|t| !t.is_empty()).map(|t| format!("\"{t}\"")).collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

// Key token membership by the actual input, not a reusable page or turn ID.
type Terms = Rc<HashSet<Box<str>>>;

#[derive(Default)]
struct TermCache {
    entries: HashMap<[u8; 32], Terms>,
    order: std::collections::VecDeque<([u8; 32], usize)>,
    bytes: usize,
}

impl TermCache {
    fn insert(&mut self, key: [u8; 32], terms: Terms, budget: usize) {
        let cost = 192 + terms.capacity() * 24 + terms.iter().map(|s| s.len() + 16).sum::<usize>();
        if cost > budget.min(8 * 1024 * 1024) { return; }
        while self.bytes + cost > budget {
            let Some((old, size)) = self.order.pop_front() else { return; };
            self.entries.remove(&old);
            self.bytes -= size;
        }
        self.bytes += cost;
        self.order.push_back((key,cost));
        self.entries.insert(key, terms);
    }
}

fn term_set(text: &str, indexed: bool) -> Terms {
    use sha2::{Digest, Sha256};
    // A large scan of pre-tokenised turns must not evict all expensive raw pages.
    thread_local! { static CACHE: std::cell::RefCell<[TermCache; 2]> = Default::default(); }
    let key: [u8;32] = Sha256::digest(text.as_bytes()).into();
    CACHE.with_borrow_mut(|caches| {
        let cache = &mut caches[usize::from(indexed)];
        if let Some(set) = cache.entries.get(&key) { return set.clone(); }
        let set: Terms = Rc::new(if indexed {
            text.split_ascii_whitespace().map(Box::from).collect()
        } else {
            tokens(text).into_iter().map(String::into_boxed_str).collect()
        });
        cache.insert(key, set.clone(), (if indexed { 64 } else { 32 }) * 1024 * 1024);
        set
    })
}

fn score_turn_candidate(
    turn_idx: usize, ask_raw: String, ans_raw: String, ask_norm: &str, hm: &str,
    ask_line: usize, ans_line: usize, is_ref: bool, is_dig: bool, fts_sc: f64,
    qa: &QueryAnalysis, tok_weights: &HashMap<String, f64>, total_w: f64, sem_cos: f32,
    ask_set: Terms, ans_set: Terms,
) -> TurnMatch {
    let (mut ask_w, mut union_w) = (0.0, 0.0);
    for (qt, &w) in tok_weights {
        let in_ask = ask_set.contains(qt.as_str());
        if in_ask { ask_w += w; }
        if in_ask || ans_set.contains(qt.as_str()) { union_w += w; }
    }
    let ask_cov = (ask_w / total_w).clamp(0.0, 1.0);
    let union_cov = (union_w / total_w).clamp(0.0, 1.0);

    let exact_eq = !qa.norm.is_empty() && ask_norm == qa.norm && evidence_key(&ask_raw) == evidence_key(&qa.cleaned);
    let prefix_exact = qa.norm.chars().count() >= 14 && ask_norm.len() <= qa.norm.len() * 2 && ask_norm.starts_with(&qa.norm)
        && ask_raw.trim_start().strip_prefix(qa.cleaned.trim()).is_some_and(|tail| !tail.is_empty()
            && tail.starts_with(|ch: char| ch.is_whitespace() || matches!(ch,'，'|'。'|'？'|'?'|','|';'|'；')));
    // Unordered query bigrams are nearly all present in any sufficiently long transcript.
    let align = if exact_eq || prefix_exact { 1.0 }
        else if ask_norm.len() > qa.norm.len().saturating_mul(8).max(512) { 0.0 }
        else { dice_similarity(&qa.char_bgs, &char_bigrams(ask_norm)) };
    let is_exact_ask = !is_ref && !is_dig && !ans_raw.trim().is_empty() && (exact_eq || prefix_exact);
    let ans_low = if qa.anchors.is_empty() { String::new() } else { ans_raw.to_lowercase() };
    let ans_anchors = qa.anchors.iter().filter(|a| {
        let al = a.to_lowercase();
        ans_low.contains(&al) || ans_set.contains(al.as_str())
    }).count();

    let mut sc = if is_exact_ask { fts_sc.clamp(0.0, 20.0) * 0.25 } else { fts_sc.max(0.0) * (0.55 + union_cov) };
    if ask_cov >= 0.55 || align >= 0.65 {
        sc += 95.0 * ask_cov * align + 35.0 * union_cov + (ans_anchors.min(3) as f64) * 8.0;
    } else if !is_ref && !is_dig && (union_cov >= 0.30 || ans_anchors >= 1) {
        sc += 46.0 * union_cov + (ans_anchors.min(4) as f64) * 14.0;
    }
    if sem_cos > 0.785 && !is_ref && !is_dig {
        sc += ((sem_cos - 0.785) as f64) * 300.0;
    }
    let minute = parse_hm_minutes(hm);
    if exact_eq { sc += 410.0; } else if prefix_exact { sc += 220.0; }
    let has_signal = ask_cov >= 0.35 || union_cov >= 0.35 || align >= 0.50 || ans_anchors >= 1 || sem_cos >= 0.785;
    if !is_dig && !is_ref && !ans_raw.is_empty() && has_signal {
        sc += 4.0;
        if is_exact_ask {
            sc += 14.0 * (ans_raw.chars().count().min(120) as f64 / 120.0);
            if let Some(m) = minute { sc += 18.0 + 6.0 * (m as f64 / 1440.0); }
            sc += 0.25 * (ask_line.min(4000) as f64 / 4000.0);
        }
    }
    TurnMatch { turn_idx, minute, ask_raw, ans_raw, ask_line, ans_line, is_refusal: is_ref, is_digest: is_dig, is_exact_ask, aligned_question: false, project_question: false, turn_score: sc }
}

fn is_explicit_turn_override_ask(ask: &str) -> bool {
    let trimmed = ask.trim();
    if trimmed.is_empty() || !EXPLICIT_TURN_OVERRIDE_RE.is_match(trimmed) {
        return false;
    }
    // Asking whether an alternative is possible does not supersede the current answer.
    static PROPOSAL: Lazy<Regex> = Lazy::new(|| Regex::new(
        r"(?i)^(?:请问[，,\s]*)?(?:(?:我(?:们)?|现在)?(?:能不能|可不可以|能否|是否可以|可以|能)(?:直接)?(?:改成|改为|改用|换成|换用)|(?:can|could) (?:i|we) (?:change|switch|replace)\b)"
    ).unwrap());
    if PROPOSAL.is_match(trimmed) && (is_question_text(trimmed) || trimmed.ends_with('么')) {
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

fn aligned_update_matches(text: &str, original: &str) -> bool {
    let Some(cue) = EXPLICIT_TURN_OVERRIDE_RE.find(text) else { return false; };
    let prefix = text[..cue.start()].trim();
    if prefix.is_empty() { return true; }
    if prefix.contains(['\n','`','{','[']) || prefix.chars().count() > 48 { return false; }
    // A named subject must be present as a phrase, not just a generic shared word.
    let subject = prefix.rsplit(['，',',','。',':','：']).map(str::trim)
        .find(|s| !s.is_empty()).unwrap_or("").trim_start_matches(['把','将']);
    let norm = compact_norm(subject);
    norm.chars().count() >= 2 && compact_norm(original).contains(&norm)
}

fn find_intra_session_override(con: &Connection, rid: i64, base: &TurnMatch, qa: &QueryAnalysis) -> Option<TurnMatch> {
    // A lookup of a bare code symbol needs the line containing it, not an unrelated next step.
    let symbol = qa.cleaned.trim();
    if !symbol.contains(char::is_whitespace) && symbol.contains('_') && base.ans_raw.contains(symbol) {
        return None;
    }
    let mut stmt = con.prepare(
        "SELECT turn_idx, ask_raw, ans_raw, ask_line, ans_line, is_refusal, is_digest FROM turns WHERE rid = ?1 AND turn_idx > ?2 AND turn_idx <= ?3 AND is_digest = 0 ORDER BY turn_idx ASC",
    ).ok()?;
    let rows: Vec<_> = stmt.query_map(params![rid, base.turn_idx as i64, (base.turn_idx + 3) as i64], |r| {
        Ok((r.get::<_, i64>(0)? as usize, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
            r.get::<_, i64>(3)? as usize, r.get::<_, i64>(4)? as usize, r.get::<_, i64>(5)? != 0, r.get::<_, i64>(6)? != 0))
    }).ok()?.filter_map(Result::ok).collect();

    let mut rows = rows.into_iter().filter_map(|(idx, ask, ans, al, ansl, refusal, digest)| {
        let human = strip_transport(&ask);
        let text = human.trim();
        if refusal || ans.trim().is_empty() || crate::redact::is_automated_prompt(text)
            || !is_explicit_turn_override_ask(text) { return None; }
        // Repeating an option from an earlier menu is not a correction of that menu.
        if embed::dialogue_enabled() && text.contains('→') && compact_norm(text).chars().count() >= 8
            && compact_norm(&base.ans_raw).contains(&compact_norm(text)) { return None; }
        // Follow-up implementation instructions and pasted logs are not a correction to the matched question.
        if (base.aligned_question || (base.is_exact_ask && embed::intent_enabled()))
            && !aligned_update_matches(text, &format!("{} {}",base.ask_raw,base.ans_raw)) {
            return None;
        }
        Some((idx, text.to_owned(), ans, al, ansl, refusal, digest))
    }).peekable();
    rows.peek()?;
    let base_toks: HashSet<String> = tokens(&format!("{} {}", base.ask_raw, base.ans_raw)).into_iter().filter(|t| t.chars().count() >= 2).collect();
    let subject: Vec<_> = qa.content_tokens.iter().filter(|t| base_toks.contains(*t)).collect();
    let mut best = None;
    for (tidx, ask_r, ans_r, al, ansl, is_ref, is_dig) in rows {
        let ask_toks: HashSet<String> = tokens(&ask_r).into_iter().filter(|t| t.chars().count() >= 2).collect();
        let cur_toks: HashSet<String> = tokens(&format!("{ask_r} {ans_r}")).into_iter().filter(|t| t.chars().count() >= 2).collect();
        let adjacent = tidx == base.turn_idx + 1;
        // Across intervening turns, one shared entity does not establish the same subject.
        let topic_match = subject.iter().any(|t| ask_toks.contains(*t))
            && (subject.len() == 1 || subject.iter().filter(|t| cur_toks.contains(**t)).take(2).count() == 2);
        if topic_match || (adjacent && !base_toks.is_disjoint(&cur_toks)) {
            best = Some(TurnMatch {
                turn_idx: tidx, minute: None, ask_raw: ask_r, ans_raw: ans_r, ask_line: al, ans_line: ansl,
                is_refusal: is_ref, is_digest: is_dig, is_exact_ask: false, aligned_question: false, project_question: false, turn_score: base.turn_score + 40.0,
            });
        }
    }
    best
}

fn bare_symbol(s: &str) -> bool {
    s.len() >= 4 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && (s.contains('_') || s.as_bytes().windows(2).any(|p| p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase()))
}

fn answer_passage(answer: &str, qa: &QueryAnalysis, limit: usize) -> (usize, String) {
    let masked;
    let answer = if crate::redact::redact_enabled() {
        masked = redact(answer);
        masked.as_str()
    } else { answer };
    let head = single_line_clean(answer, limit);
    if !head.ends_with('…') || identifier_position(&head, &qa.cleaned).is_some() { return (0, head); }
    if bare_symbol(&qa.cleaned) {
        if let Some(pos) = identifier_position(answer, &qa.cleaned) {
            let before = &answer[..pos];
            let start = before.rfind('\n').map_or(0, |i| i + 1).max(before.char_indices().rev().nth(60).map_or(0, |(i,_)| i));
            return (answer[..start].matches('\n').count(), single_line_clean(&answer[start..], limit));
        }
    }
    let head_low = head.to_lowercase();
    let head_matches = qa.content_tokens.iter().filter(|t| head_low.contains(t.as_str())).take(2).count() == 2;
    if head_matches && qa.anchors.is_empty() && limit < RANK1_ANS_MAX_CHARS && qa.cleaned.contains(char::is_whitespace) {
        return (0, head);
    }
    let mut terms: Vec<&str> = qa.anchors.iter().map(String::as_str)
        .chain(qa.content_tokens.iter().filter(|t| t.chars().count() >= 3
            && !(head_matches && t.chars().all(|c| c.is_ascii_digit()))).map(String::as_str))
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

enum DiskCheck {
    Unchanged,
    LiveReloaded { raw: String, status: String, tier: String, how: String, title: String, source_url: String },
    Dropped,
}

fn revalidate_hit_on_disk(
    vault: &Path, con: &Connection, rel: &str, canon_rel: &str, doc_type: &str,
    today: &str, project_ctx: Option<&RecallProjectCtx>, allow_dead: bool,
) -> DiskCheck {
    // Reject lexical escapes in rel; keep symlinked vault views that index::scan_vault_files follows.
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0')
        || rel.split('/').any(|s| s == "..")
    {
        return DiskCheck::Dropped;
    }
    let full = vault.join(rel);
    if matches!(doc_type,"session-excerpt"|"guardrail"|"") {
        let Ok(bytes)=crate::mcp::read_regular_md_bounded(&full) else{return DiskCheck::Dropped};
        let text=String::from_utf8_lossy(&bytes);
        if crate::import::privacy::hidden_page(vault,&split_frontmatter(&text).0,&text){return DiskCheck::Dropped;}
    }
    let Ok(md) = fs::metadata(&full) else { return DiskCheck::Dropped; };
    if !md.is_file() || md.len() > 2_097_152 { return DiskCheck::Dropped; }
    let cur_mtime = md.modified().ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64).unwrap_or(0);
    let cur_size = md.len() as i64;
    let cached = con.prepare_cached("SELECT mtime_ns, size FROM files WHERE rel = ?1")
        .ok()
        .and_then(|mut st| st.query_row(params![rel], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).ok());
    if let Some((db_mtime, db_size)) = cached {
        if cur_mtime > 0 && cur_mtime == db_mtime && cur_size == db_size {
            return DiskCheck::Unchanged;
        }
    }
    // File changed on disk during cache cooldown: re-read and re-check policy against live Markdown.
    let Ok(raw) = fs::read_to_string(&full) else { return DiskCheck::Dropped; };
    let (meta, body) = split_frontmatter(&raw);
    if is_secret_page(canon_rel, &meta) || crate::import::privacy::hidden_page(vault,&meta,&raw) { return DiskCheck::Dropped; }
    if !allow_dead && !in_force(&meta, today) { return DiskCheck::Dropped; }
    let live_type = meta.get("type").map(String::as_str).unwrap_or(doc_type);
    let live_status = meta.get("status").map(|s| s.trim().to_lowercase()).unwrap_or_default();
    if crate::route::project_bound_resource(canon_rel,&meta)
        && !project_ctx.is_some_and(|ctx|ctx.matches_rule(meta.get("project").map_or("",String::as_str),
            meta.get("project_root").map_or("",String::as_str))) {return DiskCheck::Dropped;}
    if live_type == "guardrail" {
        if !allow_dead && live_status != "active" { return DiskCheck::Dropped; }
        let live_scope = page_scope(canon_rel, &meta);
        if live_scope != "global" {
            let p = meta.get("project").map_or("", String::as_str);
            let pr = meta.get("project_root").map_or("", String::as_str);
            if !project_ctx.is_some_and(|ctx| ctx.matches_rule(p, pr)) { return DiskCheck::Dropped; }
        }
    }
    let live_tier = tier_of(canon_rel, &live_status).to_string();
    let live_how = extract_how(canon_rel, &meta, body, &zones::lang(vault));
    let stem = Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or(rel);
    let live_title = meta.get("title").map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string)
        .or_else(|| { let h = crate::markdown::first_heading(body); (!h.is_empty()).then_some(h) })
        .unwrap_or_else(|| stem.to_string());
    let live_source_url = meta.get("source_url").or_else(|| meta.get("url")).map(|s| s.trim().to_string()).unwrap_or_default();
    DiskCheck::LiveReloaded { raw, status: live_status, tier: live_tier, how: live_how, title: live_title, source_url: live_source_url }
}

// An inline correction occupies its own passage. Exclude both it and the
// preceding old claim from current answers, including consecutive corrections.
pub(crate) fn corrected_lines(raw: &str, query: &str) -> HashSet<usize> {
    if !raw.contains('⚠') || wants_prior_answer(query) { return HashSet::new(); }
    raw.lines().enumerate().filter(|(_,s)| associate::inline_change(s))
        .flat_map(|(i,_)| [i,i+1]).collect()
}

fn quotes_corrected(raw: &str, skipped: &HashSet<usize>, text: &str) -> bool {
    if skipped.is_empty() || text.is_empty() { return false; }
    let summary = compact_norm(text);
    raw.lines().enumerate().filter(|(i,_)| skipped.contains(&(i+1))).any(|(_,s)| {
        let claim = compact_norm(s.split("<!--").next().unwrap_or(s));
        !claim.is_empty() && (claim.starts_with(&summary) || summary.contains(&claim))
    })
}

// A clipped lead of a long procedure often only includes setup. Keep the
// original quote and append source-local headings and operation labels.
fn procedure_sections(turn:&TurnMatch)->Vec<SnippetLine>{
    let rows:Vec<_>=turn.ans_raw.lines().collect();
    let headings:Vec<_>=rows.iter().enumerate().filter_map(|(i,line)|{
        let trimmed=line.trim();
        (trimmed.starts_with("## ") || trimmed.starts_with("### ")).then_some(i)
    }).collect();
    if !(2..=6).contains(&headings.len()){return Vec::new()}
    let mut out=Vec::new();
    for (number,&start) in headings.iter().enumerate(){
        let stop=headings.get(number+1).copied().unwrap_or(rows.len());
        let section=&rows[start+1..stop];
        let labels=section.iter().filter_map(|line|{
            let (prefix,tail)=line.split_once("**")?;
            if !prefix.trim().chars().all(|c| c.is_ascii_digit() || ".-*) ".contains(c)) {return None}
            let (label,body)=tail.split_once("**")?;
            (label.chars().count()<=48).then_some((label,body))
        }).collect::<Vec<_>>();
        let details=if labels.len()>=2 {
            let mut text=labels.iter().take(10).map(|(name,_)|*name).collect::<Vec<_>>().join(" · ");
            // Keep the last step's conditions and alternatives with its label.
            if let Some((_,last))=labels.last().filter(|_|labels.len()<=10) {
                text.push_str(last);
            }
            text
        } else {
            section.iter().filter(|l|!l.trim().is_empty()).take(3).copied().collect::<Vec<_>>().join(" ")
        };
        if details.trim().is_empty(){continue}
        let title=rows[start].split("（[").next().unwrap_or(rows[start]);
        let text=single_line_clean(&format!("{} — {}",title.trim().trim_start_matches('#').trim(),details),260);
        out.push(SnippetLine{line:turn.ans_line+start,end_line:Some(turn.ans_line+stop-1),text});
    }
    out
}

fn build_snippets_for_hit(
    con: &Connection, vault: &Path, rid: i64, rel: &str, canon_rel: &str, doc_type: &str,
    qa: &QueryAnalysis, best_turn: Option<&TurnMatch>, best_passage: Option<&PassageHit>,
    is_rank1: bool, lines_budget: usize, live_override: Option<&str>, how: Option<&mut String>,
) -> Vec<SnippetLine> {
    let owned_raw;
    let raw_text: &str = match live_override {
        Some(s) => s,
        None => {
            let Ok(r) = fs::read_to_string(vault.join(rel)) else { return Vec::new(); };
            owned_raw = r;
            &owned_raw
        }
    };
    let (meta, _) = split_frontmatter(raw_text);
    if is_secret_page(canon_rel, &meta) || crate::import::privacy::hidden_page(vault,&meta,raw_text) {return Vec::new();}
    let restricted=crate::markdown::restricted_excerpt(&meta);
    let skipped = corrected_lines(raw_text,&qa.cleaned);
    if let Some(how) = how.filter(|s| restricted || quotes_corrected(raw_text,&skipped,s)) { how.clear(); }
    if lines_budget == 0 { return Vec::new(); }
    let unchanged = |start: usize, end: usize| !skipped.iter().any(|n| (start..=end).contains(n));
    let vlang = zones::lang(vault);
    let (label, ask_label) = if vlang == "en" { ("**A**: ", "- **Q**: ") } else { ("**答**：", "- **问**：") };
    let ans_cap = if is_rank1 { RANK1_ANS_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };

    if live_override.is_none() && doc_type == "session-excerpt" {
        if let Some(t) = best_turn.filter(|t| !t.ans_raw.trim().is_empty() && (skipped.is_empty()
            || unchanged(t.ask_line, t.ans_line + t.ans_raw.lines().count().saturating_sub(1)))) {
            if restricted && !crate::markdown::parse_page_turns(&meta,raw_text).iter().any(|row|
                !row.is_digest_bullet && row.ask_line==t.ask_line && row.ans_line==t.ans_line &&
                row.ask_raw==t.ask_raw && row.ans_raw==t.ans_raw){return Vec::new();}
            let override_turn = (!restricted && !t.is_digest && !t.is_refusal && !wants_prior_answer(&qa.cleaned))
                .then(|| find_intra_session_override(con, rid, t, qa)).flatten();
            let primary = override_turn.as_ref().unwrap_or(t);
            let mut out = Vec::new();
            let ask_snip = single_line_clean(&primary.ask_raw, COMPACT_SNIPPET_MAX_CHARS);
            if !ask_snip.is_empty() && !primary.is_digest {
                out.push(SnippetLine { line: primary.ask_line.max(1), end_line: None, text: format!("{ask_label}{ask_snip}") });
            }
            // A complete mid-sized reply costs less than a clipped lead followed by a duplicate source read.
            let complete_project_reply = is_rank1 && primary.project_question
                && primary.ans_raw.chars().count() <= ans_cap
                && !crate::redact::contains_raw_secret(&primary.ans_raw);
            let cap = if !is_rank1 || primary.is_exact_ask || override_turn.is_some() || complete_project_reply { ans_cap }
                else if embed::budget_rerank() && primary.ans_raw.chars().count() <= 2000 { 2000 }
                else { 1000 };
            let lead_answer = !primary.is_exact_ask && !bare_symbol(&qa.cleaned) && qa.anchors.is_empty() && qa.upper_identifiers.is_empty()
                && qa.content_tokens.len() >= 3 && primary.ans_raw.starts_with("**")
                && primary.ans_raw.lines().next().is_some_and(|s| s.contains('。') || s.contains(". "));
            let window = best_passage.filter(|p| p.window && !crate::redact::redact_enabled() && p.turn == Some(primary.turn_idx)
                && !primary.is_exact_ask && p.line_start >= primary.ans_line
                && (p.fts_score > 0.0 || p.fusion > 0.0));
            let (line, ans_snip) = if let Some(p) = window.filter(|p| {
                let head = single_line_clean(&primary.ans_raw, cap).to_lowercase();
                let tail = p.text_raw.to_lowercase();
                let matches = |s: &str| qa.content_tokens.iter().filter(|t| s.contains(t.as_str())).count();
                let explicit = qa.anchors.iter().any(|a| tail.contains(&a.to_lowercase()) && !head.contains(&a.to_lowercase()));
                primary.ans_raw.chars().count() > cap && (explicit || matches(&tail) >= matches(&head) + 2)
            }) {
                let (offset, snippet) = answer_passage(&p.text_raw, qa, cap);
                (p.line_start + offset, snippet)
            } else if lead_answer || primary.aligned_question {
                (primary.ans_line, single_line_clean(&primary.ans_raw, cap))
            } else {
                let (offset, snippet) = answer_passage(&primary.ans_raw, qa, cap);
                (primary.ans_line.max(primary.ask_line + 1) + offset, snippet)
            };
            if is_rank1 && (lead_answer || primary.aligned_question || primary.is_exact_ask)
                && line != primary.ans_line {
                // Spend only the matching window's unused space on the lead; retain both original citations.
                let mut lead_cap = if primary.is_exact_ask { 96 } else { COMPACT_SNIPPET_MAX_CHARS };
                if primary.aligned_question && embed::budget_rerank() {
                    lead_cap += cap.saturating_sub(ans_snip.chars().count());
                }
                out.push(SnippetLine {
                    line: primary.ans_line, end_line: None,
                    text: format!("{label}{}", single_line_clean(&primary.ans_raw, lead_cap)),
                });
            }
            out.push(SnippetLine {
                line, end_line: None,
                text: if primary.is_digest { ans_snip } else { format!("{label}{ans_snip}") },
            });
            if is_rank1 && override_turn.is_none() && !primary.is_digest && primary.ans_raw.chars().count()>cap {
                out.extend(procedure_sections(primary).into_iter()
                    .filter(|sn|unchanged(sn.line,sn.end_line.unwrap_or(sn.line))));
            }
            if is_rank1 && override_turn.is_some() {
                let (_, old_snip) = answer_passage(&t.ans_raw, qa, 200);
                out.push(SnippetLine { line: t.ans_line.max(t.ask_line + 1), end_line: None, text: format!("(superseded earlier turn L{}) {old_snip}", t.ask_line) });
            }
            if !is_rank1 && out.len() > 1 { return vec![out.pop().unwrap()]; }
            return out;
        }
    }

    if restricted {return Vec::new();}
    if doc_type == "guardrail" {
        let mut rules = raw_text.lines().enumerate().filter(|(i, line)| {
            !skipped.contains(&(i+1)) && ["- 正确规则：", "- 现在：", "- Rule:", "- Now:"].iter().any(|prefix| line.starts_with(prefix))
        });
        if let (Some((idx, rule)), None) = (rules.next(), rules.next()) {
            return vec![SnippetLine { line: idx + 1, end_line: None, text: single_line_clean(rule, ans_cap) }];
        }
    }

    if live_override.is_none() {
        if let Some(ph) = best_passage.filter(|p| unchanged(p.line_start,p.line_end) && (!p.window || !crate::redact::redact_enabled())) {
            let cap = if is_rank1 { RANK1_PASSAGE_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };
            return vec![SnippetLine {
                line: ph.line_start.max(1), end_line: (ph.line_end > ph.line_start).then_some(ph.line_end),
                text: single_line_clean(&ph.text_raw, cap),
            }];
        }
    }

    let qset: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();
    let mut scored = Vec::new();
    let mut in_fm = raw_text.starts_with("---\n") || raw_text.starts_with("---\r\n");
    for (idx0, raw_l) in raw_text.lines().enumerate() {
        if in_fm { if idx0 > 0 && raw_l.trim() == "---" { in_fm = false; } continue; }
        let s = raw_l.trim();
        if s.is_empty() || s == "---" || skipped.contains(&(idx0+1)) { continue; }
        let ltoks: HashSet<String> = tokens(s).into_iter().collect();
        let n = qset.iter().filter(|&&qt| ltoks.contains(qt)).count();
        if n > 0 { scored.push((n, !s.starts_with('#'), idx0 + 1, s.to_string())); }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
    let cap = if is_rank1 { RANK1_PASSAGE_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS };
    scored.into_iter().take(lines_budget).map(|(_, _, ln, txt)| SnippetLine { line: ln, end_line: None, text: single_line_clean(&txt, cap) }).collect()
}

pub(crate) fn extract_query_date_cues(query: &str) -> (Vec<(Option<u16>, u8, u8)>, Vec<(u8, u8, u8)>) {
    let (mut exact, mut periods) = (Vec::new(), Vec::new());
    for caps in EXPLICIT_ISO_DATE_RE.captures_iter(query).chain(EXPLICIT_ZH_MD_RE.captures_iter(query)) {
        // A versioned identifier ending in -MM-D is not an explicit date.
        if embed::dialogue_enabled() && caps.get(1).is_none() && caps.get(0).is_some_and(|m| query[..m.start()].strip_suffix('-')
            .is_some_and(|prefix| prefix.ends_with(|c: char| c.is_ascii_alphanumeric()))) { continue; }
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

pub(crate) fn doc_matches_exact_query_day(date: &str, exact_days: &[(Option<u16>, u8, u8)]) -> bool {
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
    project_ctx: Option<&RecallProjectCtx>, limit: usize,
) -> Option<RecallResult> {
    let caps = HISTORY_QUOTE_RE.captures(query)?;
    let quoted = (1..=5).find_map(|i| caps.get(i).map(|m| m.as_str()))?;
    let m0 = caps.get(0)?;
    let context = format!("{} {}", &query[..m0.start()], &query[m0.end()..]);
    if !HISTORY_CTX_RE.is_match(&context) { return None; }
    let (days, _) = extract_query_date_cues(&context);
    if days.len() != 1 { return None; }
    let mut projects = historical_projects(con, &context);
    if projects.is_empty() && embed::dialogue_enabled() {
        if let Some(ctx) = project_ctx { projects.push(ctx.project_name.to_lowercase()); }
    }
    let q_norm = compact_norm(quoted);
    if q_norm.chars().count() < 6 { return None; }

    let mut stmt = con.prepare(
        "SELECT dm.rel, t.hm, dm.tier, dm.status, dm.doc_type, dm.date, dm.title_raw, dm.how, t.project, t.ans_raw, t.ans_line, t.ask_raw, dm.project_root
         FROM turns t JOIN docs_meta dm ON dm.rid = t.rid
         WHERE t.ask_norm = ?1 AND t.is_digest = 0 AND t.is_refusal = 0
           AND dm.doc_type = 'session-excerpt' AND dm.kb_kind = '' AND dm.tier <> 'dead'
         ORDER BY dm.rel ASC, t.turn_idx ASC",
    ).ok()?;
    let rows: Vec<_> = stmt.query_map(params![q_norm], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?,
            r.get::<_, String>(8)?, r.get::<_, String>(9)?, r.get::<_, i64>(10)? as usize, r.get::<_,String>(11)?,r.get::<_,String>(12)?))
    }).ok()?.filter_map(Result::ok).filter_map(|mut r|{
        if !doc_matches_exact_query_day(&r.5,&days) || evidence_key(&r.11)!=evidence_key(quoted){return None;}
        let (path,_,_)=crate::mcp::resolve_safe_vault_md(vault,&r.0).ok()?;
        let raw=String::from_utf8(crate::mcp::read_regular_md_bounded(&path).ok()?).ok()?;
        let (meta,_) = split_frontmatter(&raw);
        let field = |key: &str| meta.get(key).map_or("", String::as_str);
        if crate::markdown::restricted_excerpt(&meta){r.7.clear();}
        (!crate::import::privacy::hidden(vault,&meta)
            && field("type") == "session-excerpt" && field("date") == r.5 && field("project") == r.8
            && field("project_root") == r.12 && field("status") == r.3
            && (field("project_evidence")!="true" || project_ctx.is_some_and(|c|c.matches_rule(&r.8,&r.12)))
            && !project_ctx.is_some_and(|ctx| !ctx.project_root.is_empty() && !r.12.is_empty()
                && ctx.project_name.eq_ignore_ascii_case(&r.8) && !ctx.matches_doc(&r.8,&r.12))
            && in_force(&meta, &crate::ops::effective_today().to_string())
            && !is_secret_page(&zones::canon(vault, &r.0), &meta) && !crate::kb::is_kb_rel(vault,&r.0)
            && crate::markdown::parse_page_turns(&meta,&raw).iter().any(|t| !t.is_digest_bullet && !t.is_refusal
                && t.ans_line == r.10 && t.hm == r.1 && t.ask_raw == r.11 && t.ans_raw == r.9)
            && (r.8.is_empty() || r.8 == "general" || projects.iter().all(|p| *p == r.8.to_lowercase()))
            && (scope_rel.is_empty() || r.0 == scope_rel || r.0.starts_with(&format!("{scope_rel}/")))).then_some(r)
    }).collect();
    if rows.is_empty() {
        // A quoted field in a paraphrase is not a verbatim historical question. Stay within the named project/day.
        if embed::dialogue_enabled() && projects.len() == 1 && requested_project(query).as_ref() == projects.first()
            && !HISTORY_CTX_RE.is_match(&query[..m0.start()]) && !is_question_text(quoted) {
            let mut check = con.prepare("SELECT t.day FROM turns t JOIN docs_meta d USING(rid)
                WHERE t.project=?1 COLLATE NOCASE AND instr(t.ask_norm,?2)>0 AND t.is_refusal=0 AND t.is_digest=0
                AND d.tier<>'dead' AND d.kb_kind='' AND d.status<>'superseded'").ok()?;
            let found = check.query_map(params![projects[0],q_norm], |r| r.get::<_,String>(0)).ok()?
                .flatten().any(|day| doc_matches_exact_query_day(&day,&days));
            if found { return None; }
        }
        return Some(RecallResult { confidence: "none".into(), stats: stats.clone(), history_matches: Some(0), ..Default::default() });
    }
    let (verified, incomplete): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| {
        if !projects.iter().all(|p| *p == r.8.to_lowercase()) { return false; }
        if let Some(ctx) = project_ctx {
            if !ctx.matches_doc(&r.8,&r.12) || (!ctx.project_root.is_empty() && r.12.is_empty()) { return false; }
        }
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
    let hits = rows.into_iter().take(limit).enumerate().map(|(idx, r)| RecallHit {
        rel: r.0, identifier: None, tier: r.2, status: r.3, doc_type: r.4, date: r.5, title: r.6, how: r.7,
        score: 100.0, conflict: None, generated_answer: None,
        snippets: vec![SnippetLine {
            line: r.10, end_line: None,
            text: format!("{label}{}", single_line_clean(&r.9, if idx == 0 { RANK1_ANS_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS })),
        }],
        score_breakdown: None,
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

fn identifier_line(vault: &Path, rel: &str, id: &str, preferred: usize, query: &str) -> Option<SnippetLine> {
    let raw = fs::read_to_string(vault.join(rel)).ok()?;
    let (meta, body) = split_frontmatter(&raw);
    if is_secret_page(&zones::canon(vault, rel), &meta) || crate::import::privacy::hidden_page(vault,&meta,&raw)
        || crate::markdown::restricted_excerpt(&meta) { return None; }
    let offset = raw.lines().count() - body.lines().count();
    let skipped = corrected_lines(&raw,query);
    let (line, content, pos) = body.lines().enumerate()
        .filter(|(i,_)| !skipped.contains(&(offset+i+1)))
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
    recall_view(vault, con, query, scope_rel, slots, lines_budget, refresh_first, gate, project_ctx, false)
}

pub(crate) fn recall_view(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, slots: (usize, usize),
    lines_budget: usize, refresh_first: bool, gate: bool, project_ctx: Option<&RecallProjectCtx>, evidence: bool,
) -> RecallResult {
    recall_view_opts(vault, con, query, scope_rel, slots, lines_budget, refresh_first, gate, project_ctx, evidence, true)
}

pub(crate) fn recall_view_opts(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, slots: (usize, usize),
    lines_budget: usize, refresh_first: bool, gate: bool, project_ctx: Option<&RecallProjectCtx>, evidence: bool, use_models: bool,
) -> RecallResult {
    let mut result = recall_with_models(vault, con, query, scope_rel, slots, lines_budget, refresh_first, gate, project_ctx, use_models);
    if use_models && gate && scope_rel.is_empty() && slots.0 >= 2 && lines_budget > 0 && result.history_matches.is_none()
        && result.conflict.is_none() && !result.hits.is_empty() && !embed::remote_embedding_configured()
    {
        let trimmed = query.trim();
        if trimmed.chars().count() <= 240 && !trimmed.contains("://") && !HISTORY_QUOTE_RE.is_match(trimmed)
            && crate::tokenize::literal_upper_identifiers(trimmed).is_empty()
        {
            if let Some((first, second)) = linked_clauses(trimmed) {
                // A reply to the entire query is primary. Never defer a possible correction or a partial match.
                let head = &result.hits[0];
                if evidence && result.whole_question && !result.partial && !CURRENT_DECISION_RE.is_match(trimmed)
                    && !wants_prior_answer(trimmed) && head.conflict.is_none()
                    && head.snippets.iter().any(|s| s.text.starts_with("**答**") || s.text.starts_with("**A**"))
                    && !head.snippets.iter().any(|s| s.text.starts_with("(superseded")) {
                    result.deferred_link = true;
                } else {
                    complete_linked_question(vault, con, first, second, project_ctx, slots.0, &mut result);
                }
            }
        }
    }
    result
}

fn linked_clauses(query: &str) -> Option<(&str, &str)> {
    let body = query.trim_end_matches(['?', '？']);
    let (left, right) = if let Some((i, sep)) = body.match_indices(['?', '？']).next() {
        query.split_at(i + sep.len())
    } else {
        let i = query.find("，为什么").or_else(|| query.find("，为何"))?;
        (&query[..i], &query[i + '，'.len_utf8()..])
    };
    (!right.trim_end_matches(['?', '？']).contains(['?', '？'])).then_some((left.trim(), right.trim()))
}

// A second question can omit its subject. Borrow only words present in both the first
// question and its cited answer, not arbitrary text from the retrieved document.
fn complete_linked_question(
    vault: &Path, con: &mut Connection, first: &str, second: &str,
    project: Option<&RecallProjectCtx>, capacity: usize, result: &mut RecallResult,
) {
    // A second subject may need a source outside the first answer's project.
    result.focus = None;
    let full_query = format!("{first} {second}");
    let left = analyze_query(first);
    let right = analyze_query(second);
    if left.content_tokens.len() < 2 || right.content_tokens.len() < 2 { return; }
    let find = |db: &mut Connection, q: &str| {
        let r = recall_with_models(vault, db, q, "", (3, 3), 1, false, true, project, true);
        if r.conflict.is_some() || r.partial { return None; }
        r.hits.into_iter().find(|h| h.doc_type == "session-excerpt" && h.tier != "dead" && !h.snippets.is_empty())
    };
    let Some(mut a) = find(con, first) else { return; };
    let Some(support) = a.snippets.iter().find(|s| s.text.starts_with("**答**") || s.text.starts_with("**A**")) else { return; };
    let answer = fold_text(&support.text);
    let question = fold_text(first);
    let mut bridge = String::new();
    for token in &left.content_tokens {
        if !answer.contains(token) { continue; }
        let Some(start) = question.find(token) else { continue; };
        let mut phrase = token.to_owned();
        for ch in question[start + token.len()..].chars().take(12) {
            if !ch.is_alphanumeric() || !answer.contains(&format!("{phrase}{ch}")) { break; }
            phrase.push(ch);
        }
        if phrase.chars().count() > bridge.chars().count() { bridge = phrase; }
    }
    if bridge.is_empty() { return; }
    let Some(mut b) = find(con, &format!("{bridge} {second}")) else { return; };
    for hit in [&mut a, &mut b] {
        hit.snippets.retain(|s| s.text.starts_with("**答**") || s.text.starts_with("**A**"));
    }
    let Some(response) = b.snippets.first() else { return; };
    let evidence = fold_text(&response.text);
    let novel = right.content_tokens.iter().filter(|t| !left.content_tokens.contains(t)
        && evidence.contains(t.as_str())).take(2).count();
    if novel < 2 { return; }
    let shared_name = QUOTED_SUBJECT_RE.captures_iter(&answer).any(|caps| {
        caps.iter().skip(1).flatten().any(|m| m.as_str().chars().count() >= 3 && evidence.contains(m.as_str()))
    });
    let shared_terms = left.content_tokens.iter().filter(|t| bridge.contains(t.as_str())
        && evidence.contains(t.as_str())).take(2).count();
    if !evidence.contains(&bridge) && !shared_name && shared_terms < 2 { return; }

    // Keep the full-query head. Don't discard one half of an evidence pair to make room for the other.
    let needed = [&result.hits[0].rel, &a.rel, &b.rel].into_iter().collect::<HashSet<_>>().len();
    if needed > capacity { return; }
    let mut next = 1;
    for hit in [a,b] {
        if let Some(i) = result.hits.iter().position(|h| h.rel == hit.rel) {
            let previous = &mut result.hits[i];
            for s in hit.snippets {
                if let Some(seen) = previous.snippets.iter_mut().find(|seen| {
                    seen.line == s.line && s.text.starts_with(seen.text.trim_end_matches('…'))
                }) {
                    *seen = s;
                } else if !previous.snippets.iter().any(|seen| seen.line == s.line && seen.text.starts_with(s.text.trim_end_matches('…'))) {
                    previous.snippets.push(s);
                }
            }
            if i < next { continue; }
            result.hits.swap(next, i);
        } else {
            result.hits.insert(next, hit);
        }
        next += 1;
    }
    if let (Some(ctx), Some(logs)) = (project.filter(|c| !c.project_root.is_empty()), result.other_project_logs.as_mut()) {
        logs.clear();
        for hit in result.hits.iter().take(capacity) {
            if hit.doc_type == "session-excerpt" && hit.tier == "log" && hit.status == "imported" {
                if let Ok(root) = con.query_row("SELECT project_root FROM docs_meta WHERE rel=?1", [&hit.rel], |r| r.get::<_, String>(0)) {
                    if project::outside_request(ctx, &root, &full_query) {
                        logs.insert(hit.rel.clone());
                    }
                }
            }
        }
    }
    result.hits.truncate(capacity);
    result.assoc.retain(|h| !result.hits.iter().any(|r| r.rel == h.rel));
    result.assoc.truncate(capacity - result.hits.len());
}

pub(crate) fn recall_lexical(vault: &Path, con: &mut Connection, query: &str, limit: usize) -> RecallResult {
    recall_with_models(vault, con, query, "", (limit, DIRECT_FIRST), 1, false, false, None, false)
}

// Remove question framing, never substantive words, from a trigger and a request.
// The subject of a possessive follow-up must also occur in the actual rule.
static REQUEST_FRAME: Lazy<Regex> = Lazy::new(|| Regex::new(
    r"(?ix)(?P<plan>下一(?:步|阶段)|接下来|后续|今后|优先|将来|\b(?:next|future|priority|prioriti[sz]e)\b)
    |(?P<owner>我们的|咱们的|本项目的|\bour\b)
    |(?P<ask>(?:应该|应当|可以|需要|要|该)?(?:怎么样|怎么|如何|怎样|哪些|什么|哪一项)|\b(?:which|how|what)\b)
    |^(?:那么|请问|请帮我|帮我|请)|(?:呢|吗|呀)$|\b(?:we|do|can|should|would|please|the)\b"
).unwrap());
static RULE_CONSTRAINT: Lazy<Regex> = Lazy::new(|| Regex::new(
    r"(?i)[+-]?\d+(?:[./:\-]\d+)*(?:%|％)?|不要|不用|不能|不得|不再|禁止|避免|别|勿|不|没|无须|无需|\b(?:not|no|never|without|avoid)\b"
).unwrap());

struct RuleIntent {
    words: Vec<String>,
    constraints: Vec<String>,
    named: bool,
    plan: bool,
    owner: bool,
    ask: bool,
}

impl RuleIntent {
    fn parse(text: &str, project: &str) -> Self {
        let mut intent = Self { words: Vec::new(), constraints: Vec::new(), named: false, plan: false, owner: false, ask: false };
        let mut scoped = text.to_string();
        if !project.is_empty() {
            // A repository name embedded in an unrelated identifier is not a subject.
            let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
            for (pos, _) in text.match_indices(project) {
                if word(project.chars().next().unwrap()) && text[..pos].ends_with(word)
                    || word(project.chars().last().unwrap()) && text[pos+project.len()..].starts_with(word) { continue; }
                intent.named = true;
                scoped.replace_range(pos..pos+project.len(), " ");
                break;
            }
        }
        intent.constraints = RULE_CONSTRAINT.find_iter(&scoped).map(|m| m.as_str().to_string()).collect();
        let core = REQUEST_FRAME.replace_all(scoped.trim(), |cap: &regex::Captures<'_>| {
            intent.plan |= cap.name("plan").is_some();
            intent.owner |= cap.name("owner").is_some();
            intent.ask |= cap.name("ask").is_some();
            " "
        });
        intent.words = core.split_whitespace().map(str::to_string).collect();
        intent
    }

    fn rephrases(&self, trigger: &Self, rule: &str) -> bool {
        if trigger.words.is_empty() || (!self.ask && !self.plan)
            || !trigger.words.iter().all(|word| self.words.contains(word)) { return false; }
        let mut extra = self.words.iter().filter(|word| !trigger.words.contains(word));
        if let Some(subject) = extra.next() {
            return self.owner && self.ask && trigger.named && trigger.ask && extra.next().is_none()
                && subject.chars().count() >= 2 && rule.contains(subject);
        }
        // A short generic action needs both a project subject and a matching intent.
        let specific = trigger.words.iter().map(|w| w.chars().count()).sum::<usize>() >= 4;
        (specific || (self.named && trigger.named && self.plan && trigger.plan))
            && self.plan == trigger.plan
    }
}

struct Triggers {
    project: String,
    when: String,
    variants: Vec<(String, RuleIntent)>,
}

fn match_rule(source: &Path, norm: &str, q: &RuleIntent, project: &str, when: &str, value: &str) -> Option<&'static str> {
    // Cache only the parser's exact inputs. Each request still checks scope, the
    // current text, line number and validity on disk before consulting this cache.
    thread_local! {
        static PARSED: std::cell::RefCell<HashMap<std::path::PathBuf, Triggers>> = std::cell::RefCell::default();
    }
    PARSED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 256 { cache.clear(); }
        if cache.get(source).is_none_or(|s| s.when != when || s.project != project) {
            let variants = when.split(['|','｜']).map(|s| evidence_key(s).to_lowercase())
                .filter(|s| !s.is_empty() && s != project)
                .map(|s| { let intent = RuleIntent::parse(&s,project); (s,intent) }).collect();
            cache.insert(source.to_owned(),Triggers { project: project.to_owned(), when: when.to_owned(), variants });
        }
        let mut best = None;
        for (text,trigger) in &cache.get(source)?.variants {
            if text == norm { return Some("exact"); }
            if q.constraints != trigger.constraints { continue; }
            if text.chars().count() >= 4 && norm.contains(text) { best = Some("contained"); }
            else if best.is_none() && q.rephrases(trigger,value) { best = Some("rephrased"); }
        }
        best
    })
}

// Confirm all variants against the current page. The indexed slot is a truncated prefix.
fn project_rules(vault: &Path, con: &Connection, ctx: &RecallProjectCtx, query: &str, trace: &mut RuleTrace,
    reference: Option<&mut project::Focus>) -> Vec<RecallHit> {
    let norm = evidence_key(query).to_lowercase();
    if norm.is_empty() { return Vec::new(); }
    let name = ctx.project_name.to_lowercase();
    let q = RuleIntent::parse(&norm, &name);
    if q.words.is_empty() { trace.filtered.insert("no_subject",1); return Vec::new(); }
    let root_filter = if cfg!(windows) { "?1 IS NOT NULL" } else { "f.project_root IN (?1,'')" };
    let Ok(mut stmt) = con.prepare_cached(&format!(
        "SELECT f.rel,f.entity,f.project_root,f.value,f.line_no,d.date,d.title_raw
         FROM memory_facts f JOIN docs_meta d ON d.rel=f.rel
         WHERE f.fact_kind='guardrail' AND f.scope='project' AND {root_filter} AND f.status='active'
           AND d.status='active' AND d.doc_type='guardrail' AND d.scope='project'
         ORDER BY length(f.slot) DESC, f.day DESC, f.fact_id DESC"
    )) else { trace.filtered.insert("query_failed", 1); return Vec::new(); };
    let Ok(rows) = stmt.query_map([&ctx.project_root], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
        r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,usize>(4)?,
        r.get::<_,String>(5)?,r.get::<_,String>(6)?))) else { trace.filtered.insert("query_failed", 1); return Vec::new(); };
    let today = crate::ops::effective_today().to_string();
    let mut rules = Vec::new();
    // Keep a design statement separate from both triggered rules and observed results.
    let topic: HashSet<_> = reference.as_ref().map(|_|project::terms(query).into_iter().collect()).unwrap_or_default();
    let mut references=Vec::new();
    for row in rows {
        let Ok((rel,project,root,value,line,date,title)) = row else {
            *trace.filtered.entry("query_failed").or_default() += 1; continue;
        };
        if !ctx.matches_rule(&project, &root) { continue; }
        trace.checked += 1;
        let Ok(raw) = zones::normalize_inside_vault(vault, &rel).and_then(|path| fs::read_to_string(path).map_err(|e| e.to_string())) else {
            *trace.filtered.entry("unreadable").or_default() += 1; continue;
        };
        let (meta, body) = split_frontmatter(&raw);
        if meta.get("status").is_none_or(|s| s != "active") || !in_force(&meta, &today)
            || is_secret_page(&zones::canon(vault, &rel), &meta)
            || meta.get("project") != Some(&project) || meta.get("project_root").map_or("", String::as_str) != root
            || meta.get("type").is_none_or(|s| s != "guardrail")
            || crate::markdown::page_scope(&zones::canon(vault, &rel), &meta) != "project"
            || !line.checked_sub(1).and_then(|n| raw.lines().nth(n)).is_some_and(|s|
                ["- 正确规则：", "- Rule:", "- 现在：", "- Now:"].iter().any(|prefix|
                    s.trim().strip_prefix(prefix).is_some_and(|text| text.trim() == value)))
        { *trace.filtered.entry("invalid_source").or_default() += 1; continue; }
        trace.valid += 1;
        let when = meta.get("when").map(String::as_str).filter(|s| !s.is_empty()).or_else(|| body.lines().find_map(|line|
            line.trim().strip_prefix("- 触发场景：").or_else(|| line.trim().strip_prefix("- Trigger:"))));
        if when.is_none() && topic.len() >= 4 && value.chars().count() <= 360
            && !value.contains(['<', '>', '\r', '\n']) && !meta.contains_key("superseded_by")
            && !meta.contains_key("replaced_by") && !corrected_lines(&raw, query).contains(&line)
            && !crate::redact::is_outbound_secret_page(&zones::canon(vault, &rel), &meta)
            && !crate::redact::contains_raw_secret(&value) && !crate::markdown::pending_evidence(&value)
            && !crate::import::privacy::hidden_page(vault,&meta,&raw) {
            let lower=value.to_lowercase();
            let overlap=topic.iter().filter(|s|lower.contains(s.as_str())).count();
            if overlap>=4 {
                references.push((overlap,rel.clone(),SnippetLine {line,end_line:None,text:redact(&value)},root.is_empty()));
            }
        }
        let Some(channel) = when.and_then(|w| match_rule(&vault.join(&rel), &norm, &q, &name, w, &value.to_lowercase())) else {
            *trace.filtered.entry("no_trigger").or_default() += 1; continue;
        };
        let rule = redact(&value);
        let when_s = when.unwrap_or("");
        let en = !value.chars().any(crate::tokenize::is_cjk) && !when_s.chars().any(crate::tokenize::is_cjk);
        let how = redact(&crate::ops::format_guardrail_with_when(&value, when_s, en));
        rules.push(RecallHit { rel, tier: "rule".into(), status: "active".into(), doc_type: "guardrail".into(),
            date, title, how, snippets: vec![SnippetLine {line, end_line: None, text: rule}],
            score: 0.0, conflict: None, identifier: None, generated_answer: None,
            score_breakdown: Some(ScoreBreakdown { guardrail_fast_lane: channel != "rephrased", rule_match: Some(channel), ..Default::default() }) });
    }
    if let Some(f)=reference {
        references.sort_by_key(|item|std::cmp::Reverse(item.0));
        if let Some((n,rel,snip,legacy))=references.first() {
            // A name-only legacy record cannot settle which of two checkouts it describes.
            if references.get(1).is_none_or(|item|item.0 < *n) && (!legacy || con.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM docs_meta WHERE project=?1 COLLATE NOCASE
                  AND project_root<>'' AND project_root<>?2)",
                params![ctx.project_name,ctx.project_root], |r|r.get::<_,bool>(0)).unwrap_or(false)) {
                f.reference=Some((rel.clone(),snip.clone()));
            }
        }
    }
    rules.sort_by_key(|h| match h.score_breakdown.as_ref().and_then(|bd| bd.rule_match) {
        Some("exact") => 0, Some("contained") => 1, _ => 2,
    });
    rules
}

pub(crate) fn private_query(query: &str, ctx: Option<&RecallProjectCtx>) -> bool {
    crate::import::has_no_capture_marker(query)
        || crate::redact::is_outbound_secret_page(query, &split_frontmatter(query.trim()).0)
        || ctx.is_some_and(|c| crate::import::excluded_project(&c.project_root))
}

pub(crate) fn recall_with_models(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, slots: (usize, usize),
    lines_budget: usize, refresh_first: bool, gate: bool, project_ctx: Option<&RecallProjectCtx>, use_models: bool,
) -> RecallResult {
    let stats = if refresh_first {
        match index::refresh(vault, con, false) {
            Ok(stats) => stats,
            Err(e) => {
                eprintln!("lmemory: index refresh failed: {e}");
                return RecallResult { confidence: "none".into(), unseen_note: Some("index refresh failed".into()), ..Default::default() };
            }
        }
    } else { RefreshStats::default() };
    // Apply the original privacy decision to every derived clause, before unwrapping.
    let rank = || rank_memory(vault, con, query, scope_rel, slots, lines_budget, gate, project_ctx, use_models, true, stats, None);
    let mut result = if embed::remote_embedding_configured() && private_query(query, project_ctx) {
        crate::config::without_query_log(rank)
    } else { rank() };
    if !result.assoc.is_empty() {
        result.assoc.retain(|h| {
            !h.rel.starts_with(&format!("{}/", zones::experience_rel(vault)))
                && !h.rel.starts_with(&format!("{}/", zones::skills_rel(vault)))
                && !crate::route::hit_belongs_to_other_project(vault, &h.rel, query, project_ctx, true)
        });
    }
    if result.history_matches.is_some() {
        if let Some(first) = result.hits.first() {
            if let Some(head) = result.relations.replacement_head(con, vault, &first.rel).filter(|r|
                !crate::route::hit_belongs_to_other_project(vault,r,query,project_ctx,false)) {
                result.unseen_note = Some(format!("Historical answer only. A later correction is recorded in {head}."));
            }
        }
        return result;
    }
    if let Some(ctx) = project_ctx.filter(|_| slots.0 > 0 && (scope_rel.is_empty() || scope_rel == zones::guardrails_rel(vault)
        || scope_rel == zones::real(vault, "01 项目")) && !HISTORY_QUOTE_RE.is_match(query) && !wants_prior_answer(query)) {
        let reference = result.focus.as_mut().filter(|_|result.project_report.is_some());
        let mut rules = project_rules(vault, con, ctx, query, &mut result.rule_trace,reference);
        let direct = rules.iter().take_while(|r| r.score_breakdown.as_ref().is_some_and(|b| b.guardrail_fast_lane)).count();
        for rule in &mut rules {
            let Some(channel) = rule.score_breakdown.as_ref().and_then(|bd| bd.rule_match) else { continue; };
            result.rule_trace.matches.push((rule.rel.clone(), channel));
            if let Some(hit) = result.hits.iter().find(|h| h.rel == rule.rel) {
                rule.score = hit.score;
                rule.generated_answer = hit.generated_answer.clone();
                if let Some(existing) = &hit.score_breakdown {
                    rule.score_breakdown = Some(ScoreBreakdown {
                        guardrail_fast_lane: channel != "rephrased", rule_match: Some(channel), ..existing.clone()
                    });
                }
            }
        }
        let rephrased = rules.len() - direct;
        if rephrased > 0 {
            let reason = if direct > 0 || result.whole_question || result.hits.iter().any(|h| h.generated_answer.is_some()) {
                Some("exact_evidence")
            } else if rephrased > 1 { Some("ambiguous") }
            else if !result.missing_identifiers.is_empty() || result.asked_lead
                || result.refusal_reasons.iter().any(|r| matches!(r.gate_code, "hard_unseen_proper" | "unseen_entities" | "stale_hits_dropped"))
            { Some("missing_evidence") }
            else { None };
            if let Some(reason) = reason {
                result.rule_trace.filtered.insert(reason, rephrased);
                rules.truncate(direct);
            } else if result.hits.len() + result.assoc.len() >= slots.0
                && !result.hits.iter().any(|h| h.rel == rules[0].rel)
                && !result.assoc.iter().any(|h| h.rel == rules[0].rel) {
                result.supplemental_rule = rules.pop();
            }
        }
        if !rules.is_empty() {
            let same_head = result.hits.first().is_some_and(|h| h.rel == rules[0].rel);
            result.hits.retain(|h| !rules.iter().any(|r| r.rel == h.rel));
            result.assoc.retain(|h| !rules.iter().any(|r| r.rel == h.rel));
            rules.append(&mut result.hits);
            if direct > 0 {
                rules.truncate(slots.0);
                result.assoc.truncate(slots.0 - rules.len());
            }
            result.hits = rules;
            if direct > 0 || !same_head {
                result.confidence = if direct > 0 { "high" } else { "low" }.into();
                result.partial = false;
                result.whole_question = false;
            }
        }
    }
    if slots.0 >= 2 && wants_prior_answer(query) {
        static RULE_SUBJECT: Lazy<Regex> = Lazy::new(|| Regex::new(
            r"(?i)规则|约定|要求|规定|决策|决定|政策|怎么定|如何定|\b(?:rules?|polic(?:y|ies)|decisions?|requirements?)\b"
        ).unwrap());
        let seek_rule = RULE_SUBJECT.is_match(query) || scope_rel == zones::guardrails_rel(vault);
        let mut chains = result.hits.iter().enumerate().filter(|(i,h)| (*i == 0 || seek_rule)
            && h.doc_type == "guardrail" && h.status == "active").filter_map(|(i,h)|
                historical_rule(vault,con,query,h,&result.relations).map(|past| (i,past)));
        if let (Some((idx,past)),None) = (chains.next(),chains.next()) {
            result.hits[..=idx].rotate_right(1);
            let current = &result.hits[0];
            result.conflict = Some(ConflictInfo {
                newer: current.rel.clone(), newer_day: current.date.clone(),
                older: past.rel.clone(), older_day: past.date.clone(),
                reason: "historical_replacement", sure: true, reorder: false,
            });
            result.hits.retain(|h| h.rel != past.rel);
            result.hits.insert(0,past);
            result.hits.truncate(slots.0);
            result.assoc.truncate(slots.0 - result.hits.len());
            result.confidence = "low".into();
            return result;
        }
    }
    resolve_evidence(vault, con, query, project_ctx, &mut result);
    result
}

// A dated request can inspect a verified predecessor, never a generic dead-page hit.
fn historical_rule(vault: &Path, con: &Connection, query: &str, current: &RecallHit, relations: &associate::Relations) -> Option<RecallHit> {
    let (days,_) = extract_query_date_cues(query);
    let [(Some(year), month, day)] = days.as_slice() else { return None; };
    let day = chrono::NaiveDate::from_ymd_opt(*year as i32,*month as u32,*day as u32)?;
    static TIME: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?-u:\b)(\d{1,2}:\d{2})(?-u:\b)").unwrap());
    let minute = TIME.find(query).map(|m| parse_hm_minutes(m.as_str())).unwrap_or(Some(1439))?;
    let active_by = |meta: &std::collections::BTreeMap<String,String>| -> Option<bool> {
        if let Some(stamp) = meta.get("written_at") {
            let t = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
            return Some((t.date_naive(),parse_hm_minutes(&t.format("%H:%M").to_string())?) <= (day,minute));
        }
        let written = chrono::NaiveDate::parse_from_str(meta.get("date")?,"%Y-%m-%d").ok()?;
        if written == day && minute != 1439 { return None; }
        Some(written <= day)
    };
    if active_by(&relations.source(vault,&current.rel)?.meta)? { return None; }
    let mut child = current.rel.clone();
    for _ in 0..32 {
        let (parents,_) = relations.verified_sides(con,vault,&child);
        let [parent] = parents.as_slice() else { return None; };
        let source = relations.source(vault,parent)?;
        let (meta,raw) = (&source.meta,&source.raw);
        let canon = zones::canon(vault,parent);
        if meta.get("type")? != "guardrail" || meta.get("status")? != "superseded"
            || !crate::markdown::model_source_allowed(&canon,meta,false) { return None; }
        if !active_by(meta)? { child = parent.clone(); continue; }
        if relations.replacement_head(con,vault,parent)? != current.rel
            || !crate::markdown::in_valid_window(meta.get("valid_from").map_or("",String::as_str),
                meta.get("invalid_at").map_or("",String::as_str),&day.to_string()) { return None; }
        let (line,rule) = raw.lines().enumerate().find_map(|(i,s)| ["- 正确规则：", "- Rule:", "- 现在：", "- Now:"]
            .iter().find_map(|prefix| s.trim().strip_prefix(prefix)).map(|r| (i+1,redact(r.trim()))))?;
        return Some(RecallHit {
            rel: parent.clone(), tier: "dead".into(), status: "superseded".into(), doc_type: "guardrail".into(),
            date: meta.get("date")?.clone(), title: redact(meta.get("title")?), how: rule.clone(), score: current.score,
            conflict: Some("historical".into()), identifier: None, generated_answer: None, score_breakdown: None,
            snippets: vec![SnippetLine { line, end_line: None, text: rule }],
        });
    }
    None
}

fn resolve_evidence(vault: &Path, con: &Connection, query: &str, ctx: Option<&RecallProjectCtx>, result: &mut RecallResult) {
    // A design reference is outside the ranked hits. Require proof it is still current.
    if let Some(focus) = &mut result.focus {
        focus.reference = focus.reference.take().filter(|(path, _)|
            result.relations.checked_sides(con, vault, path).is_some_and(|(_, newer)| newer.is_empty()));
    }
    let mut pages: Vec<_> = result.hits.iter().chain(&result.supplemental_rule).map(|h| (h.rel.clone(), h.tier.clone(), h.status.clone(), h.date.clone(), h.score))
        .chain(result.assoc.iter().map(|h| (h.rel.clone(), h.tier.clone(), h.status.clone(), String::new(), h.score))).collect();
    let prior = wants_prior_answer(query);
    let rule_terms = result.hits.get(1).filter(|h| h.doc_type == "guardrail" && ctx.is_some())
        .map_or(0, |h| result.query_tokens.iter().filter(|word| h.how.to_lowercase().contains(*word)).count());
    let visible = |i: usize, f: &crate::markdown::ExtractedFact| {
        if let Some(h) = result.hits.iter().chain(&result.supplemental_rule).nth(i) {
            h.how.contains(&f.value) || h.snippets.iter().any(|s| s.line <= f.line_no
                && f.line_no <= s.end_line.unwrap_or(s.line) && s.text.contains(&f.value))
        } else { result.assoc.iter().any(|a| a.rel == f.rel && a.how.contains(&f.value)) }
    };
    let Some(mut info) = associate::resolve_evidence_conflict(vault,con,&mut pages,
        (result.strong,rule_terms),&result.relations,visible) else { return; };
    let old = result.hits.iter().position(|h| h.rel == info.older);
    let new = result.hits.iter().position(|h| h.rel == info.newer);
    info.reorder &= !prior && !result.whole_question && old.is_some() && new.is_some();
    if let (Some(a),Some(b)) = (old,new) {
        if info.reorder { result.hits.swap(a,b); }
    }
    if info.reason == "applicable_rule" { return; }
    for h in result.hits.iter_mut().chain(&mut result.supplemental_rule) {
        if h.rel == info.older || h.rel == info.newer {
            h.conflict = Some(if !info.sure { "possible" } else if h.rel == info.newer { "newer" } else { "older" }.into());
            if !info.sure || h.rel == info.older { h.generated_answer = None; }
            h.snippets.retain(|s| !s.text.starts_with("prior replies: "));
        }
    }
    if !info.sure { result.confidence = "low".into(); }
    result.conflict = Some(info);
}

fn rank_memory(
    vault: &Path, con: &mut Connection, query: &str, scope_rel: &str, slots: (usize, usize),
    lines_budget: usize, gate: bool, project_ctx: Option<&RecallProjectCtx>, use_models: bool,
    allow_alignment: bool, stats: RefreshStats, vector_view: Option<&str>,
) -> RecallResult {
    let (limit, direct_limit) = slots;
    let scope_clean = scope_rel.replace('\\', "/").trim_matches('/').to_string();
    if gate {
        if let Some(hist) = try_historical_quoted_recall(con, vault, query, &scope_clean, &stats, project_ctx, limit) { return hist; }
    }

    let qa = analyze_query(query);
    let parts = separate_identifiers(&qa.cleaned, &qa.upper_identifiers);
    if gate && limit > 0 && !parts.is_empty() {
        let mut combined = RecallResult { stats, confidence: "none".into(), query_tokens: qa.raw_tokens, ..Default::default() };
        for (id, part_q) in parts {
            let part = recall_with_models(vault, con, &part_q, &scope_clean, slots, lines_budget, false, true, project_ctx, use_models);
            let mut matched = false;
            for mut k in part.kb {
                if let Some(ln) = identifier_line(vault, &k.rel, &id, 0, query) {
                    k.identifier = Some(id.clone()); k.snippets = vec![ln];
                    combined.kb.push(k); combined.kb_confidence = Some("low".into()); matched = true; break;
                }
            }
            if let Some(hit) = part.hits.into_iter().filter(|h| h.tier != "dead").find_map(|mut h| {
                let ln = identifier_line(vault, &h.rel, &id, h.snippets.last().map_or(0, |s| s.line), query)?;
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
        return RecallResult {
            confidence: "none".into(), stats,
            refusal_reasons: vec![RefusalReason { gate_code: "empty_query", detail: serde_json::Value::Null }],
            ..Default::default()
        };
    }

    let explicitly_asks_skeleton = explicitly_asks_project_skeleton(&qa.cleaned);
    let (exact_query_days, query_month_periods) = extract_query_date_cues(query);
    let dialogue = project_ctx.filter(|ctx| !ctx.history.is_empty() && embed::dialogue_enabled());
    let dated = dialogue.filter(|ctx| ctx.context_day.is_some() && exact_query_days.is_empty()
        && query_month_periods.is_empty() && requested_project(query).is_none_or(|p| p == ctx.project_name.to_lowercase()));
    let dated_rule = wants_prior_answer(query) && !HISTORY_QUOTE_RE.is_match(query);
    let history_project = if exact_query_days.len() == 1 && (HISTORY_CTX_RE.is_match(query) || dated_rule) {
        requested_project(query).or_else(|| project_ctx.filter(|_| dated_rule || embed::dialogue_enabled())
            .map(|ctx| ctx.project_name.to_lowercase()))
    } else { None };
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
    let under = |rel: &str, dir: &str| rel.strip_prefix(dir).is_some_and(|tail| tail.starts_with('/'));
    let in_scope = |rel: &str| {
        (scope_special || (!under(rel, &exp_dir) && !under(rel, &sk_dir)))
            && (scope_clean.is_empty() || rel == scope_clean || under(rel, &scope_clean))
    };

    // Apply project and date restrictions before any candidate budget is consumed.
    let today = crate::ops::effective_today().to_string();
    let restrictions = (|| -> rusqlite::Result<_> {
        let mut st = con.prepare_cached("SELECT d.rid,d.rel,d.scope,d.project,d.project_root,d.status,d.doc_type,
                  COALESCE(i.valid_from,''),COALESCE(i.invalid_at,'')
             FROM docs_meta d LEFT JOIN doc_inputs i ON i.rel=d.rel
             WHERE d.doc_type='guardrail' OR COALESCE(i.valid_from,'')<>'' OR COALESCE(i.invalid_at,'')<>''")?;
        let mut rows = st.query([])?;
        let mut blocked = HashSet::new();
        let mut excluded = HashSet::new();
        let mut unknown_proj_rids = HashSet::new();
        while let Some(row) = rows.next()? {
            let (rid, rel) = (row.get::<_,i64>(0)?, row.get::<_,String>(1)?);
            let (from, until) = (row.get::<_,String>(7)?,row.get::<_,String>(8)?);
            let rule = row.get::<_,String>(6)? == "guardrail";
            let active_rule = !rule || row.get::<_,String>(5)? == "active";
            let valid_win = crate::markdown::in_valid_window(&from,&until,&today);
            let project_rule = rule && row.get::<_,String>(2)? != "global";
            let unknown_proj = project_rule && project_ctx.is_none();
            let wrong_project = match project_ctx {
                Some(ctx) => project_rule && !ctx.matches_rule(&row.get::<_,String>(3)?,&row.get::<_,String>(4)?),
                None => project_rule,
            };
            if unknown_proj && active_rule && valid_win {
                unknown_proj_rids.insert(rid);
            }
            if !valid_win || !active_rule || wrong_project {
                blocked.insert(rid);
                excluded.insert(rel);
            }
        }
        Ok((blocked,excluded,unknown_proj_rids))
    })();
    let (blocked,excluded,unknown_proj_rids) = match restrictions {
        Ok(r) => r,
        Err(e) => {
            eprintln!("lmemory: cannot check page policy: {e}");
            return RecallResult { confidence: "none".into(), stats, ..Default::default() };
        }
    };
    let project_context_unknown_excluded = if !unknown_proj_rids.is_empty() {
        fts_or_query(&qa.content_tokens).and_then(|q_or| {
            let mut st = con.prepare_cached("SELECT rowid FROM docs_fts WHERE docs_fts MATCH ?1").ok()?;
            let cnt = st.query_map([q_or], |r| r.get::<_, i64>(0)).ok()?
                .flatten().filter(|rid| unknown_proj_rids.contains(rid)).count();
            Some(cnt)
        }).unwrap_or(0)
    } else { 0 };

    let symbol = bare_symbol(&qa.cleaned);
    let alignment_limit = if embed::intent_enabled() { 4096 } else if embed::budget_rerank() { 512 } else { 320 };
    let alignable = allow_alignment && gate && use_models && embed::align_questions() && !symbol && scope_clean.is_empty()
        && qa.upper_identifiers.is_empty() && exact_query_days.is_empty() && query_month_periods.is_empty()
        && (qa.content_tokens.len() >= 2 || (embed::dialogue_enabled() && !qa.content_tokens.is_empty()
            && qa.cleaned.contains(char::is_whitespace)))
        && (6..=alignment_limit).contains(&qa.cleaned.chars().count());
    // A short literal follow-up need not qualify for the multilingual encoder.
    let exact_dialogue = project_ctx.filter(|ctx| !ctx.history.is_empty()
        && crate::config::env_flag_on("LMEMORY_DIALOGUE", false));
    let check_exact = exact_dialogue.is_some() && gate && allow_alignment && use_models && scope_clean.is_empty()
        && !symbol && exact_query_days.is_empty() && query_month_periods.is_empty() && !qa.norm.is_empty();
    let verbatim_ask = (alignable || check_exact) && con.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns t JOIN docs_meta dm USING(rid) WHERE t.ask_norm=?1
            AND t.is_refusal=0 AND t.is_digest=0 AND dm.doc_type='session-excerpt'
            AND dm.tier<>'dead' AND dm.kb_kind='' AND dm.status<>'superseded')",
        [&qa.norm], |r| r.get::<_,bool>(0)).unwrap_or(false);
    let questions = if alignable && !verbatim_ask {
        similar_questions(con, &qa.cleaned, project_ctx, &blocked)
    } else if dialogue.is_some() && check_exact && !verbatim_ask && qa.upper_identifiers.is_empty()
        && (4..=192).contains(&qa.cleaned.chars().count()) {
        // A one-word ellipsis is too weak on its own. Keep only a verified continuation.
        let short = question_view(con, &qa.cleaned, project_ctx, false, &blocked);
        if short.link.is_some() { short } else { QuestionMatches::default() }
    } else { QuestionMatches::default() };
    let continuity = exact_dialogue.filter(|_| verbatim_ask).and_then(|ctx| continued_exact(con, ctx, &qa.norm, &qa.cleaned));
    let link = continuity.as_ref().or(questions.link.as_ref());
    let aligned = questions.aligned;
    let has_question_scores = !questions.ranks.is_empty();

    // On a well-separated parallel question, defer the expensive passage scan.
    let private_query = embed::remote_embedding_configured() && crate::config::no_query_log();
    let q_vec = if use_models && !private_query && aligned.is_none() { embed::embed_query(vector_view.unwrap_or(&passage_query.cleaned)) } else { None };
    let has_vectors = q_vec.is_some();
    let mut passage_hits: HashMap<i64, PassageHit> = HashMap::new();
    let mut best_passage_by_rid: HashMap<i64, PassageHit> = HashMap::new();
    let mut semantic_rank = HashMap::new();
    let mut doc_sem_max: HashMap<i64, f32> = HashMap::new();
    let mut turn_sem_map: HashMap<(i64, usize), f32> = HashMap::new();
    let mut bg_sem: f32 = 0.0;
    let mut lead_rank = HashMap::new();

    if let Some(ref qv) = q_vec {
        let mut all_sims = Vec::new();
        // Original parent recall and focused window retrieval have independent candidate budgets.
        let focused = embed::focused_query(qv);
        let mut lists = [Vec::new(), Vec::new(), Vec::new()];
        let mut leads = Vec::new();
        let scan = con.prepare_cached("SELECT unit_id,rid,vec,unit_kind,turn_idx FROM temp.hot_vectors WHERE model=?1 AND dim=?2")
            .or_else(|_| con.prepare_cached(&format!("SELECT * FROM ({}) WHERE model=?1 AND dim=?2", index::VECTOR_ROWS)));
        if let Ok(mut stmt) = scan {
            if let Ok(mut rows) = stmt.query(params![embed::model_tag(), qv.len()]) {
                while let Ok(Some(row)) = rows.next() {
                    let (Ok(pid), Ok(rid), Ok(rusqlite::types::ValueRef::Blob(blob)), Some(kind), Ok(tidx)) = (
                        row.get::<_, i64>(0), row.get::<_, i64>(1), row.get_ref(2),
                        row.get_ref(3).ok().and_then(|v| v.as_str().ok()), row.get::<_, usize>(4),
                    ) else { continue; };
                    // Calibrate against the full vector distribution. Restricted entries
                    // contribute no evidence and never consume a retrieval slot.
                    let sim = embed::cosine_i8(qv, blob);
                    if kind == "lead" {
                        if let Some(v) = &focused {
                            leads.push((embed::cosine_i8(v,blob),rid,tidx,sim));
                        }
                        continue;
                    }
                    if kind == "question" { continue; }
                    let window = kind == "answer";
                    if !window { all_sims.push(sim); }
                    if sim >= 0.58 {
                        if !window { lists[0].push((sim, pid, rid, sim)); }
                        if let Some(v) = &focused {
                            lists[1 + usize::from(window)].push((embed::cosine_i8(v, blob), pid, rid, sim));
                        } else if window { lists[2].push((sim, pid, rid, sim)); }
                    }
                    if blocked.contains(&rid) { continue; }
                    let best = doc_sem_max.entry(rid).or_insert(0.0);
                    *best = best.max(sim);
                    if window || matches!(kind, "turn" | "digest") {
                        let te = turn_sem_map.entry((rid, tidx)).or_insert(0.0);
                        *te = te.max(sim);
                    }
                }
            }
        }
        if all_sims.len() >= 4 {
            let mid = all_sims.len() / 2;
            bg_sem = *all_sims.select_nth_unstable_by(mid, f32::total_cmp).1;
        }
        leads.sort_unstable_by(|a,b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for (rank, &(_, rid, tidx, sim)) in leads.iter().enumerate().filter(|(_,(_,rid,_,_))| !blocked.contains(rid)).take(48) {
            lead_rank.insert((rid,tidx),rank);
            if sim > 0.76 && sim-bg_sem > 0.035 {
                let prev = semantic_rank.entry(rid).or_insert(rank);
                *prev = (*prev).min(rank);
            }
        }
        let by_score = |a: &(f32, i64, i64, f32), b: &(f32, i64, i64, f32)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        if let Ok(mut stmt) = con.prepare("SELECT passage_id,rid,line_start,line_end,text_raw,unit_kind,turn_idx FROM passages WHERE passage_id=?1") {
            for (channel, list) in lists.iter_mut().enumerate() {
                let width = 80 + list.iter().filter(|(_,_,rid,_)| blocked.contains(rid)).count();
                if list.len() > width {
                    list.select_nth_unstable_by(width, by_score);
                    list.truncate(width);
                }
                list.sort_unstable_by(by_score);
                for (rank, &(_, pid, rid, sim)) in list.iter().enumerate().filter(|(_,(_,_,rid,_))| !blocked.contains(rid)).take(80) {
                    let hit = match passage_hits.entry(pid) {
                        std::collections::hash_map::Entry::Occupied(h) => h.into_mut(),
                        std::collections::hash_map::Entry::Vacant(h) => {
                            let Ok(ph) = stmt.query_row([pid], passage_row) else { continue };
                            h.insert(ph)
                        }
                    };
                    hit.sem_cos = sim;
                    if sim >= 0.76 && sim - bg_sem >= 0.035 {
                        let weight = if channel == 0 && focused.is_some() { 0.45 } else { 1.0 };
                        hit.fusion += weight * reciprocal(rank);
                        let prev = semantic_rank.entry(rid).or_insert(rank);
                        *prev = (*prev).min(rank);
                    }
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
            "SELECT p.passage_id,p.rid,p.line_start,p.line_end,p.text_raw,p.unit_kind,p.turn_idx,
                    -bm25(passages_fts, 3.0, 2.0, 1.2) AS sc
             FROM passages_fts JOIN passages p ON p.passage_id = passages_fts.rowid
             WHERE passages_fts MATCH ?1 AND p.is_refusal = 0 ORDER BY sc DESC,p.passage_id",
        ) {
            if let Ok(rows) = stmt.query_map(params![&fts_q], |r| Ok((passage_row(r)?,r.get::<_, f64>(7)?))) {
                for (rank, (ph, score)) in rows.flatten().enumerate().filter(|(_,(p,_))| !blocked.contains(&p.rid)).take(90) {
                    let entry = passage_hits.entry(ph.pid).or_insert(ph);
                    entry.fts_score = score.max(0.0);
                    entry.fusion += reciprocal(rank);
                }
            }
        }
    }

    if use_models && embed::rerank_enabled() && !passage_hits.is_empty() {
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

    // Overlap must not award more votes to a long answer just because it has more chunks.
    let mut turn_fusion = HashMap::<(i64, usize), f64>::new();
    let mut windows = HashMap::<(i64, usize), PassageHit>::new();
    let passage_rank = |ph: &PassageHit| ph.fusion * 48.0 + ph.fts_score + (ph.sem_cos as f64 - 0.76).max(0.0) * 220.0;
    for ph in passage_hits.into_values() {
        let better = |prev: &PassageHit| (passage_rank(&ph), -ph.pid) > (passage_rank(prev), -prev.pid);
        if let Some(turn) = ph.turn {
            let key = (ph.rid, turn);
            let best = turn_fusion.entry(key).or_default();
            *best = best.max(ph.fusion);
            if ph.window && windows.get(&key).is_none_or(better) { windows.insert(key, ph.clone()); }
        }
        if best_passage_by_rid.get(&ph.rid).is_none_or(better) {
            best_passage_by_rid.insert(ph.rid, ph);
        }
    }

    let mut best_turn_by_rid: HashMap<i64, TurnMatch> = HashMap::new();
    // Score each turn once, after the page, passage and turn candidate sets have been merged.
    let mut turn_scores = HashMap::new();
    if let Some(fts_q) = fts_or_query(&fts_toks.iter().take(14).cloned().collect::<Vec<_>>()) {
        if let Ok(mut stmt) = con.prepare(
            "SELECT t.rid, t.turn_idx, -bm25(turns_fts, 6.0, 1.2) AS sc FROM turns_fts
             JOIN turns t ON t.turn_id = turns_fts.rowid
             WHERE turns_fts MATCH ?1 ORDER BY sc DESC, turns_fts.rowid",
        ) {
            if let Ok(rows) = stmt.query_map(params![fts_q], |r| Ok(((r.get::<_, i64>(0)?, r.get::<_, usize>(1)?), r.get::<_, f64>(2)?))) {
                turn_scores.extend(rows.flatten().filter(|((rid,_),_)| !blocked.contains(rid)).take(90));
            }
        }
    }
    if symbol {
        // Restrict to answer-side FTS matches before verifying the intact identifier boundary.
        if let Ok(mut stmt) = con.prepare("SELECT t.rid,t.turn_idx,t.ans_raw FROM turns_fts f
            JOIN turns t ON t.turn_id=f.rowid WHERE turns_fts MATCH ?1 AND t.is_digest=0 AND t.is_refusal=0") {
            let phrase = format!("ans_toks:\"{}\"",qa.cleaned);
            if let Ok(rows) = stmt.query_map([phrase], |r| Ok(((r.get::<_, i64>(0)?, r.get::<_, usize>(1)?), r.get::<_, String>(2)?))) {
                for (key, body) in rows.flatten() {
                    if identifier_position(&body, &qa.cleaned).is_some() { turn_scores.entry(key).or_insert(20.0); }
                }
            }
        }
    }
    if qa.norm.chars().count() >= 4 {
        let probe: String = qa.norm.chars().take(20).collect();
        let bound = next_prefix_bound(&probe);
        if let Ok(mut stmt) = con.prepare(
            "SELECT rid, turn_idx FROM turns WHERE ask_norm = ?1 OR (ask_norm >= ?2 AND ask_norm < ?3)",
        ) {
            if let Ok(rows) = stmt.query_map(params![qa.norm, probe, bound], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, usize>(1)?))) {
                for key in rows.flatten().filter(|(rid,_)| !blocked.contains(rid)).take(40) { turn_scores.entry(key).or_insert(20.0); }
            }
        }
    }

    if let Some(chain) = &continuity {
        turn_scores.entry(chain.key).or_insert(20.0);
    }
    let mut doc_base_scores: HashMap<i64, f64> = HashMap::new();
    if let Some(fts_q) = fts_or_query(&fts_toks.iter().take(16).cloned().collect::<Vec<_>>()) {
        if let Ok(mut stmt) = con.prepare("SELECT rowid, -bm25(docs_fts, 5.0, 4.5, 1.0) AS sc FROM docs_fts WHERE docs_fts MATCH ?1 ORDER BY sc DESC") {
            if let Ok(rows) = stmt.query_map(params![fts_q], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))) {
                for (rid, sc) in rows.flatten().filter(|(rid,_)| !blocked.contains(rid)).take(90) { doc_base_scores.insert(rid, sc.max(0.0)); }
            }
        }
    }
    for &(rid, _) in turn_scores.keys().chain(lead_rank.keys()).chain(questions.ranks.keys()) {
        doc_base_scores.entry(rid).or_insert(0.0);
    }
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
                let tset = term_set(&rtitle, false);
                if (!qa.norm.is_empty() && rname.contains(&qa.norm)) || qa.content_tokens.iter().any(|qt| tset.contains(qt.as_str())) {
                    doc_base_scores.insert(rrid, 10.0);
                }
            }
        }
    }

    let mut unverified_history = HashSet::new();
    if let Some(project) = &history_project {
        let mut scoped = HashMap::new();
        if let Ok(mut stmt) = con.prepare("SELECT rid,date,project,project_root,doc_type FROM docs_meta
            WHERE (project=?1 COLLATE NOCASE OR project IN ('', 'general')) AND tier<>'dead' AND kb_kind=''
              AND (doc_type='session-excerpt' OR (?2 AND doc_type='guardrail' AND status='active'))") {
            if let Ok(rows) = stmt.query_map(params![project,dated_rule], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,
                r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))) {
                for (rid, day, sp, root, kind) in rows.flatten() {
                    if project_ctx.is_some_and(|ctx| !ctx.project_root.is_empty() && !root.is_empty()
                        && !ctx.matches_doc(&sp,&root)) { continue; }
                    // The active source is the entry point for a historical rule.
                    // It can be newer than the day whose wording is requested.
                    if kind == "guardrail" {
                        if let Some(&score) = doc_base_scores.get(&rid) { scoped.insert(rid,score); }
                    } else if doc_matches_exact_query_day(&day, &exact_query_days) {
                        if *project != sp.to_lowercase() { unverified_history.insert(rid); }
                        scoped.insert(rid, doc_base_scores.get(&rid).copied().unwrap_or_default());
                    }
                }
            }
        }
        doc_base_scores = scoped;
    }

    // Global retrieval can miss a newly indexed project turn before its semantic
    // passages are ready. Add a bounded local candidate set without evicting any hit.
    let mut recent_subject=None;
    if let Some(ctx)=project_ctx.filter(|ctx|!ctx.project_root.is_empty() && scope_clean.is_empty()
        && exact_query_days.is_empty() && query_month_periods.is_empty() && history_project.is_none()
        && link.is_none() && aligned.is_none() && !symbol && !wants_prior_answer(query)
        && query.chars().count()<=160) {
        let names:HashSet<String>=PROPER_ASCII_WORD_RE.find_iter(query).map(|m|m.as_str())
            .filter(|s|s.len()>=4 && s.bytes().any(|b|b.is_ascii_uppercase())
                && !crate::tokenize::is_en_stopword(&s.to_lowercase()) && !s.eq_ignore_ascii_case(&ctx.project_name))
            .map(str::to_lowercase).collect();
        if !names.is_empty() {
            let candidates=(||->rusqlite::Result<Vec<(i64,usize)>>{
                let mut q=con.prepare_cached("SELECT d.rid,t.turn_idx,t.ask_raw,substr(t.ans_raw,1,1024)
                    FROM docs_meta d JOIN turns t ON t.rid=d.rid
                    WHERE d.project_root=?1 AND d.date=?2 AND d.status='imported' AND d.doc_type='session-excerpt'
                    AND t.is_refusal=0 AND t.is_digest=0 AND length(t.ans_raw)>=12
                    ORDER BY t.turn_id DESC LIMIT 64")?;
                let mut found=Vec::new();
                let mut rows=q.query(params![ctx.project_root,today])?;
                while let Some(r)=rows.next()? {
                    let rid=r.get::<_,i64>(0)?;
                    if blocked.contains(&rid){continue}
                    let ask=r.get::<_,String>(2)?;
                    if crate::redact::is_automated_prompt(strip_transport(&ask).trim()){continue}
                    let has_names=|text:&str|names.iter().all(|name|PROPER_ASCII_WORD_RE.find_iter(text)
                        .any(|m|m.as_str().eq_ignore_ascii_case(name)));
                    if has_names(&ask) && has_names(&r.get::<_,String>(3)?) {found.push((rid,r.get(1)?))}
                }
                Ok(found)
            })();
            if let Ok(matches)=candidates {
                if let [key]=matches.as_slice(){
                    doc_base_scores.entry(key.0).or_default();
                    recent_subject=Some(*key);
                }
            }
        }
    }
    let local_ctx = project_ctx.filter(|ctx| !ctx.project_root.is_empty() && scope_clean.is_empty()
        && gate && limit>0 && link.is_none() && aligned.is_none() && !symbol && !verbatim_ask
        && exact_query_days.is_empty() && query_month_periods.is_empty() && ctx.context_day.is_none()
        && !wants_prior_answer(query) && qa.upper_identifiers.is_empty()
        && !HISTORY_QUOTE_RE.is_match(query) && query.chars().count()<=512
        && !self::private_query(query, Some(ctx)) && !crate::config::strict_mode(vault));
    let local = local_ctx.filter(|_| qa.anchors.is_empty())
        .map(|ctx| project::candidates(vault,con,ctx,query,&blocked,&today).unwrap_or_else(|e| {
            eprintln!("lmemory: local project candidates unavailable: {e}");
            project::Matches::default()
        })).unwrap_or_default();
    // An indirect report may recover a missing page, but must not switch the winning turn
    // on a page already found by the normal lexical or semantic search.
    let recovered = local.outcome.filter(|(rid,_)| !doc_base_scores.contains_key(rid));
    let (paraphrase, alternative) = local_ctx.zip(q_vec.as_deref()).filter(|_| local.continuation.is_none()
        && local.outcome.is_none() && recent_subject.is_none() && vector_view.is_none()
        && history_project.is_none() && !has_question_scores && !embed::adaptive_rerank()
        && !query.contains('\n') && !crate::redact::contains_raw_secret(query)
        && qa.cleaned.chars().count()<=256 && qa.norm.chars().count()>=3 && qa.content_tokens.len()>=2)
        .map(|(ctx,v)| project::paraphrase(vault,con,ctx,&qa,v,&blocked,&today)
            .unwrap_or_else(|e| { eprintln!("lmemory: project question matching unavailable: {e}"); Default::default() }))
        .unwrap_or_default();
    let preferred = [local.continuation, local.outcome, paraphrase, alternative, local.subject];
    for (rid,_) in preferred.iter().flatten() {
        doc_base_scores.entry(*rid).or_default();
    }
    doc_base_scores.retain(|rid,_| !blocked.contains(rid));
    // Keep global FTS/vector budgets unchanged. Scoped routes never rerank other pages.
    if !scope_clean.is_empty() {
        if let Ok(mut paths) = con.prepare_cached("SELECT rel FROM docs_meta WHERE rid=?1") {
            doc_base_scores.retain(|rid, _| paths.query_row([rid], |r| r.get::<_, String>(0))
                .map_or(true, |rel| in_scope(&rel)));
        }
    }

    // Avoid an expensive pair scorer for already aligned questions and unknown technical names.
    let ungrounded_names = has_question_scores && extract_proper_entities(&qa.cleaned).iter()
        .filter(|name| df_map.get(*name) == Some(&0)).take(2).count() == 2;
    let rerank = !symbol && !ungrounded_names && gate && use_models && q_vec.is_some() && embed::adaptive_rerank()
        && scope_clean.is_empty() && exact_query_days.is_empty() && qa.upper_identifiers.is_empty()
        && qa.content_tokens.len() >= 3 && qa.cleaned.chars().count() <= 320;
    let mut alternatives = Vec::new();
    let mut wrapped_pages = HashSet::new();
    // Reuse the exact token streams stored at index time instead of tokenising every answer again.
    if let Ok(mut fstmt) = con.prepare(
        "SELECT t.turn_idx,t.ask_raw,t.ans_raw,t.ask_norm,t.hm,t.ask_line,t.ans_line,t.is_refusal,t.is_digest,
                f.ask_toks,f.ans_toks,t.project FROM turns t JOIN turns_fts f ON f.rowid=t.turn_id WHERE t.rid=?1"
    ) {
        for &rid in doc_base_scores.keys() {
            if let Ok(rows) = fstmt.query_map(params![rid], |r| {
                Ok((r.get::<_, i64>(0)? as usize, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?, r.get::<_, i64>(5)? as usize, r.get::<_, i64>(6)? as usize, r.get::<_, i64>(7)? != 0, r.get::<_, i64>(8)? != 0,
                    r.get::<_, String>(9)?, r.get::<_, String>(10)?, r.get::<_, String>(11)?))
            }) {
                let mut project_tokens = None;
                for (tidx, ask_r, ans_r, ask_n, hm, al, ansl, is_ref, is_dig, ask_stream, ans_stream, project) in rows.flatten() {
                    let human = strip_transport(&ask_r);
                    if crate::redact::is_automated_prompt(human.trim()) {
                        wrapped_pages.insert(rid);
                        continue;
                    }
                    let mut sem = turn_sem_map.get(&(rid, tidx)).copied().unwrap_or(0.0);
                    let mut fts = if history_subject.is_some() { 12.0 } else {
                        turn_scores.get(&(rid, tidx)).copied().unwrap_or_default().max(12.0)
                    };
                    let prefix = project_tokens.get_or_insert_with(|| crate::tokenize::fts_token_stream(&project));
                    let (ask_r, ask_n, ask_terms) = if human != ask_r {
                        wrapped_pages.insert(rid);
                        sem = 0.0;
                        fts = 0.0;
                        turn_fusion.remove(&(rid,tidx));
                        lead_rank.remove(&(rid,tidx));
                        turn_sem_map.remove(&(rid,tidx));
                        windows.remove(&(rid,tidx));
                        (human.trim().to_owned(), compact_norm(&human), term_set(&human, false))
                    } else {
                        let stream = ask_stream.strip_prefix(prefix.as_str()).unwrap_or(&ask_stream);
                        (ask_r, ask_n, term_set(stream, true))
                    };
                    let mut cand = score_turn_candidate(tidx, ask_r, ans_r, &ask_n, &hm, al, ansl, is_ref, is_dig, fts, passage_query, &tok_weights, total_w, sem, ask_terms, term_set(&ans_stream, true));
                    if has_vectors && !is_ref && !is_dig && !cand.is_exact_ask && fts > 0.0 {
                        cand.turn_score += 64.0 * turn_fusion.get(&(rid,tidx)).copied().unwrap_or_default();
                        if let Some(&rank) = lead_rank.get(&(rid,tidx)) { cand.turn_score += 45.0 * reciprocal(rank); }
                        if cand.ans_raw.starts_with("### 优化后的") { cand.turn_score *= 0.35; }
                    }
                    if !cand.is_exact_ask && !is_ref && !is_dig && aligned == Some((rid,tidx)) {
                        cand.aligned_question = true;
                        cand.turn_score += 480.0;
                    }
                    if cand.is_exact_ask && continuity.as_ref().is_some_and(|c| c.key == (rid,tidx)) { cand.turn_score += 80.0; }
                    if symbol && !is_ref && !is_dig && identifier_position(&cand.ans_raw, &qa.cleaned).is_some() {
                        cand.turn_score += 410.0;
                    }
                    let selected = local.continuation.or(paraphrase).filter(|k| k.0 == rid)
                        .or_else(|| alternative.filter(|k| k.0 == rid))
                        .or_else(|| recovered.filter(|k| k.0 == rid)).map(|k| k.1);
                    cand.project_question = !is_ref && !is_dig && !cand.is_exact_ask
                        && local.continuation.or(paraphrase) == Some((rid,tidx));
                    let replace = best_turn_by_rid.get(&rid).is_none_or(|prev| {
                        let priority=|t:&TurnMatch| (!t.is_refusal, t.is_exact_ask, selected==Some(t.turn_idx),t.turn_score);
                        priority(&cand)>priority(prev)
                    });
                    let runner_up = if replace { best_turn_by_rid.insert(rid, cand) } else { Some(cand) };
                    if rerank {
                        if let Some(t) = runner_up.filter(|t| !t.is_digest && !t.is_refusal && (turn_fusion.contains_key(&(rid,t.turn_idx)) || lead_rank.contains_key(&(rid,t.turn_idx)) || questions.ranks.contains_key(&(rid,t.turn_idx)))) {
                            alternatives.push((rid,t));
                        }
                    }
                }
            }
        }
    }

    #[derive(Debug, Clone)]
    struct ScoredDoc {
        project_root: String, session_id: String,
        rid: i64, rel: String, canon_rel: String, tier: String, status: String, doc_type: String,
        date: String, title: String, how: String, kb_kind: String, kb_signals: String, source_url: String,
        score: f64, idf_cov: f64, strong_count: usize, anchor_hits: usize, sem_cos: f32,
        exact_memory_hit: bool, verbatim: bool, scoped_exact: bool, matched_terms: HashSet<String>, bd: ScoreBreakdown,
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

    let mut meta_stmt = con.prepare("SELECT rel, canon_rel, tier, status, doc_type, scope, date, project, project_root, title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undistilled, session_id FROM docs_meta WHERE rid = ?1").unwrap();
    let query_subwords: HashMap<_, _> = tok_weights.keys().map(|t| (t, subword_tokens(t))).collect();
    let mut dterm_stmt = con.prepare(&dterm_sql).unwrap();
    let mut doc_turns_stmt = con.prepare("SELECT t.ask_raw,t.ans_raw,t.is_refusal,f.ask_toks,f.ans_toks
        FROM turns t LEFT JOIN turns_fts f ON f.rowid=t.turn_id WHERE t.rid=?1 AND t.is_digest=0").unwrap();

    let (mut mem_cands, mut kb_cands, mut asked_pages) = (Vec::new(), Vec::new(), Vec::new());
    let (mut anchor_present, mut raw_doc_cache) = (HashSet::new(), HashMap::new());
    let mut guardrail_stale_detected = false;
    let qset_all: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();

    for (&rid, &base_sc) in &doc_base_scores {
        let Ok((rel, canon_rel, tier, status, doc_type, doc_scope, date, project, doc_root, title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undist, session_id)) = meta_stmt.query_row(params![rid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?,
                r.get::<_, String>(8)?, r.get::<_, String>(9)?, r.get::<_, String>(10)?, r.get::<_, String>(11)?,
                r.get::<_, String>(12)?, r.get::<_, String>(13)?, r.get::<_, String>(14)?, r.get::<_, i64>(15)? != 0, r.get::<_,String>(16)?))
        }) else { continue; };
        if !in_scope(&rel) { continue; }
        let wrapped = wrapped_pages.contains(&rid);
        if wrapped && !best_turn_by_rid.get(&rid).is_some_and(|tm| !tm.is_refusal && tm.turn_score > 0.0) {
            continue;
        }
        if doc_type=="session-excerpt" && !doc_root.is_empty() && !project_ctx.is_some_and(|ctx|ctx.matches_rule(&project,&doc_root))
            && crate::route::hit_belongs_to_other_project(vault,&rel,query,project_ctx,true) {continue}
        let mut guardrail_matches_ctx = false;
        if doc_type == "guardrail" && doc_scope != "global" {
            let Some(ctx) = project_ctx else { continue; };
            let matched = ctx.matches_rule(&project, &doc_root);
            if !matched { continue; }
            guardrail_matches_ctx = matched;
        }
        if doc_type == "guardrail" {
            if status != "active" { continue; }
            let Ok(raw) = fs::read_to_string(vault.join(&rel)) else { guardrail_stale_detected = true; continue; };
            let meta = split_frontmatter(&raw).0;
            if !in_force(&meta, &today) || is_secret_page(&canon_rel, &meta)
                || meta.get("type").is_none_or(|v| v != "guardrail")
                || meta.get("status").is_none_or(|v| v != "active")
                || crate::markdown::page_scope(&canon_rel,&meta) != doc_scope
                || meta.get("project").map_or("",String::as_str) != project
                || meta.get("project_root").map_or("",String::as_str) != doc_root
            { guardrail_stale_detected = true; continue; }
            let current = crate::markdown::extract_facts_from_page(&rel, &canon_rel, &meta, &raw, &tier, &status)
                .into_iter().next().map(|f| f.value);
            let Ok(indexed) = con.query_row("SELECT value FROM memory_facts WHERE rel=?1 AND fact_kind='guardrail'",
                [&rel], |r| r.get::<_,String>(0)).optional() else { guardrail_stale_detected = true; continue; };
            if current != indexed || how != crate::markdown::extract_how(&canon_rel, &meta, split_frontmatter(&raw).1, &zones::lang(vault)) {
                guardrail_stale_detected = true;
                continue;
            }
        }
        if scope_clean.is_empty() && status == "generated" { continue; }

        if kb_kind.is_empty() && is_undist && doc_type == "session-excerpt"
            && !best_turn_by_rid.get(&rid).is_some_and(|tm| !tm.is_refusal && !tm.is_digest && tm.ans_raw.trim().chars().count() >= 2)
        {
            let (mut saw_q, mut saw_sub) = (false, false);
            // The FTS question includes the project prefix; that prefix is not evidence of a recorded answer.
            let prefix = crate::tokenize::fts_token_stream(&project);
            if let Ok(rows) = doc_turns_stmt.query_map([rid], |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?,
                r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?,
            ))) {
                for (ar, ansr, ir, ask_terms, answer_terms) in rows.flatten() {
                    let ok_ans = !ir && !is_refusal_answer(&ansr);
                    if ok_ans {
                        let terms = answer_terms.as_deref().map_or_else(|| term_set(&ansr, false), |s| term_set(s, true));
                        if qset_all.iter().any(|t| terms.contains(*t)) { saw_sub = true; break; }
                    }
                    let atoks = ask_terms.as_deref().and_then(|s| s.strip_prefix(&prefix))
                        .map_or_else(|| term_set(&ar, false), |s| term_set(s, true));
                    let mq = qa.content_tokens.iter().filter(|t| atoks.contains(t.as_str())).count();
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
            let terms = term_set(raw, false);
            for t in tok_weights.keys() {
                if terms.contains(t.as_str()) { dmap.insert(t.clone(), false); }
            }
            for anchor in &passage_query.anchors {
                for t in tokens(anchor) {
                    if terms.contains(t.as_str()) { dmap.insert(t, false); }
                }
            }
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
        let mut subword_bonus_w = 0.0_f64;
        if !wrapped && !passage_query.subwords.is_empty() {
            let subwords = best_passage_by_rid.get(&rid).and_then(|p| {
                con.prepare_cached("SELECT subwords FROM passages_fts WHERE rowid=?1").ok()?
                    .query_row([p.pid], |r| r.get::<_, String>(0)).ok()
            }).unwrap_or_default();
            let p_subs: HashSet<_> = subwords.split_ascii_whitespace().collect();
            for (qt, &w) in &tok_weights {
                if dmap.contains_key(qt) || is_hiragana_only(qt) { continue; }
                let q_subs = &query_subwords[qt];
                if q_subs.is_empty() { continue; }
                let hits = q_subs.iter().filter(|s| p_subs.contains(s.as_str())).count();
                let ok = if qt.is_ascii() {
                    q_subs.len() >= 2 && hits * 3 >= q_subs.len() * 2
                } else {
                    let need = if q_subs.len() <= 2 { 1 } else { 2 };
                    hits >= need
                };
                if ok {
                    matched_terms.insert(qt.clone());
                    matched_w += w * 0.85;
                    subword_bonus_w += w * 0.85;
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
        let base_sc = if wrapped { 0.0 } else { base_sc };
        let sem_cos = if wrapped { 0.0 } else { doc_sem_max.get(&rid).copied().unwrap_or(0.0) };
        let sem_above = (sem_cos as f64 - 0.76).max(0.0);
        let eff_base = if exact_turn && doc_type == "session-excerpt" { 12.0 + base_sc.clamp(0.0, 20.0) * 0.05 } else { base_sc.min(120.0) };
        let lexical_part = if exact_turn && doc_type == "session-excerpt" { eff_base * tier_mult } else { eff_base * tier_mult * (0.55 + 0.95 * idf_cov) };
        let mut sem_boost = if exact_turn && doc_type == "session-excerpt" { 0.0 } else { sem_above * 260.0 * tier_mult };
        let mut score = lexical_part + sem_boost;
        let mut exact_memory_hit = symbol && best_turn_by_rid.get(&rid).is_some_and(|t| {
            !t.is_refusal && !t.is_digest && identifier_position(&t.ans_raw, &qa.cleaned).is_some()
        });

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
        let mut project_bonus = 0.0_f64;
        if !project.is_empty() && qa.cleaned.to_lowercase().contains(&project.to_lowercase()) { score += 14.0; project_bonus += 14.0; }
        let mut date_bonus = 0.0_f64;
        if strong_count >= 2 || anchor_hits >= 1 || exact_turn || sem_cos >= 0.79 {
            let db = doc_date_alignment_bonus(&date, &exact_query_days, &query_month_periods);
            score += db; date_bonus += db;
            // Inherited dates can break project-local ties, never filter out other evidence.
            if dated.is_some_and(|ctx| ctx.context_day.as_ref() == Some(&date)
                && ctx.matches_doc(&project, &doc_root)
                && (ctx.project_root.is_empty() || ctx.project_root.eq_ignore_ascii_case(&doc_root))) {
                score += 16.0; date_bonus += 16.0;
            }
        }
        let mut turn_score_added = 0.0_f64;
        if let Some(tm) = best_turn_by_rid.get(&rid).filter(|t| !t.is_refusal) {
            if tm.turn_score >= 4.0 { score += tm.turn_score; turn_score_added = tm.turn_score; }
            if tm.is_exact_ask {
                exact_memory_hit = true; strong_count = strong_count.max(3);
            }
        }
        // Keep strongly separated semantic neighbours competitive across scripts.
        if !wrapped && !exact_turn && !skel_demote && tier != "dead" && status != "provisional" {
            if let Some(&rank) = semantic_rank.get(&rid) {
                let sb = 85.0 * reciprocal(rank);
                score += sb; sem_boost += sb;
            }
        }
        if !exact_turn && best_turn_by_rid.get(&rid).is_some_and(|t| t.ans_raw.starts_with("### 优化后的")) {
            score *= 0.5;
        }
        let mut anchor_adj = (anchor_hits as f64) * 26.0;
        score += anchor_adj;

        let verbatim = exact_turn && doc_type == "session-excerpt"
            && best_turn_by_rid.get(&rid).is_some_and(|t| t.ask_raw.trim() == query.trim());
        let scoped_exact = verbatim && project_ctx.is_some_and(|ctx|
            !ctx.project_root.is_empty() && !doc_root.is_empty() && ctx.matches_doc(&project,&doc_root));
        if verbatim {
            if project_ctx.is_some_and(|ctx| ctx.matches_doc(&project, &doc_root)) { score += 24.0; project_bonus += 24.0; }
            // Exact duplicates from parallel workspaces: a small, bounded evidence-depth tie-break.
            score += best_turn_by_rid[&rid].ans_raw.lines().filter(|s| !s.trim().is_empty()).take(24).count() as f64 * 0.35;
        }
        let round3 = |x: f64| (x * 1000.0).round() / 1000.0;
        let bd = ScoreBreakdown {
            lexical_fts: round3(lexical_part),
            turn_score: round3(turn_score_added),
            sem_cos: (sem_cos * 1000.0).round() / 1000.0,
            bg_sem: (bg_sem * 1000.0).round() / 1000.0,
            sem_boost: round3(sem_boost),
            subword_bonus: round3(subword_bonus_w),
            rerank_delta: 0.0,
            tier_mult: round3(tier_mult),
            date_bonus: round3(date_bonus),
            project_bonus: round3(project_bonus),
            anchor_adj: round3(anchor_adj),
            supersede_mult: 1.0,
            guardrail_fast_lane: false,
            rule_match: None,
            stale_revalidated: false,
        };
        let _ = &mut anchor_adj;
        let sd = ScoredDoc {
            project_root: doc_root, session_id,
            rid, rel, canon_rel, tier, status, doc_type, date, title: title_raw, how, verbatim, scoped_exact,
            kb_kind: kb_kind.clone(), kb_signals, source_url, score, idf_cov, strong_count,
            anchor_hits, sem_cos, exact_memory_hit, matched_terms, bd,
        };
        if kb_kind.is_empty() { mem_cands.push(sd); } else { kb_cands.push(sd); }
    }

    drop(meta_stmt);
    drop(dterm_stmt);
    drop(doc_turns_stmt);
    if !anchor_present.is_empty() {
        for sd in &mut mem_cands {
            if sd.anchor_hits == 0 && !sd.exact_memory_hit && sd.sem_cos < 0.79 {
                let before = sd.score;
                sd.score *= 0.45;
                sd.bd.anchor_adj = ((sd.bd.anchor_adj + (sd.score - before)) * 1000.0).round() / 1000.0;
            }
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

    let relations = associate::Relations::default();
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
            let Some(head) = relations.replacement_head(con,vault,&sd.rel) else { continue; };
            let Some(&(rb_sc,rb_cov)) = live_sc.get(&head) else { continue; };
            let should_demote = sd.doc_type != "session-excerpt" || if sd.exact_memory_hit {
                rb_cov >= 0.45 && rb_sc >= 18.0
            } else { rb_cov >= 0.35 || rb_sc >= sd.score * 0.25 };
            if should_demote {
                if wants_prior_answer(query) && (exact_query_days.is_empty() || doc_matches_exact_query_day(&sd.date, &exact_query_days)) {
                    sd.status = "superseded".into();
                    sd.score = sd.score.max(rb_sc + 1.0);
                    continue;
                }
                let e = boost_targets.entry(head).or_insert(0.0);
                *e = e.max(sd.score + 50.0);
                let keep_hist = sd.doc_type == "session-excerpt" && doc_matches_exact_query_day(&sd.date, &exact_query_days);
                if keep_hist { sd.status = "superseded".into(); sd.score *= 0.72; sd.bd.supersede_mult = 0.72; }
                else { sd.tier = "dead".into(); sd.status = "superseded".into(); sd.score *= 0.08; sd.bd.supersede_mult = 0.08; }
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

    // When the actual question exists, punctuation-only neighbours must not
    // outrank it by stacking fuzzy and semantic boosts (paths, signs, decimals).
    if live_cands.iter().any(|d| d.verbatim && d.status != "superseded") {
        live_cands.retain(|d| d.verbatim || d.doc_type != "session-excerpt" ||
            best_turn_by_rid.get(&d.rid).is_none_or(|t| t.is_exact_ask || compact_norm(&t.ask_raw) != qa.norm));
    }
    let prefer_source = !CURRENT_DECISION_RE.is_match(query) && exact_query_days.is_empty() && query.chars().count() >= 12;
    // A verified neighbour or a single exact source in the requested root
    // resolves a tie between session excerpts, never a user correction.
    let scope_winner = continuity.as_ref().map(|c|c.key.0).or_else(||{
        let mut exact=live_cands.iter().filter(|d| d.scoped_exact && d.status!="superseded");
        let first=exact.next()?;
        exact.next().is_none().then_some(first.rid)
    });
    live_cands.sort_by(|a,b| (prefer_source && b.verbatim && b.status != "superseded")
        .cmp(&(prefer_source && a.verbatim && a.status != "superseded"))
        .then_with(|| b.score.total_cmp(&a.score)).then_with(|| b.date.cmp(&a.date)).then_with(|| b.rel.cmp(&a.rel)));
    // If filtering, correction or disambiguation removed the aligned winner, restore full recall.
    if aligned.is_some() && !live_cands.first().is_some_and(|c| {
        best_turn_by_rid.get(&c.rid).is_some_and(|t| t.aligned_question)
    }) {
        return rank_memory(vault, con, query, scope_rel, slots, lines_budget, gate, project_ctx, use_models, false, stats, vector_view);
    }
    // Compare answer-bearing turns, not surface similarity of headings or a page's best unrelated snippet.
    let mut verified_by_pair = None;
    let asked_score = asked_pages.iter().map(|(_,s)| *s).fold(0.0, f64::max);
    if rerank && live_cands.first().is_some_and(|top| !top.exact_memory_hit && !top.verbatim && top.score >= asked_score
        && !best_turn_by_rid.get(&top.rid).is_some_and(|t| t.aligned_question)
        && top.tier == "log" && top.status != "superseded"
        && (top.idf_cov < 0.55 || live_cands.get(1).is_some_and(|b| b.score >= top.score * 0.8)))
    {
        let eligible: HashSet<_> = live_cands.iter().filter(|c| c.doc_type=="session-excerpt"
            && c.status!="superseded").map(|c| c.rid).collect();
        let names = extract_proper_entities(&qa.cleaned);
        let strong_lexical = live_cands[0].idf_cov >= 0.4 && names.is_empty();
        let budget = embed::budget_rerank() && embed::align_questions() && (has_question_scores || !alignable || verbatim_ask);
        let mut width = if has_question_scores && strong_lexical { 4 }
            else if has_question_scores || strong_lexical { 8 } else { 16 };
        let mut pool: Vec<_> = live_cands.iter().filter_map(|c| {
            best_turn_by_rid.get(&c.rid).filter(|t| eligible.contains(&c.rid) && !t.is_refusal && !t.is_digest)
                .map(|t| (c.rid, t))
        }).take((width / 2).min(4)).collect();
        let mut remaining: Vec<_> = alternatives.iter().map(|(id,t)| (*id,t))
            .chain(best_turn_by_rid.iter().map(|(&id,t)| (id,t)))
            .filter(|(id,t)| eligible.contains(id) && !t.is_refusal && !t.is_digest
                && (turn_fusion.contains_key(&(*id,t.turn_idx)) || lead_rank.contains_key(&(*id,t.turn_idx))
                    || questions.ranks.contains_key(&(*id,t.turn_idx))))
            .collect();
        let named = |t: &TurnMatch| !names.is_empty() && t.ask_raw.len() < 640
            && names.iter().any(|n| t.ask_raw.to_lowercase().contains(n));
        let weight = |(id,t): &(i64,&TurnMatch)| {
            let k = (*id,t.turn_idx);
            let subject = named(t);
            let lead = lead_rank.get(&k).map_or(0.0, |r| reciprocal(*r));
            let lexical = turn_fusion.get(&k).copied().unwrap_or_default();
            let agreement = if subject && lead > 0.0 && lexical > 0.0 { 1.6 }
                else if subject { 0.65 } else { 0.0 };
            let parallel = questions.ranks.get(&k).map_or(0.0, |r| 0.9 / (1.0 + *r as f64));
            lexical + lead + t.turn_score.min(150.0) / 300.0 + agreement + parallel
        };
        if budget {
            // Two independent top ranks can resolve a close race without a pair model.
            let top = &live_cands[0];
            let key = best_turn_by_rid.get(&top.rid).map(|t| (top.rid, t.turn_idx));
            let supported = key.is_some_and(|k| questions.ranks.contains_key(&k)
                && lead_rank.get(&k).is_some_and(|&r| r < 3));
            let consensus = remaining.iter().find(|(rid, t)| {
                let k = (*rid, t.turn_idx);
                questions.ranks.get(&k) == Some(&0) && lead_rank.get(&k).is_some_and(|&r| r < 3 || questions.isolated)
                    && turn_fusion.contains_key(&k) && best_turn_by_rid.get(rid).is_some_and(|b| b.turn_idx == t.turn_idx)
                    && turn_sem_map.get(&k).is_some_and(|v| *v - bg_sem >= 0.035)
            });
            let competing_names = remaining.iter().filter(|(rid, t)| {
                let k = (*rid,t.turn_idx);
                named(t) && lead_rank.contains_key(&k) && turn_fusion.contains_key(&k)
            }).take(2).count() == 2;
            let cross = best_turn_by_rid.get(&top.rid).is_some_and(|t| different_scripts(&qa.cleaned, &t.ask_raw));
            let disputed = key.is_some_and(|k| !questions.ranks.contains_key(&k) && lead_rank.contains_key(&k)
                && turn_fusion.get(&k).is_some_and(|&support| {
                    (top.idf_cov == 0.0 && support < 1.0) || remaining.iter().any(|(rid, t)| {
                        let other = (*rid, t.turn_idx);
                        questions.ranks.contains_key(&other) && lead_rank.get(&other).is_some_and(|&r| r < 5)
                    })
                }));
            let lexical_leader = live_cands.iter().skip(1).find(|c| c.idf_cov == 1.0 && c.idf_cov > top.idf_cov
                && c.score >= top.score * 0.8 && best_turn_by_rid.get(&c.rid).is_some_and(|t| {
                    let k = (c.rid, t.turn_idx);
                    lead_rank.get(&k).is_some_and(|&r| r < 3) && turn_fusion.get(&k).is_some_and(|&f| f >= 2.0)
                })).map(|c| c.rid);
            if let Some(rid) = consensus.map(|x| x.0).or(lexical_leader).filter(|_| names.is_empty()) {
                let floor = top.score * 0.8;
                if let Some(doc) = live_cands.iter_mut().find(|c| c.rid == rid && c.score >= floor) {
                    doc.score += 48.0;
                    live_cands.sort_by(|a,b| b.score.total_cmp(&a.score));
                }
                width = 0;
            } else if !supported && names.len() >= 3 && top.idf_cov < 0.25 {
                // Multiple entities with little grounding still need the original pair check.
                width = 8;
            } else if cross && !supported && has_question_scores && (competing_names || (names.is_empty() && disputed && !strong_lexical)) {
                width = if key.is_some_and(|k| !questions.ranks.contains_key(&k)) { 16 } else { 8 };
            } else {
                width = 0;
            }
            if crate::config::env_flag_on("LMEMORY_PROGRESS", false) {
                eprintln!("[progress] rerank-budget: {width}");
            }
        }
        if width == 0 { pool.clear(); remaining.clear(); }
        remaining.sort_by_cached_key(|&(id,t)| (std::cmp::Reverse((weight(&(id,t))*10000.0) as i64),id,t.turn_idx));
        for (id,t) in remaining {
            if pool.len() >= width { break; }
            // A long session should not consume the entire ambiguity budget.
            if budget && width > 8 && pool.iter().filter(|(rid,_)| *rid == id).count() >= 2 { continue; }
            if !pool.iter().any(|(rid,prev)| *rid==id && prev.turn_idx==t.turn_idx) {
                pool.push((id,t));
            }
        }
        let docs: Vec<_> = pool.iter().map(|(_,t)| format!("{}\n{}",
            single_line_clean(&t.ask_raw,64), single_line_clean(&t.ans_raw,156))).collect();
        if let Some(scores) = embed::rerank_passages(&qa.cleaned, &docs) {
            let separated = scores.len() >= 2 && scores[0].1 - scores[1].1 >= std::f32::consts::LN_10;
            let leader = scores.first().map(|s| s.0);
            let mut winners = HashMap::new();
            for (i, logit) in scores {
                if !logit.is_finite() { continue; }
                if let Some(&(rid,t)) = pool.get(i) {
                    // For close answers, retain evidence from both lexical and semantic agreement.
                    let original = best_turn_by_rid[&rid].turn_idx == t.turn_idx;
                    let joint = logit as f64 + weight(&(rid,t)) * 0.55 + if original { 0.65 } else { 0.0 };
                    let best = winners.entry(rid).or_insert((joint,logit,t,i));
                    if joint > best.0 { *best = (joint,logit,t,i); }
                }
            }
            let mut updates = Vec::new();
            for c in &mut live_cands {
                if let Some((_,logit,turn,i)) = winners.remove(&c.rid) {
                    if logit <= -7.0 { continue; }
                    let old = best_turn_by_rid[&c.rid].turn_score;
                    let lead = fold_text(&single_line_clean(&turn.ans_raw, 220));
                    let coverage = tok_weights.iter().filter(|(term,_)| lead.contains(term.as_str()))
                        .map(|(_,w)| *w).sum::<f64>() / total_w;
                    // Low-resource queries can have low absolute logits across the board. Require
                    // both a separated winner and corroboration by the independent lead channel.
                    let cross_match = separated && leader == Some(i) && names.is_empty()
                        && turn_sem_map.get(&(c.rid,turn.turn_idx)).is_some_and(|s| *s - bg_sem >= 0.025)
                        && lead_rank.contains_key(&(c.rid,turn.turn_idx));
                    let delta = turn.turn_score - old + 60.0 * (logit as f64 + 7.0).min(15.0)
                        + 260.0 * coverage + if cross_match { 100.0 } else { 0.0 };
                    c.score += delta;
                    c.bd.rerank_delta = ((c.bd.rerank_delta + delta) * 1000.0).round() / 1000.0;
                    updates.push((c.rid,turn.clone()));
                    if (logit >= 0.0 || cross_match) && verified_by_pair.is_none_or(|(_,s)| logit>s) {
                        verified_by_pair = Some((c.rid,logit));
                    }
                }
            }
            best_turn_by_rid.extend(updates);
            live_cands.sort_by(|a,b| b.score.total_cmp(&a.score));
        }
    }
    if let Some(rid)=scope_winner.filter(|_|history_project.is_none() && !CURRENT_DECISION_RE.is_match(query) && exact_query_days.is_empty()) {
        if let Some(pos)=live_cands.iter().position(|d|d.rid==rid && d.scoped_exact && d.status!="superseded"){
            if pos>0 && live_cands[..pos].iter().all(|d|d.doc_type=="session-excerpt" && d.status!="superseded"){
                live_cands[..=pos].rotate_right(1);
            }
        }
    }
    // Resolve provenance only inside the already selected session results. A
    // mirror of the same exchange is not independent confirmation. A request
    // for the current state can prefer a later literal match over an older
    // fuzzy one, never over a user correction or a verified continuation.
    if prefer_source || CURRENT_DECISION_RE.is_match(query) {
        let origin = live_cands.first().and_then(|first| {
            if link.is_some() || aligned.is_some() || history_project.is_some() || wants_prior_answer(query)
                || !exact_query_days.is_empty() || !query_month_periods.is_empty()
                || first.doc_type != "session-excerpt" || first.status != "imported"
                || first.project_root.is_empty() || first.session_id.is_empty() { return None; }
            let head = best_turn_by_rid.get(&first.rid)?;
            let current = CURRENT_DECISION_RE.is_match(query);
            if head.is_digest || head.is_refusal || current == first.verbatim { return None; }
            let day = parse_doc_ymd(&first.date)?;
            let stamp = (day, head.minute?);
            let mut choices = live_cands.iter().enumerate().take(direct_limit.min(limit)).skip(1)
                .take_while(|(_,d)| d.doc_type == "session-excerpt" && d.status == "imported")
                .filter_map(|(idx,d)| {
                    if !d.verbatim || d.project_root != first.project_root || d.session_id.is_empty() { return None; }
                    let other = best_turn_by_rid.get(&d.rid)?;
                    let when = (parse_doc_ymd(&d.date)?, other.minute?);
                    if current {
                        if when <= stamp || other.is_refusal || other.is_digest { return None; }
                    } else if first.session_id != d.session_id || head.ask_raw != other.ask_raw
                        || head.ans_raw != other.ans_raw || when >= stamp { return None; }
                    Some((idx,when))
                });
            if current {
                let (idx,_) = choices.next()?;
                choices.next().is_none().then_some(idx)
            } else { choices.min_by_key(|(_,when)| *when).map(|(idx,_)|idx) }
        });
        if let Some(index) = origin { live_cands[..=index].rotate_right(1); }
    }
    dead_cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    asked_pages.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    // Prefer the unique, explicitly named project conversation over foreign
    // fuzzy logs. Preserve the original score, evidence and refusal thresholds.
    let mut recent_promoted=false;
    if let (Some((rid,turn)),Some(ctx),Some(first))=(recent_subject,project_ctx,live_cands.first()) {
        if first.doc_type=="session-excerpt" && first.project_root!=ctx.project_root && !first.exact_memory_hit
            && best_turn_by_rid.get(&rid).is_some_and(|t|t.turn_idx==turn && !t.is_refusal && !t.is_digest) {
            if let Some(pos)=live_cands.iter().position(|c|c.rid==rid && c.project_root==ctx.project_root && c.status=="imported"){
                // Project scope and a matching named subject can disambiguate
                // two strong semantic neighbours. Only use the local encoder.
                let local_similarity=||->Option<f32>{
                    if embed::remote_embedding_configured(){return None}
                    let q=q_vec.as_deref()?;
                    let t=best_turn_by_rid.get(&rid)?;
                    let passage=format!("{} {}",t.ask_raw.chars().take(240).collect::<String>(),
                        t.ans_raw.chars().take(360).collect::<String>());
                    let vectors=embed::embed_passages(&[passage])?;
                    Some(embed::cosine_i8(q,vectors.first()?))
                };
                if live_cands[..pos].iter().take(direct_limit.min(limit)).all(|d|!d.verbatim && d.tier!="rule")
                    && local_similarity().is_some_and(|s|s>=STRONG_SEMANTIC) {
                    live_cands[..=pos].rotate_right(1);
                    recent_promoted=true;
                }
            }
        }
    }
    let top_live_sc = live_cands.first().map_or(0.0, |d| d.score);
    let top_auth = live_cands.first().is_some_and(|d| d.exact_memory_hit || d.tier == "rule" || (d.doc_type == "correction" && d.status == "active"));
    let asked_lead = !top_auth && !asked_pages.is_empty() && asked_pages[0].1 > top_live_sc;
    let asked_list: Vec<String> = asked_pages.into_iter().take(3).map(|x| x.0).collect();

    kb_cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.rel.cmp(&b.rel)));
    let mut stale_index_detected = guardrail_stale_detected;
    let mut kb_hits = Vec::new();
    for mut d in kb_cands.into_iter().filter(|d| d.score >= 5.0 && (d.strong_count >= 1 || d.idf_cov >= 0.45 || d.sem_cos >= 0.79)) {
        if kb_hits.len() >= 3 { break; }
        let live_raw = match revalidate_hit_on_disk(vault, con, &d.rel, &d.canon_rel, &d.doc_type, &today, project_ctx, false) {
            DiskCheck::Dropped => { stale_index_detected = true; continue; }
            DiskCheck::Unchanged => None,
            DiskCheck::LiveReloaded { raw, status, tier, title, source_url, .. } => {
                stale_index_detected = true;
                d.status = status; d.tier = tier; d.title = title; d.source_url = source_url;
                Some(raw)
            }
        };
        kb_hits.push(KbHit {
            snippets: build_snippets_for_hit(con, vault, d.rid, &d.rel, &d.canon_rel, &d.doc_type, &qa, None, best_passage_by_rid.get(&d.rid), false, 1, live_raw.as_deref(), None),
            rel: d.rel, identifier: None, kb: d.kb_kind, tier: d.tier, status: d.status,
            score: (d.score * 1000.0).round() / 1000.0, title: redact(&d.title), source: redact(&d.source_url), signals: d.kb_signals,
        });
    }
    let kb_confidence = (!kb_hits.is_empty()).then(|| "medium".to_string());

    if live_cands.is_empty() {
        let mut reasons = Vec::new();
        if !missing_identifiers.is_empty() {
            reasons.push(RefusalReason { gate_code: "missing_identifiers", detail: serde_json::json!({"missing": missing_identifiers}) });
        } else {
            reasons.push(RefusalReason { gate_code: "no_candidates", detail: serde_json::Value::Null });
        }
        return RecallResult {
            kb: kb_hits, kb_confidence, confidence: "none".into(), query_tokens: qa.raw_tokens,
            stats, asked: asked_list, asked_lead, missing_identifiers, refusal_reasons: reasons,
            stale_index_detected, project_context_unknown_excluded, ..Default::default()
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
    let mut opaque_missing = false;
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
                opaque_missing |= PROPER_ASCII_WORD_RE.find_iter(&passage_query.cleaned).any(|word| {
                    word.as_str().eq_ignore_ascii_case(pe)
                        && word.as_str().bytes().skip(1).any(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                });
            }
        }
    }
    let aligned_top = best_turn_by_rid.get(&top.rid).is_some_and(|t| aligned == Some((top.rid,t.turn_idx)));
    let semantic_leader = aligned_top || verified_by_pair.is_some_and(|(rid,_)| rid == top.rid)
        || (semantic_rank.get(&top.rid).is_some_and(|rank| *rank < DEFAULT_LIMIT)
            && top.sem_cos >= 0.78 && top.sem_cos - bg_sem >= 0.04);
    // Ordinary capitalized words are not necessarily identifiers in other languages.
    let hard_unseen_proper = unseen_proper >= 2 || (unseen_proper == 1
        && (opaque_missing || !semantic_leader)
        && (unseen_entities >= 2 || (matched_proper_in_top == 0 && top.anchor_hits == 0)));
    let sem_strong = aligned_top || has_vectors
        && (semantic_leader || top.sem_cos >= STRONG_SEMANTIC
            || (top.sem_cos >= 0.810 && (top.sem_cos - bg_sem) >= 0.040)
            || (top.sem_cos >= 0.790 && (top.anchor_hits >= 1 || top.strong_count >= 2)));
    let sem_weak = has_vectors && top.sem_cos < 0.805 && (top.sem_cos - bg_sem) < 0.035;
    let mut refuse = false;
    let mut refusal_reasons = Vec::new();
    if gate && !top.exact_memory_hit {
        if hard_unseen_proper {
            refuse = true;
            refusal_reasons.push(RefusalReason { gate_code: "hard_unseen_proper", detail: serde_json::json!({"unseen_proper": unseen_proper, "opaque_missing": opaque_missing}) });
        } else if asked_lead && top.idf_cov < 0.55 && margin < 1.35 && !sem_strong {
            refuse = true;
            refusal_reasons.push(RefusalReason { gate_code: "asked_lead", detail: serde_json::json!({"idf_cov": (top.idf_cov * 1000.0).round() / 1000.0, "margin": margin}) });
        } else if unseen_cjk >= 2 && matched_cjk == 0 && top.sem_cos < 0.825 && top.strong_count == 0 && !semantic_leader {
            refuse = true;
            refusal_reasons.push(RefusalReason { gate_code: "unseen_cjk", detail: serde_json::json!({"unseen_cjk": unseen_cjk, "sem_cos": top.sem_cos}) });
        } else if semantic_leader || (sem_strong && (unseen_entities == 0 || (unseen_entities <= 1 && top.sem_cos >= 0.855))) {
            refuse = false;
        } else if has_vectors && sem_weak && top.strong_count < 2 && top.anchor_hits == 0 {
            refuse = true;
            refusal_reasons.push(RefusalReason { gate_code: "sem_weak", detail: serde_json::json!({"sem_cos": top.sem_cos, "bg_sem": bg_sem, "strong": top.strong_count}) });
        } else if unseen_entities >= 1 && !sem_strong && (top.strong_count <= 1 || top.idf_cov < 0.28) {
            refuse = true;
            refusal_reasons.push(RefusalReason { gate_code: "unseen_entities", detail: serde_json::json!({"unseen_entities": unseen_entities, "strong": top.strong_count, "idf_cov": (top.idf_cov * 1000.0).round() / 1000.0}) });
        } else {
            if top.strong_count == 0 && passage_query.content_tokens.len() > 1 && !sem_strong {
                refuse = true;
                refusal_reasons.push(RefusalReason { gate_code: "no_strong_terms", detail: serde_json::json!({"content_tokens": passage_query.content_tokens.len()}) });
            }
            if top.score < 5.5 * scale && !sem_strong {
                refuse = true;
                refusal_reasons.push(RefusalReason { gate_code: "below_score_floor", detail: serde_json::json!({"top_score": (top.score * 1000.0).round() / 1000.0, "floor": (5.5 * scale * 1000.0).round() / 1000.0}) });
            }
            if unseen_entities >= 2 && top.strong_count < unseen_entities && top.idf_cov < 0.36 && top.sem_cos < 0.82 {
                refuse = true;
                refusal_reasons.push(RefusalReason { gate_code: "unseen_entities", detail: serde_json::json!({"unseen_entities": unseen_entities, "strong": top.strong_count, "idf_cov": (top.idf_cov * 1000.0).round() / 1000.0}) });
            }
            if !has_vectors
                && top.strong_count < 4
                && !(history_project.is_some() && top.strong_count >= 2 && unseen_entities == 0)
                && total_distinctive >= 3
                && top_missing * 2 > total_distinctive
                && top.idf_cov < 0.44
                && margin < 2.4
            {
                refuse = true;
                refusal_reasons.push(RefusalReason { gate_code: "lexical_coverage_low", detail: serde_json::json!({"top_missing": top_missing, "total_distinctive": total_distinctive, "idf_cov": (top.idf_cov * 1000.0).round() / 1000.0, "margin": margin}) });
            }
        }
    }
    if refuse && aligned.is_some() {
        return rank_memory(vault, con, query, scope_rel, slots, lines_budget, gate, project_ctx, use_models, false, stats, vector_view);
    }
    // A function-word-heavy question in a different script can have zero literal
    // hits even when its vector separates the correct turn from the background.
    // Retry only the local encoder. All lexical, entity and refusal checks still
    // see the original text. Require independent agreement on the same source.
    if refuse && vector_view.is_none() && has_vectors && !embed::remote_embedding_configured()
        && unseen_proper == 0 && proper_entities.is_empty() && !symbol && !asked_lead
        && scope_clean.is_empty() && exact_query_days.is_empty() && query_month_periods.is_empty()
        && query.is_ascii() && qa.upper_identifiers.is_empty() && link.is_none()
        && refusal_reasons.iter().any(|r|r.gate_code=="unseen_entities")
        && top.doc_type=="session-excerpt" && top.status=="imported" && top.strong_count==0
        && top.sem_cos-bg_sem>=0.04 && semantic_rank.get(&top.rid).is_some_and(|r|*r<DEFAULT_LIMIT)
        && project_ctx.is_some_and(|ctx| !ctx.project_root.is_empty() && ctx.project_root==top.project_root)
        && best_turn_by_rid.get(&top.rid).is_some_and(|t|!t.is_digest && !t.is_refusal && t.ask_raw.chars().any(crate::tokenize::is_cjk))
    {
        let words=qa.cleaned.split_whitespace().filter(|w|!crate::tokenize::is_en_stopword(&w.to_lowercase())).collect::<Vec<_>>();
        let focused=words.join(" ");
        if words.len()>=3 && focused!=qa.cleaned {
            let mut retry=rank_memory(vault,con,query,scope_rel,slots,lines_budget,gate,project_ctx,use_models,false,stats.clone(),Some(&focused));
            let turn=&best_turn_by_rid[&top.rid];
            let replacement=find_intra_session_override(con,top.rid,turn,&qa);
            let answer=replacement.as_ref().unwrap_or(turn);
            let lines=answer.ans_line..answer.ans_line+answer.ans_raw.lines().count();
            if retry.hits.first().is_some_and(|h|h.rel==top.rel && h.snippets.iter().any(|s|
                lines.contains(&s.line) && (s.text.starts_with("**答**") || s.text.starts_with("**A**"))))
                && retry.missing_identifiers.is_empty() {
                retry.confidence="low".into();
                return retry;
            }
        }
    }
    if refuse {
        return RecallResult {
            kb: kb_hits, kb_confidence, confidence: "none".into(), margin, strong: top.strong_count,
            query_tokens: qa.raw_tokens, stats, asked: asked_list, asked_lead, missing_identifiers,
            refusal_reasons, stale_index_detected, project_context_unknown_excluded, ..Default::default()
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
                || d.score >= top_sc * 0.25
                || preferred.iter().flatten().any(|k| k.0==d.rid);
            idx += 1;
            keep
        });
    }

    // Reserve local evidence only after ordinary refusal and correction checks.
    let mut project_report = None;
    let mut reserved = 0;
    if !asked_lead && missing_identifiers.is_empty() && live_cands.first().is_some_and(|d|
        d.doc_type=="session-excerpt" && !d.exact_memory_hit && d.status=="imported") {
        for &key in preferred.iter().flatten() {
            let Some(pos) = live_cands.iter().position(|d|d.rid==key.0 && d.status=="imported"
                && d.doc_type=="session-excerpt" && project_ctx.is_some_and(|c|c.project_root==d.project_root)) else {continue};
            if pos<reserved || live_cands[..pos].iter().take(limit).any(|c|c.tier=="rule" || c.exact_memory_hit) {continue}
            let Some(turn)=best_turn_by_rid.get(&key.0).filter(|t|t.turn_idx==key.1) else {continue};
            if pos > 0 && Some(key) != local.continuation && Some(key) != paraphrase
                && project_ctx.is_some_and(|ctx| live_cands[0].project_root == ctx.project_root) {
                reserved = reserved.max(1);
            }
            if Some(key) == alternative {
                reserved=reserved.max(1);
                if pos<reserved {continue}
            } else if Some(key)!=local.continuation && Some(key)!=local.outcome && Some(key)!=paraphrase {
                // A weak local neighbour must not replace a more relevant first result.
                if live_cands[pos].score < top_live_sc * 0.5 && local.outcome.is_none() { continue; }
                reserved=reserved.max(1);
                if pos<reserved {continue}
            }
            if Some(key)==local.outcome { project_report=Some((live_cands[pos].rel.clone(),turn.ans_line)); }
            if pos>reserved {
                live_cands[reserved..=pos].rotate_right(1);
                recent_promoted |= reserved == 0;
            }
            reserved+=1;
        }
    }
    let top_after = &live_cands[0];
    let margin = if recent_promoted && live_cands.get(1).is_some_and(|d| d.score>0.001) {
        (top_after.score / live_cands[1].score * 100.0).round() / 100.0
    } else { margin };
    let partial = passage_query.content_tokens.len() > 1 && top_after.strong_count < 2 && !top_after.exact_memory_hit && !sem_strong;
    let confidence = if partial || recent_promoted { "low" }
        else if (margin >= 1.5 && matches!(top_after.tier.as_str(), "rule" | "topic")) || top_after.sem_cos >= 0.84 { "high" }
        else if margin >= 1.15 || top_after.exact_memory_hit || sem_strong { "medium" }
        else { "low" };

    let unseen_note = unverified_history.contains(&top_after.rid).then(|| {
        if zones::lang(vault) == "en" { "The top excerpt matches the date but lacks project metadata; verify its project before attributing this answer.".into() }
        else { "首条摘录的日期匹配，但旧记录没有项目字段，引用时请先核对项目归属。".into() }
    }).or_else(|| (questions.repeated && aligned_top).then(|| "Same question in multiple records; verify the project and date before citing.".into()));

    // Stage 4: Associative Spread & Complete Evidence Receipt
    let keep_direct = limit.min(direct_limit).min(live_cands.len());
    let mut exclude_rels: HashSet<String> = live_cands.iter().take(keep_direct).map(|d| d.rel.clone()).collect();
    exclude_rels.extend(asked_list.iter().cloned());
    exclude_rels.extend(excluded);
    let seeds: Vec<_> = live_cands.iter().take(keep_direct).map(|d| (d.rel.clone(), d.score)).collect();
    let assoc_slots = if history_project.is_none() && !partial && limit > keep_direct { limit - keep_direct } else { 0 };
    let mut assoc_hits = associate::spread_filtered(con, &seeds, &exclude_rels, &scope_clean, assoc_slots, |rel|
        !under(rel,&exp_dir) && !under(rel,&sk_dir)
        && (!sup_involved.contains(rel) || relations.replacement_head(con,vault,rel).is_none())
        && !crate::route::hit_belongs_to_other_project(vault,rel,query,project_ctx,true));
    assoc_hits.retain_mut(|a| {
        a.via.retain(|v| v.kind != "supersedes" || relations.replacement_head(con,vault,&v.from).as_ref() == Some(&a.rel));
        if a.via.is_empty() { return false; }
        let canon = zones::canon(vault, &a.rel);
        let raw=match revalidate_hit_on_disk(vault, con, &a.rel, &canon, "", &today, project_ctx, false) {
            DiskCheck::Dropped => { stale_index_detected = true; return false; }
            DiskCheck::LiveReloaded { status, tier, how, raw, .. } => {
                stale_index_detected = true;
                a.status = status; a.tier = tier; a.how = how;
                raw
            }
            DiskCheck::Unchanged if a.how.is_empty() => return true,
            DiskCheck::Unchanged => match fs::read_to_string(vault.join(&a.rel)) {
                Ok(raw)=>raw, Err(_)=>{stale_index_detected=true;return false;}
            }
        };
        if quotes_corrected(&raw,&corrected_lines(&raw,query),&a.how){
            a.how.clear();
        }
        true
    });
    exclude_rels.extend(assoc_hits.iter().map(|a| a.rel.clone()));

    let target_live = limit.saturating_sub(assoc_hits.len()).max(keep_direct.min(limit));
    let mut chosen_docs: Vec<(ScoredDoc, Option<String>)> = Vec::new();
    let mut dropped_stale = 0usize;
    let mut checked = 0usize;
    let mut seen_chosen = HashSet::new();
    for d in live_cands.iter() {
        if chosen_docs.len() >= target_live || checked >= 12 { break; }
        if chosen_docs.len() >= keep_direct && exclude_rels.contains(&d.rel) && !seen_chosen.contains(&d.rel) {
            // Skip pages already shown in assoc_hits.
            if assoc_hits.iter().any(|a| a.rel == d.rel) { continue; }
        }
        if !seen_chosen.insert(d.rel.clone()) { continue; }
        checked += 1;
        let mut doc = d.clone();
        match revalidate_hit_on_disk(vault, con, &doc.rel, &doc.canon_rel, &doc.doc_type, &today, project_ctx, false) {
            DiskCheck::Dropped => { stale_index_detected = true; dropped_stale += 1; continue; }
            DiskCheck::Unchanged => chosen_docs.push((doc, None)),
            DiskCheck::LiveReloaded { raw, status, tier, how, title, .. } => {
                stale_index_detected = true;
                doc.status = status; doc.tier = tier; doc.how = how; doc.title = title; doc.bd.stale_revalidated = true;
                chosen_docs.push((doc, Some(raw)));
            }
        }
    }
    if chosen_docs.is_empty() && dropped_stale > 0 {
        return RecallResult {
            kb: kb_hits, kb_confidence, confidence: "none".into(), margin, strong: top_after.strong_count,
            query_tokens: qa.raw_tokens, stats, asked: asked_list, asked_lead, missing_identifiers,
            refusal_reasons: vec![RefusalReason { gate_code: "stale_hits_dropped", detail: serde_json::json!({"dropped": dropped_stale}) }],
            stale_index_detected: true, project_context_unknown_excluded, ..Default::default()
        };
    }
    if let Some(dead_top) = dead_cands.first().filter(|_| chosen_docs.len() < limit) {
        let mut doc = dead_top.clone();
        match revalidate_hit_on_disk(vault, con, &doc.rel, &doc.canon_rel, &doc.doc_type, &today, project_ctx, true) {
            DiskCheck::Dropped => { stale_index_detected = true; }
            DiskCheck::Unchanged => chosen_docs.push((doc, None)),
            DiskCheck::LiveReloaded { raw, status, tier, how, title, .. } => {
                stale_index_detected = true;
                doc.status = status; doc.tier = tier; doc.how = how; doc.title = title; doc.bd.stale_revalidated = true;
                chosen_docs.push((doc, Some(raw)));
            }
        }
    }

    let cards_map = (!partial).then(|| load_answer_cards_map(vault));
    let mut recheck_cards = Vec::new();
    let exact_question = evidence_key(&qa.cleaned);
    let mut final_hits = Vec::new();
    let mut focus = None;
    let mut other_project_logs = (has_vectors && gate && scope_clean.is_empty()
        && history_project.is_none() && project_ctx.is_some_and(|c| !c.project_root.is_empty())
        && !self::private_query(query, project_ctx)).then(HashSet::new);
    for (idx, (mut d, live_raw)) in chosen_docs.into_iter().enumerate() {
        let is_rank1 = idx == 0 && d.tier != "dead";
        let turn = best_turn_by_rid.get(&d.rid);
        let mut snips = build_snippets_for_hit(
            con, vault, d.rid, &d.rel, &d.canon_rel, &d.doc_type, passage_query,
            turn, turn
                .and_then(|t| windows.get(&(d.rid,t.turn_idx))).or_else(|| best_passage_by_rid.get(&d.rid)),
            is_rank1, lines_budget, live_raw.as_deref(), Some(&mut d.how),
        );
        // Attach provenance only after ranking. Older replies are not current claims or retrieval hints.
        if live_raw.is_none() {
            if let (Some(chain), Some(t)) = (link, turn) {
                if is_rank1 && !partial && chain.key == (d.rid, t.turn_idx)
                    && (continuity.is_none() || t.is_exact_ask)
                    && snips.iter().any(|s| s.line == t.ans_line && (s.text.starts_with("**答**") || s.text.starts_with("**A**")))
                    && !snips.iter().any(|s| s.text.starts_with("(superseded")) {
                    let lines = chain.previous.iter().rev().map(|n| format!("L{n}")).collect::<Vec<_>>().join(" → ");
                    snips.push(SnippetLine { line: t.ans_line, end_line: None,
                        text: format!("prior replies: {lines} (history only; verify before combining)") });
                }
            }
        }
        let mut gen_ans = None;
        if d.tier != "dead" {
            if let Some(cards) = cards_map.as_ref().and_then(|m| m.get(&d.rel)) {
                if let Ok(bytes) = fs::read(vault.join(&d.rel)) {
                    let hashes = page_card_hashes(&bytes);
                    if let Ok(raw) = std::str::from_utf8(&bytes) {
                        let (meta,body) = split_frontmatter(raw);
                        if in_force(&meta,&today) && !is_secret_page(&d.canon_rel,&meta) {
                            let mut best = 0;
                            for c in cards {
                                if !hashes.contains(&c.sha) { continue; }
                                let rank = if evidence_key(&c.q) == exact_question { 2 }
                                    else if c.alts.iter().any(|alt| evidence_key(alt) == exact_question) { 1 }
                                    else { continue; };
                                if quotes_corrected(raw,&corrected_lines(raw,query),&c.a) || !crate::nightly::card_answer_grounded(&c.a,body) {
                                    if !recheck_cards.contains(&d.rel) { recheck_cards.push(d.rel.clone()); }
                                    continue;
                                }
                                let answer = redact(&c.a);
                                if rank > best { best = rank; gen_ans = Some(answer); }
                                else if rank == best && gen_ans.as_ref() != Some(&answer) { gen_ans = None; }
                            }
                        }
                    }
                }
            }
        }
        if d.doc_type == "guardrail" && !d.how.is_empty() {
            if let Some(raw_g) = live_raw.clone().or_else(|| fs::read_to_string(vault.join(&d.rel)).ok()) {
                let (g_when, _, g_rule, _) = crate::ops::extract_guardrail_fields_from_page(&raw_g);
                if !g_when.trim().is_empty() && !g_rule.trim().is_empty() {
                    let en = !g_rule.chars().any(crate::tokenize::is_cjk) && !g_when.chars().any(crate::tokenize::is_cjk);
                    let prefix = ["[项目]", "[通用]", "[project]", "[global]"]
                        .iter()
                        .find(|p| d.how.starts_with(**p))
                        .copied()
                        .unwrap_or("");
                    let body_h = crate::ops::format_guardrail_with_when(&g_rule, &g_when, en);
                    d.how = redact(&if prefix.is_empty() { body_h } else { format!("{prefix} {body_h}") });
                }
            }
        }
        if let Some(ctx) = project_ctx.filter(|c| !c.project_root.is_empty()) {
            if is_rank1 && d.project_root == ctx.project_root && d.status == "imported"
                && d.doc_type == "session-excerpt" && scope_clean.is_empty() && has_vectors && gate
                && !partial && !asked_lead && live_raw.is_none() && history_project.is_none()
                && !self::private_query(query, Some(ctx)) && !crate::config::strict_mode(vault)
            {
                if let Some(t) = turn.filter(|t| !t.is_refusal && !t.is_digest && (t.is_exact_ask
                    || t.project_question
                    || project_report.as_ref().is_some_and(|(p,l)|p==&d.rel && *l==t.ans_line)
                    || matches!(project::Report::from_answer(&t.ans_raw), project::Report::Intent | project::Report::Design))) {
                    focus = project::Focus::from_answer(&d.rel,t,&snips);
                }
            } else if let Some(logs) = other_project_logs.as_mut() {
                if d.doc_type == "session-excerpt" && d.tier == "log" && d.status == "imported"
                    && project::outside_request(ctx, &d.project_root, query) {
                    logs.insert(d.rel.clone());
                }
            }
        }
        final_hits.push(RecallHit {
            rel: d.rel, identifier: None, tier: d.tier, status: d.status, doc_type: d.doc_type,
            date: d.date, title: d.title, how: d.how, score: (d.score * 1000.0).round() / 1000.0,
            conflict: None, generated_answer: gen_ans, snippets: snips,
            score_breakdown: Some(d.bd),
        });
    }

    RecallResult {
        hits: final_hits, project_report, focus, other_project_logs, relations, supplemental_rule: None, assoc: assoc_hits, kb: kb_hits, kb_confidence, conflict: None,
        confidence: confidence.into(), margin, strong: top_after.strong_count, partial, clipped: false,
        query_tokens: qa.raw_tokens, stats, asked: asked_list, asked_lead, missing_identifiers,
        history_matches: None, unseen_note,
        whole_question: top_after.verbatim || (aligned_top && !questions.repeated && best_turn_by_rid.get(&top_after.rid)
            .is_some_and(|t| qa.cleaned.contains(crate::tokenize::is_cjk) != t.ask_raw.contains(crate::tokenize::is_cjk))),
        deferred_link: false, recheck_cards,
        refusal_reasons: Vec::new(), stale_index_detected, project_context_unknown_excluded, rule_trace: RuleTrace::default(),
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
        return match index::refresh_maintenance(&v, &mut con, rebuild) {
            Ok(st) => { println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default()); 0 }
            Err(e) => { eprintln!("{e}"); 1 }
        };
    }
    let stats = match index::refresh(&v, &mut con, rebuild) {
        Ok(stats) => stats, Err(e) => { eprintln!("index refresh failed: {e}"); return 1; }
    };
    let proj_ctx = RecallProjectCtx::local(&proj_arg);
    let mut res = recall_with_project(&v, &mut con, &query, &scope, (limit, DIRECT_FIRST), lines, false, true, proj_ctx.as_ref());
    res.stats = stats;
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
    fn term_cache_retains_new_inputs_within_its_limit() {
        let mut cache=TermCache::default();
        let first=term_set("Project history", true);
        assert!(!Rc::ptr_eq(&first,&term_set("Project history",false)));
        cache.insert([1;32],first.clone(),1024);
        let limit=cache.bytes;
        assert!(limit>0);
        cache.insert([2;32],first.clone(),limit);
        assert_eq!(cache.bytes,limit);
        assert_eq!(cache.entries.len(),1);
        assert!(Rc::ptr_eq(&cache.entries[&[2;32]],&first));
    }

    #[test]
    fn question_vectors_must_match_dimensions_and_have_direction() {
        assert_eq!(question_cosine(&[1.0], &[0]), None);
        assert_eq!(question_cosine(&[1.0], &[1, 1]), None);
        assert_eq!(question_cosine(&[1.0, 0.0], &[64, 0]), Some(1.0));
        assert_eq!(question_cosine(&[1.0], &[255]), Some(-1.0));
    }

    #[test]
    fn aligned_followup_respects_a_named_correction() {
        assert!(is_explicit_turn_override_ask("不行，必须要一二级都有"));
        for update in ["配置改为按需加载", "配置：改为按需加载", "配置，改为按需加载"] {
            assert!(aligned_update_matches(update, "配置"));
        }
        assert!(!aligned_update_matches("配置改为按需加载", "订单超时取消怎么定？"));
        assert!(aligned_update_matches("不行，必须要一二级都有", "一级和二级"));
        assert!(aligned_update_matches("推理级别改成xhigh", "修改默认模型 推理级别为 high"));
        assert!(!aligned_update_matches("推理级别改成xhigh", "修改默认模型"));
        assert!(!is_explicit_turn_override_ask("可以换成离线模式吗？"));
        assert!(!is_explicit_turn_override_ask("Can we switch to offline mode?"));
        assert!(is_explicit_turn_override_ask("不对，已改为离线模式。"));
        assert!(is_explicit_turn_override_ask("不是已经换成离线模式了吗？"));
        assert!(!is_explicit_turn_override_ask("有没有办法可以提高上传的速度或者效率"));
    }

    #[test]
    fn symbol_lookup_does_not_capture_a_whole_question() {
        assert!(bare_symbol("reportEvent"));
        assert!(bare_symbol("add_scheme_node"));
        assert!(!bare_symbol("Why do Pi commands /model and /new not work in Mira chat?"));
        assert!(!bare_symbol("Markdown"));
    }

    #[test]
    fn compound_questions_preserve_punctuation_and_do_not_recurse() {
        let q = "项目经理换人后能看历史报表吗？之前在线核实的是哪个项目，实际登录验收了吗？";
        assert_eq!(linked_clauses(q), Some(("项目经理换人后能看历史报表吗？", "之前在线核实的是哪个项目，实际登录验收了吗？")));
        assert!(linked_clauses("网站的行业分类，只有一级没有二级可以吗？").is_none());
    }

    #[test]
    fn history_cue_is_about_a_previous_answer_not_a_chat_product() {
        assert!(!PRIOR_ANSWER_RE.is_match("Why do Pi commands /model and /new not work in Mira chat?"));
        assert!(PRIOR_ANSWER_RE.is_match("历史条数调到多少，为什么当时没发布？"));
        assert!(wants_prior_answer("What was decided in our previous chat?"));
        assert!(wants_prior_answer("上次本地启动项目你是怎么回答的？"));
        assert!(!wants_prior_answer("本地启动项目后，如何回答用户的图片处理问题？"));
        assert!(!wants_prior_answer("What is the current setting after our previous chat?"));
        assert!(is_explicit_turn_override_ask("不行，必须要一二级都有"));
        assert!(is_explicit_turn_override_ask("不对，产品的信息你要接入啊"));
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
        for route in ["evidence", "search"] {
            let receipt = crate::route::execute_route_opts(&vault, &mut con, route, "订单超时取消怎么定", true, false).unwrap();
            assert!(receipt.contains("15 分钟") && receipt.contains("Redis") && receipt.contains("superseded earlier turn"));
        }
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
        let ctx = RecallProjectCtx { project_root: "/Users/dev/repos/planops".into(), project_name: "planops".into(), ..Default::default() };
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

    #[test]
    fn reg38_disk_revalidation_and_project_context_unknown_isolation() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = std::env::temp_dir().join(format!(
            "lmemory-reg38-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(23)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let cache = base.join("cache");
        let state = base.join("state");
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/DemoApp")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/通用")).unwrap();
        fs::create_dir_all(vault.join("01 项目")).unwrap();
        _env.set("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned());
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");

        let proj_rule = vault.join("02 经验与方法/防错规则/项目/DemoApp/2026-12-16｜部署前检查.md");
        fs::write(&proj_rule, "---\ntitle: DemoApp 部署前检查\ntype: guardrail\nscope: project\nproject: DemoApp\nproject_root: /opt/demo-app\nstatus: active\ndate: 2026-12-16\nwhen: \"部署检查\"\n---\n\n# DemoApp 部署前检查\n\n- 正确规则：DemoApp 发布前必须跑灰度健康检查。\n").unwrap();
        let glob_rule = vault.join("02 经验与方法/防错规则/通用/2026-12-16｜提交前验证.md");
        fs::write(&glob_rule, "---\ntitle: 通用提交前验证\ntype: guardrail\nscope: global\nstatus: active\ndate: 2026-12-16\nwhen: \"提交检查\"\n---\n\n# 通用提交前验证\n\n- 正确规则：所有项目改完代码后先跑定向测试。\n").unwrap();
        let live_note = vault.join("01 项目/发布窗口说明.md");
        fs::write(&live_note, "---\ntitle: 发布窗口说明\nstatus: active\ndate: 2026-12-16\n---\n\n# 发布窗口说明\n\n生产发布窗口固定在周二和周四晚间 21:00。\n").unwrap();

        let mut con = index::connect(&index::cache_path(&vault)).unwrap();
        index::refresh(&vault, &mut con, true).unwrap();

        // 1) project_ctx == None must hide project guardrail, keep global guardrail, and emit scope_note.
        let (rcp_unknown, _) = crate::route::execute_route_with_project_status(&vault, &mut con, "correction", "部署检查 灰度健康检查", true, false, None).unwrap();
        assert!(!rcp_unknown.contains("DemoApp 发布前必须跑灰度健康检查"), "project guardrail leaked when project_ctx=None: {rcp_unknown}");
        assert!(rcp_unknown.contains("scope_note: project_context_unknown"), "expected scope_note: {rcp_unknown}");
        let (rcp_global, _) = crate::route::execute_route_with_project_status(&vault, &mut con, "correction", "提交检查 定向测试", true, false, None).unwrap();
        assert!(rcp_global.contains("先跑定向测试"), "global guardrail should remain visible: {rcp_global}");

        // 2) With matching project_ctx, DemoApp guardrail IS returned.
        let ctx_ok = RecallProjectCtx::from_arg("/opt/demo-app").unwrap();
        let (rcp_match, _) = crate::route::execute_route_with_project_status(&vault, &mut con, "correction", "部署检查", true, false, Some(&ctx_ok)).unwrap();
        assert!(rcp_match.contains("DemoApp 发布前必须跑灰度健康检查"), "matching project_ctx must see rule: {rcp_match}");

        // 3) Cooldown (refresh_first=false): modifying live_note content returns live disk lines (not stale cache).
        fs::write(&live_note, "---\ntitle: 发布窗口说明\nstatus: active\ndate: 2026-12-16\n---\n\n# 发布窗口说明\n\n生产发布窗口已调整为每周三晚间 22:30。\n").unwrap();
        let r_edited = recall_with_project(&vault, &mut con, "发布窗口", "", (5, 3), 1, false, true, None);
        assert!(r_edited.stale_index_detected, "expected stale_index_detected on edited file");
        assert!(!r_edited.hits.is_empty());
        assert!(r_edited.hits[0].snippets.iter().any(|s| s.text.contains("22:30")), "expected live snippet: {:?}", r_edited.hits[0].snippets);
        assert_eq!(r_edited.hits[0].score_breakdown.as_ref().map(|b| b.stale_revalidated), Some(true));

        // 4) Cooldown (refresh_first=false): marking superseded drops the hit and downgrades to stale_hits_dropped.
        fs::write(&live_note, "---\ntitle: 发布窗口说明\nstatus: superseded\ndate: 2026-12-16\n---\n\n# 发布窗口说明\n\n已废弃。\n").unwrap();
        let r_sup = recall_with_project(&vault, &mut con, "发布窗口", "", (5, 3), 1, false, true, None);
        assert_eq!(r_sup.confidence, "none", "superseded page during cooldown must be dropped: {:?}", r_sup.hits);
        assert!(r_sup.stale_index_detected);
        assert!(r_sup.refusal_reasons.iter().any(|r| r.gate_code == "stale_hits_dropped"), "reasons={:?}", r_sup.refusal_reasons);

        // 5) Cooldown (refresh_first=false): deleting the file drops it cleanly without empty header.
        fs::remove_file(&live_note).unwrap();
        let r_del = recall_with_project(&vault, &mut con, "发布窗口", "", (5, 3), 1, false, true, None);
        assert_eq!(r_del.confidence, "none");
        assert!(r_del.hits.is_empty());
        assert!(r_del.stale_index_detected);

        let _ = fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*HISTORY_QUOTE_RE, &*HISTORY_CTX_RE, &*PRIOR_ANSWER_RE, &*CURRENT_DECISION_RE, &*HISTORY_PROJECT_RE, &*EXPLICIT_ISO_DATE_RE, &*EXPLICIT_ZH_MD_RE, &*EXPLICIT_ZH_PERIOD_RE, &*QUOTED_SUBJECT_RE, &*PROPER_ASCII_WORD_RE, &*EXPLICIT_TURN_OVERRIDE_RE] {
        let _ = re.as_str();
    }
}
