use crate::associate::{self, AssocHit, ConflictInfo};
use crate::config::expand_tilde;
use crate::index::{self, load_answer_cards_map, page_card_hashes, RefreshStats};
use crate::markdown::{is_question_text, is_refusal_answer, split_frontmatter};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{
    analyze_query, char_bigrams, compact_norm, dice_similarity, is_cjk, is_cjk_bigram,
    latin_forms, latin_stem, tokens, QueryAnalysis, EURO_STOP, GENERIC_WORKFLOW_TERMS,
    LEXICON_CONTENT_ZH, LEXICON_GENERIC_ZH, ZH_QUERY_STOP,
};
use crate::zones;
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_LIMIT: usize = 5;
pub const COMPACT_LIMIT: usize = 3;
pub const DIRECT_FIRST: usize = 3;
pub const RANK1_ANS_MAX_CHARS: usize = 1400;
pub const RANK1_PASSAGE_MAX_CHARS: usize = 1250;
pub const COMPACT_SNIPPET_MAX_CHARS: usize = 160;

static HISTORY_QUOTE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"「([^\n]{4,512})」|『([^\n]{4,512})』|“([^\n]{4,512})”|"([^"\n]{4,512})""#)
        .unwrap()
});
static HISTORY_CTX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)之前问|当时问|那次问|历史对话|上次问|问过|问的|怎么答|说过什么|那次聊|\b(?:asked|said|conversation|chat|previously\s+asked)\b")
        .unwrap()
});
static DAY_REQ_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(\d{4}-\d{2}-\d{2}|\d{2}-\d{2})\b").unwrap());
static EXPLICIT_ISO_DATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?-u:\b)(20\d{2})[-/](\d{1,2})[-/](\d{1,2})(?-u:\b)").unwrap());
static EXPLICIT_ZH_MD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[^\d])(\d{1,2})\s*月\s*(\d{1,2})\s*[日号]").unwrap());
static EXPLICIT_ZH_PERIOD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[^\d])(\d{1,2})\s*月\s*(初|上旬|中|中旬|底|末|下旬)").unwrap());
static QUOTED_SUBJECT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"「([^」\n]{2,80})」|『([^』\n]{2,80})』|“([^”\n]{2,80})”|《([^》\n]{2,80})》|"([^"\n]{2,80})""#)
        .unwrap()
});

#[derive(Debug, Clone, Serialize)]
pub struct SnippetLine {
    pub line: usize,
    pub end_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecallHit {
    pub rel: String,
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
    pub kb: String, // declared | clippings | auto
    pub tier: String,
    pub status: String,
    pub score: f64,
    pub title: String,
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub signals: String,
    pub snippets: Vec<SnippetLine>,
}

#[derive(Debug, Clone, Serialize)]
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
    pub confidence: String, // high | medium | low | none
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

#[derive(Debug, Clone)]
struct TurnMatch {
    #[allow(dead_code)]
    turn_id: i64,
    ask_raw: String,
    ans_raw: String,
    #[allow(dead_code)]
    hm: String,
    ask_line: usize,
    ans_line: usize,
    is_refusal: bool,
    is_digest: bool,
    is_exact_ask: bool,
    #[allow(dead_code)]
    ask_cov: f64,
    q_in_ask_bgs: f64,
    turn_score: f64,
}

fn parse_hm_minutes(hm: &str) -> Option<u32> {
    let bytes = hm.as_bytes();
    if bytes.len() == 5 && bytes[2] == b':' {
        let h: u32 = hm[0..2].parse().ok()?;
        let m: u32 = hm[3..5].parse().ok()?;
        if h < 24 && m < 60 {
            return Some(h * 60 + m);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn score_turn_candidate(
    tid: i64,
    ask_raw: String,
    ans_raw: String,
    ask_norm: &str,
    hm: String,
    ask_line: usize,
    ans_line: usize,
    is_ref: bool,
    is_dig: bool,
    fts_sc: f64,
    qa: &QueryAnalysis,
    tok_weights: &HashMap<String, f64>,
    total_query_weight: f64,
) -> TurnMatch {
    let ask_tok_set: HashSet<String> = tokens(&ask_raw).into_iter().collect();
    let ans_tok_set: HashSet<String> = tokens(&ans_raw).into_iter().collect();
    let mut ask_w = 0.0;
    let mut union_w = 0.0;
    for (qt, &w) in tok_weights {
        let stem = latin_stem(qt);
        let in_ask = ask_tok_set.contains(qt)
            || (stem != *qt && ask_tok_set.iter().any(|t| t.starts_with(&stem)));
        let in_ans = ans_tok_set.contains(qt)
            || (stem != *qt && ans_tok_set.iter().any(|t| t.starts_with(&stem)));
        if in_ask {
            ask_w += w;
        }
        if in_ask || in_ans {
            union_w += w;
        }
    }
    let ask_cov = (ask_w / total_query_weight).clamp(0.0, 1.0);
    let union_cov = (union_w / total_query_weight).clamp(0.0, 1.0);

    let ask_bgs = char_bigrams(ask_norm);
    let dice = dice_similarity(&qa.char_bgs, &ask_bgs);
    let q_in_ask = if qa.char_bgs.len() >= 4 && !ask_bgs.is_empty() {
        qa.char_bgs.intersection(&ask_bgs).count() as f64 / qa.char_bgs.len() as f64
    } else {
        dice
    };
    let mut align = dice.max(q_in_ask * 0.96);
    let exact_eq = !qa.norm.is_empty() && ask_norm == qa.norm;
    let prefix_exact = !qa.norm.is_empty()
        && qa.norm.chars().count() >= 14
        && (exact_eq || ask_norm.starts_with(&qa.norm));
    if prefix_exact {
        align = align.max(0.96);
    }
    let is_exact_ask = !is_ref
        && !is_dig
        && !ans_raw.trim().is_empty()
        && (exact_eq || prefix_exact || (ask_cov >= 0.68 && align >= 0.68) || align >= 0.85);

    let base_fts = if is_exact_ask {
        fts_sc.clamp(0.0, 20.0) * 0.25
    } else {
        fts_sc.max(0.0) * (0.55 + union_cov)
    };
    let ans_low = ans_raw.to_lowercase();
    let ans_anchor_hits = qa
        .anchors
        .iter()
        .filter(|a| {
            let al = a.to_lowercase();
            ans_low.contains(&al) || ans_tok_set.contains(&al)
        })
        .count();

    let mut t_score = base_fts;
    if ask_cov >= 0.55 || align >= 0.65 {
        t_score += 95.0 * ask_cov * align + 35.0 * union_cov + (ans_anchor_hits.min(3) as f64) * 8.0;
    } else if !is_ref && !is_dig && (union_cov >= 0.35 || ans_anchor_hits >= 1) {
        // Screenshot / short prompt turn where technical identifiers live in the assistant's reply
        t_score += 46.0 * union_cov + (ans_anchor_hits.min(4) as f64) * 14.0;
    }
    if exact_eq {
        t_score += 260.0;
    } else if prefix_exact {
        t_score += 220.0;
    }
    // When the same question was asked repeatedly (same day or migrated across agents),
    // prefer non-stub answers (>= 120 chars) and strictly newer timestamps (HH:MM > --:--)!
    if !is_dig && !is_ref && !ans_raw.is_empty() {
        t_score += 4.0;
        if is_exact_ask {
            let ans_chars = ans_raw.chars().count();
            t_score += 14.0 * (ans_chars.min(120) as f64 / 120.0);
            if let Some(mins) = parse_hm_minutes(&hm) {
                t_score += 18.0 + 6.0 * (mins as f64 / 1440.0);
            }
            t_score += 0.25 * (ask_line.min(4000) as f64 / 4000.0);
        }
    }

    TurnMatch {
        turn_id: tid,
        ask_raw,
        ans_raw,
        hm,
        ask_line,
        ans_line,
        is_refusal: is_ref,
        is_digest: is_dig,
        is_exact_ask,
        ask_cov,
        q_in_ask_bgs: align,
        turn_score: t_score,
    }
}

fn next_prefix_bound(s: &str) -> String {
    let mut chars: Vec<char> = s.chars().collect();
    while let Some(c) = chars.pop() {
        if let Some(next_c) = char::from_u32(c as u32 + 1) {
            chars.push(next_c);
            return chars.into_iter().collect();
        }
    }
    "\u{10FFFF}".to_string()
}

fn select_fts_tokens(
    qa: &QueryAnalysis,
    df_map: &HashMap<String, usize>,
    max_n: usize,
    skip_generic: bool,
) -> Vec<String> {
    let anchor_lows: Vec<String> = qa.anchors.iter().map(|a| a.to_lowercase()).collect();
    let mut ranked: Vec<(bool, bool, usize, usize, &String)> = qa
        .raw_tokens
        .iter()
        .map(|tok| {
            let is_gen =
                GENERIC_WORKFLOW_TERMS.contains(tok.as_str()) || LEXICON_GENERIC_ZH.contains(tok);
            let is_anc = anchor_lows.iter().any(|a| a.contains(tok.as_str()));
            let df = *df_map.get(tok).unwrap_or(&0);
            let eff_df = if df == 0 { 1 } else { df };
            (is_anc, !is_gen, eff_df, tok.len(), tok)
        })
        .collect();
    if skip_generic {
        let non_gen_cnt = ranked.iter().filter(|x| x.1).count();
        if non_gen_cnt >= 3 {
            ranked.retain(|x| x.1 || x.0);
        }
    }
    // Sort: anchors first, non-generic first, lowest DF first, longer token first
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| b.3.cmp(&a.3))
    });
    ranked.into_iter().take(max_n).map(|x| x.4.clone()).collect()
}

fn single_line_clean(s: &str, max_chars: usize) -> String {
    let collapsed = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let red = redact(&collapsed);
    if red.chars().count() <= max_chars {
        red
    } else {
        let cut: String = red.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn fts_or_query(toks: &[String]) -> Option<String> {
    let parts: Vec<String> = toks
        .iter()
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\""))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

fn build_snippets_for_hit(
    con: &Connection,
    vault: &Path,
    rid: i64,
    rel: &str,
    canon_rel: &str,
    doc_type: &str,
    qa: &QueryAnalysis,
    best_turn: Option<&TurnMatch>,
    is_rank1: bool,
    lines_budget: usize,
) -> Vec<SnippetLine> {
    if lines_budget == 0 {
        return Vec::new();
    }
    let full_path = vault.join(rel);
    let Ok(raw_text) = fs::read_to_string(&full_path) else {
        return Vec::new();
    };
    let (meta, _) = split_frontmatter(&raw_text);
    if is_secret_page(canon_rel, &meta) {
        return Vec::new();
    }
    let ans_cap = if is_rank1 {
        RANK1_ANS_MAX_CHARS
    } else {
        COMPACT_SNIPPET_MAX_CHARS
    };

    if doc_type == "session-excerpt" {
        // Always evaluate all non-digest captured turns on `rid` when Rank #1 (or when `best_turn`
        // wasn't already an exact non-digest match) so multi-turn sessions always emit the exact right turn!
        let mut chosen_turn: Option<TurnMatch> = best_turn
            .filter(|t| !t.is_digest && !t.ans_raw.trim().is_empty())
            .cloned();
        let need_rescan = is_rank1
            || chosen_turn
                .as_ref()
                .map_or(true, |t| t.q_in_ask_bgs < 0.90);
        let anchor_lows: Vec<String> = qa.anchors.iter().map(|a| a.to_lowercase()).collect();
        let mut runner_up: Option<TurnMatch> = None;
        if need_rescan {
            if let Ok(mut stmt) = con.prepare(
                "SELECT turn_id, ask_raw, ans_raw, ask_norm, ask_line, ans_line, is_refusal
                 FROM turns WHERE rid = ?1 AND is_digest = 0 ORDER BY turn_idx ASC",
            ) {
                let qset: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();
                let mut scored_turns: Vec<(f64, TurnMatch)> = Vec::new();
                if let Ok(rows) = stmt.query_map(params![rid], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)? as usize,
                        r.get::<_, i64>(5)? as usize,
                        r.get::<_, i64>(6)? != 0,
                    ))
                }) {
                    for row in rows.flatten() {
                        let (tid, ask_r, ans_r, ask_n, ask_l, ans_l, is_ref) = row;
                        if ans_r.trim().is_empty() || is_ref {
                            continue;
                        }
                        let ask_toks = tokens(&ask_r);
                        let ans_toks = tokens(&ans_r);
                        let is_spec = |tok: &str| {
                            !GENERIC_WORKFLOW_TERMS.contains(tok)
                                && !LEXICON_GENERIC_ZH.contains(tok)
                        };
                        let mut w_ask = 0.0;
                        for t in &ask_toks {
                            if qset.contains(t.as_str()) {
                                w_ask += if is_spec(t) { 5.0 } else { 2.0 };
                            }
                        }
                        let mut w_ans = 0.0;
                        let mut seen_ans: HashSet<&str> = HashSet::new();
                        for t in &ans_toks {
                            if qset.contains(t.as_str()) && seen_ans.insert(t.as_str()) {
                                w_ans += if !is_cjk_bigram(t) && t.len() >= 3 {
                                    3.6
                                } else if is_spec(t) {
                                    1.8
                                } else {
                                    0.4
                                };
                            }
                        }
                        let ask_low = ask_r.to_lowercase();
                        let ans_low = ans_r.to_lowercase();
                        let anc_ask = anchor_lows.iter().filter(|a| ask_low.contains(a.as_str())).count();
                        let anc_ans = anchor_lows.iter().filter(|a| ans_low.contains(a.as_str())).count();

                        let abgs = char_bigrams(&ask_n);
                        let dice = dice_similarity(&qa.char_bgs, &abgs);
                        let q_in_a = if qa.char_bgs.is_empty() {
                            0.0
                        } else {
                            qa.char_bgs.intersection(&abgs).count() as f64
                                / qa.char_bgs.len() as f64
                        };
                        let exact_bonus = if !qa.norm.is_empty() && ask_n == qa.norm {
                            500.0
                        } else if qa.norm.chars().count() >= 10 && ask_n.starts_with(&qa.norm) {
                            260.0
                        } else {
                            0.0
                        };
                        let ans_bonus = if exact_bonus > 0.0 {
                            (ans_r.chars().count().min(900) as f64 / 900.0) * 18.0
                        } else {
                            0.0
                        };
                        let sc = exact_bonus
                            + ans_bonus
                            + w_ask
                            + w_ans
                            + (anc_ask as f64) * 20.0
                            + (anc_ans as f64) * 18.0
                            + q_in_a.max(dice) * 65.0;
                        scored_turns.push((
                            sc,
                            TurnMatch {
                                turn_id: tid,
                                ask_raw: ask_r,
                                ans_raw: ans_r,
                                hm: String::new(),
                                ask_line: ask_l,
                                ans_line: ans_l,
                                is_refusal: is_ref,
                                is_digest: false,
                                is_exact_ask: false,
                                ask_cov: 0.0,
                                q_in_ask_bgs: q_in_a.max(dice),
                                turn_score: sc,
                            },
                        ));
                    }
                }
                scored_turns.sort_by(|a, b| {
                    b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal)
                });
                if let Some((_, bt)) = scored_turns.first() {
                    let chosen_comb = format!("{}\n{}", bt.ask_raw, bt.ans_raw).to_lowercase();
                    if is_rank1 && !anchor_lows.is_empty() {
                        for (_, cand) in scored_turns.iter().skip(1) {
                            if cand.turn_id == bt.turn_id {
                                continue;
                            }
                            let c_comb = format!("{}\n{}", cand.ask_raw, cand.ans_raw).to_lowercase();
                            let covers_missing_anchor = anchor_lows
                                .iter()
                                .any(|a| !chosen_comb.contains(a.as_str()) && c_comb.contains(a.as_str()));
                            if covers_missing_anchor {
                                runner_up = Some(cand.clone());
                                break;
                            }
                        }
                    }
                    chosen_turn = Some(bt.clone());
                }
            }
        }

        if let Some(t) = chosen_turn {
            let mut out = Vec::new();
            let ask_snip = single_line_clean(&t.ask_raw, COMPACT_SNIPPET_MAX_CHARS);
            if !ask_snip.is_empty() && !t.is_digest {
                out.push(SnippetLine {
                    line: t.ask_line.max(1),
                    end_line: None,
                    text: format!("- **问**：{ask_snip}"),
                });
            }
            let label = if zones::lang(vault) == "en" {
                "**A**: "
            } else {
                "**答**："
            };
            if !t.ans_raw.trim().is_empty() {
                let ans_snip = single_line_clean(&t.ans_raw, ans_cap);
                out.push(SnippetLine {
                    line: t.ans_line.max(t.ask_line + 1),
                    end_line: None,
                    text: if t.is_digest {
                        ans_snip
                    } else {
                        format!("{label}{ans_snip}")
                    },
                });
            }
            if is_rank1 {
                if let Some(ru) = runner_up {
                    let ru_snip = single_line_clean(&ru.ans_raw, 220);
                    if !ru_snip.is_empty() {
                        out.push(SnippetLine {
                            line: ru.ans_line.max(ru.ask_line + 1),
                            end_line: None,
                            text: format!("{label}{ru_snip}"),
                        });
                    }
                }
            }
            if !out.is_empty() {
                if !is_rank1 && out.len() > 1 {
                    // For Rank #2/#3 in compact mode, keep just the concise answer line (<=160 chars)
                    return vec![out.pop().unwrap()];
                }
                return out;
            }
        }
    }

    // Non-excerpt page (rule, project, topic, KB, etc.): score lines and build contiguous passage on Rank #1
    let lines: Vec<&str> = raw_text.lines().collect();
    let qset: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();
    let mut in_fm = lines.first().map_or(false, |l| l.trim() == "---");
    let mut scored: Vec<(usize, usize, String)> = Vec::new(); // (overlap, 1-based line, text)
    for (idx0, &raw_l) in lines.iter().enumerate() {
        if in_fm {
            if idx0 > 0 && raw_l.trim() == "---" {
                in_fm = false;
            }
            continue;
        }
        let s = raw_l.trim();
        if s.is_empty() || s == "---" {
            continue;
        }
        let ltoks: HashSet<String> = tokens(s).into_iter().collect();
        let n = qset.iter().filter(|&&qt| ltoks.contains(qt)).count();
        if n > 0 {
            scored.push((n, idx0 + 1, s.to_string()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    if is_rank1 && lines_budget == 1 {
        let mut body_lines: Vec<(usize, &str)> = Vec::new();
        let mut fm_state = lines.first().map_or(false, |l| l.trim() == "---");
        let mut total_body_chars = 0usize;
        for (idx0, &raw_l) in lines.iter().enumerate() {
            if fm_state {
                if idx0 > 0 && raw_l.trim() == "---" {
                    fm_state = false;
                }
                continue;
            }
            let s = raw_l.trim();
            if s.is_empty() || s == "---" || s.starts_with('#') {
                continue;
            }
            total_body_chars += s.chars().count() + 1;
            body_lines.push((idx0, s));
        }

        let non_heading_anchor = scored.iter().find(|x| !x.2.starts_with('#'));
        if !body_lines.is_empty()
            && (doc_type == "correction"
                || canon_rel.contains("｜纠正｜")
                || non_heading_anchor.is_none()
                || total_body_chars <= RANK1_PASSAGE_MAX_CHARS)
        {
            let start_idx0 = body_lines[0].0;
            let mut end_idx0 = start_idx0;
            let mut parts = Vec::new();
            let mut chars = 0usize;
            for &(idx0, s) in body_lines.iter().take(40) {
                let add_len = s.chars().count() + usize::from(!parts.is_empty());
                if !parts.is_empty() && chars + add_len > RANK1_PASSAGE_MAX_CHARS {
                    break;
                }
                parts.push(s.to_string());
                chars += add_len;
                end_idx0 = idx0;
            }
            let joined = single_line_clean(&parts.join(" "), RANK1_PASSAGE_MAX_CHARS);
            return vec![SnippetLine {
                line: start_idx0 + 1,
                end_line: if end_idx0 > start_idx0 {
                    Some(end_idx0 + 1)
                } else {
                    None
                },
                text: joined,
            }];
        }

        if let Some(anchor) = non_heading_anchor {
            let center_idx0 = anchor.1 - 1;
            let start_idx0 = center_idx0;
            let mut end_idx0 = center_idx0;
            let mut parts = vec![lines[center_idx0].trim().to_string()];
            let mut chars = parts[0].chars().count();
            for j in (center_idx0 + 1)..lines.len().min(center_idx0 + 28) {
                let cur = lines[j].trim();
                if cur.starts_with("# ") || cur.starts_with("## ") || cur == "---" {
                    break;
                }
                if cur.is_empty() || cur.starts_with('#') {
                    continue;
                }
                if chars + cur.chars().count() + 1 > RANK1_PASSAGE_MAX_CHARS {
                    break;
                }
                parts.push(cur.to_string());
                chars += cur.chars().count() + 1;
                end_idx0 = j;
            }
            let joined = single_line_clean(&parts.join(" "), RANK1_PASSAGE_MAX_CHARS);
            return vec![SnippetLine {
                line: start_idx0 + 1,
                end_line: if end_idx0 > start_idx0 {
                    Some(end_idx0 + 1)
                } else {
                    None
                },
                text: joined,
            }];
        }
    }

    let mut picked: Vec<SnippetLine> = scored
        .into_iter()
        .take(lines_budget)
        .map(|(_, ln, txt)| SnippetLine {
            line: ln,
            end_line: None,
            text: single_line_clean(&txt, if is_rank1 { RANK1_PASSAGE_MAX_CHARS } else { COMPACT_SNIPPET_MAX_CHARS }),
        })
        .collect();
    picked.sort_by_key(|s| s.line);
    picked
}

fn try_historical_quoted_recall(
    con: &Connection,
    vault: &Path,
    query: &str,
    scope_rel: &str,
    stats: &RefreshStats,
) -> Option<RecallResult> {
    let caps = HISTORY_QUOTE_RE.captures(query)?;
    let quoted = (1..=4).find_map(|i| caps.get(i).map(|m| m.as_str()))?;
    let m0 = caps.get(0)?;
    let context = format!("{} {}", &query[..m0.start()], &query[m0.end()..]);
    if !HISTORY_CTX_RE.is_match(&context) {
        return None;
    }
    let day_suffix = DAY_REQ_RE.captures(&context)?.get(1)?.as_str();
    let q_norm = compact_norm(quoted);
    if q_norm.chars().count() < 6 {
        return None;
    }

    let mut stmt = con
        .prepare(
            "SELECT dm.rid, dm.rel, dm.canon_rel, dm.tier, dm.status, dm.doc_type, dm.date, dm.title_raw, dm.how,
                    t.turn_id, t.ask_raw, t.ans_raw, t.ask_line, t.ans_line
             FROM turns t
             JOIN docs_meta dm ON dm.rid = t.rid
             WHERE t.ask_norm = ?1 AND t.is_digest = 0 AND t.is_refusal = 0 AND dm.kb_kind = '' AND dm.tier <> 'dead'
             ORDER BY dm.rel ASC, t.turn_idx ASC",
        )
        .ok()?;
    let rows: Vec<(
        i64,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        String,
        usize,
        usize,
    )> = stmt
        .query_map(params![q_norm], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, i64>(12)? as usize,
                r.get::<_, i64>(13)? as usize,
            ))
        })
        .ok()?
        .filter_map(Result::ok)
        .filter(|r| {
            r.6.ends_with(day_suffix)
                && (scope_rel.is_empty()
                    || r.1 == scope_rel
                    || r.1.starts_with(&format!("{scope_rel}/")))
        })
        .collect();

    if rows.is_empty() {
        return Some(RecallResult {
            hits: Vec::new(),
            assoc: Vec::new(),
            kb: Vec::new(),
            kb_confidence: None,
            conflict: None,
            confidence: "none".to_string(),
            margin: 0.0,
            strong: 0,
            partial: false,
            clipped: false,
            query_tokens: Vec::new(),
            stats: stats.clone(),
            asked: Vec::new(),
            asked_lead: false,
            missing_identifiers: Vec::new(),
            history_matches: Some(0),
            unseen_note: None,
        });
    }

    let match_count = rows.len();
    let mut hits = Vec::new();
    for (idx, r) in rows.into_iter().take(DEFAULT_LIMIT).enumerate() {
        let cap = if idx == 0 {
            RANK1_ANS_MAX_CHARS
        } else {
            COMPACT_SNIPPET_MAX_CHARS
        };
        let label = if zones::lang(vault) == "en" {
            "**A**: "
        } else {
            "**答**："
        };
        hits.push(RecallHit {
            rel: r.1,
            tier: r.3,
            status: r.4,
            doc_type: r.5,
            date: r.6,
            title: r.7,
            how: r.8,
            score: 100.0,
            conflict: None,
            generated_answer: None,
            snippets: vec![SnippetLine {
                line: r.13,
                end_line: None,
                text: format!("{label}{}", single_line_clean(&r.11, cap)),
            }],
        });
    }
    Some(RecallResult {
        hits,
        assoc: Vec::new(),
        kb: Vec::new(),
        kb_confidence: None,
        conflict: None,
        confidence: if match_count == 1 {
            "high".to_string()
        } else {
            "low".to_string()
        },
        margin: if match_count == 1 { 9.9 } else { 1.0 },
        strong: 4,
        partial: false,
        clipped: false,
        query_tokens: tokens(quoted),
        stats: stats.clone(),
        asked: Vec::new(),
        asked_lead: false,
        missing_identifiers: Vec::new(),
        history_matches: Some(match_count),
        unseen_note: None,
    })
}

#[derive(Debug, Clone, Default)]
pub struct RecallProjectCtx {
    pub project_root: String,
    pub project_name: String,
}

impl RecallProjectCtx {
    pub fn from_arg(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.is_empty() {
            return None;
        }
        if t.contains('/') || t.contains('\\') || t.starts_with('~') {
            let root = crate::config::project_root(t);
            let name = Path::new(&root)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            Some(Self {
                project_root: root,
                project_name: name,
            })
        } else {
            Some(Self {
                project_root: String::new(),
                project_name: t.to_string(),
            })
        }
    }

    pub fn matches_doc(&self, doc_project: &str, doc_project_root: &str) -> bool {
        let root_ok = !self.project_root.is_empty()
            && !doc_project_root.is_empty()
            && doc_project_root.eq_ignore_ascii_case(&self.project_root);
        let name_ok = !self.project_name.is_empty()
            && !doc_project.is_empty()
            && doc_project.eq_ignore_ascii_case(&self.project_name);
        root_ok || name_ok
    }
}

pub fn recall(
    vault: &Path,
    con: &mut Connection,
    query: &str,
    scope_rel: &str,
    limit: usize,
    lines_budget: usize,
    refresh_first: bool,
    gate: bool,
) -> RecallResult {
    recall_with_project(
        vault,
        con,
        query,
        scope_rel,
        limit,
        lines_budget,
        refresh_first,
        gate,
        None,
    )
}

pub fn recall_with_project(
    vault: &Path,
    con: &mut Connection,
    query: &str,
    scope_rel: &str,
    limit: usize,
    lines_budget: usize,
    refresh_first: bool,
    gate: bool,
    project_ctx: Option<&RecallProjectCtx>,
) -> RecallResult {
    let stats = if refresh_first {
        index::refresh(vault, con, false).unwrap_or_default()
    } else {
        RefreshStats::default()
    };

    let scope_clean = scope_rel.replace('\\', "/").trim_matches('/').to_string();
    if gate {
        if let Some(hist) =
            try_historical_quoted_recall(con, vault, query, &scope_clean, &stats)
        {
            return hist;
        }
    }

    let qa = analyze_query(query);
    let (exact_query_days, query_month_periods) = extract_query_date_cues(query);
    if qa.raw_tokens.is_empty() {
        return RecallResult {
            hits: Vec::new(),
            assoc: Vec::new(),
            kb: Vec::new(),
            kb_confidence: None,
            conflict: None,
            confidence: "none".to_string(),
            margin: 0.0,
            strong: 0,
            partial: false,
            clipped: false,
            query_tokens: Vec::new(),
            stats,
            asked: Vec::new(),
            asked_lead: false,
            missing_identifiers: Vec::new(),
            history_matches: None,
            unseen_note: None,
        };
    }

    let n_live_docs: usize = con
        .query_row(
            "SELECT COUNT(*) FROM docs_meta WHERE tier <> 'dead' AND kb_kind = ''",
            [],
            |r| r.get(0),
        )
        .unwrap_or(1)
        .max(1);

    // 1. Load DF for query tokens + conservative Latin inflections + stems
    let mut df_map: HashMap<String, usize> = HashMap::new();
    let mut form_variants: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = con
            .prepare("SELECT df FROM term_stats WHERE term = ?1")
            .unwrap();
        for tok in &qa.raw_tokens {
            let mut d: usize = stmt.query_row(params![tok], |r| r.get(0)).unwrap_or(0);
            let mut hit_forms = Vec::new();
            if !is_cjk_bigram(tok) && tok.is_ascii() {
                for f in latin_forms(tok) {
                    let fd: usize = stmt.query_row(params![&f], |r| r.get(0)).unwrap_or(0);
                    if fd > 0 {
                        d = d.max(fd);
                        if hit_forms.len() < 4 {
                            hit_forms.push(f);
                        }
                    }
                }
            }
            if !hit_forms.is_empty() {
                form_variants.insert(tok.clone(), hit_forms);
            }
            if d == 0 && !is_cjk_bigram(tok) {
                let stem = latin_stem(tok);
                if stem != *tok {
                    d = stmt.query_row(params![stem], |r| r.get(0)).unwrap_or(0);
                }
                if d == 0 && stem.len() >= 4 {
                    let prefix_like = format!("{stem}%");
                    d = con
                        .query_row(
                            "SELECT COALESCE(SUM(df), 0) FROM term_stats WHERE term LIKE ?1",
                            params![prefix_like],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                }
            }
            df_map.insert(tok.clone(), d);
        }
    }

    // Compute IDF weight for each query content token
    let mut tok_weights: HashMap<String, f64> = HashMap::new();
    for tok in &qa.content_tokens {
        let df = *df_map.get(tok).unwrap_or(&0);
        let base_idf = ((n_live_docs as f64 + 1.0) / (df as f64 + 1.0)).ln() + 1.0;
        let is_generic =
            GENERIC_WORKFLOW_TERMS.contains(tok.as_str()) || LEXICON_GENERIC_ZH.contains(tok);
        let w = if is_generic {
            base_idf * 0.28
        } else if !is_cjk_bigram(tok) && tok.len() >= 4 {
            base_idf * 1.35
        } else {
            base_idf
        };
        tok_weights.insert(tok.clone(), w);
    }
    let total_query_weight: f64 = tok_weights.values().sum::<f64>().max(1.0);

    let exp_dir = zones::experience_rel(vault);
    let sk_dir = zones::skills_rel(vault);
    let scope_matches_special = !scope_clean.is_empty()
        && (scope_clean.starts_with(&exp_dir) || scope_clean.starts_with(&sk_dir));

    let in_scope = |rel: &str| -> bool {
        if !scope_matches_special
            && (rel.starts_with(&format!("{exp_dir}/")) || rel.starts_with(&format!("{sk_dir}/")))
        {
            return false;
        }
        if scope_clean.is_empty() {
            true
        } else {
            rel == scope_clean || rel.starts_with(&format!("{scope_clean}/"))
        }
    };

    // 2. Stage A: Turn-level candidate retrieval & alignment (`turns_fts` + B-tree prefix `ask_norm`)
    let mut best_turn_by_rid: HashMap<i64, TurnMatch> = HashMap::new();
    let mut turn_cand_rows: HashMap<
        i64,
        (i64, String, String, String, String, usize, usize, bool, bool, f64),
    > = HashMap::new();

    let mut turn_fts_toks = select_fts_tokens(&qa, &df_map, 12, true);
    for t in turn_fts_toks.clone() {
        if let Some(forms) = form_variants.get(&t) {
            for f in forms {
                if !turn_fts_toks.contains(f) {
                    turn_fts_toks.push(f.clone());
                }
            }
        }
    }
    if let Some(fts_q) = fts_or_query(&turn_fts_toks) {
        if let Ok(mut stmt) = con.prepare(
            "SELECT t.turn_id, t.rid, t.ask_raw, t.ans_raw, t.ask_norm, t.hm, t.ask_line, t.ans_line,
                    t.is_refusal, t.is_digest, -bm25(turns_fts, 6.0, 1.2) AS sc
             FROM turns_fts
             JOIN turns t ON t.turn_id = turns_fts.rowid
             WHERE turns_fts MATCH ?1
             ORDER BY sc DESC
             LIMIT 90",
        ) {
            if let Ok(rows) = stmt.query_map(params![fts_q], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)? as usize,
                    r.get::<_, i64>(7)? as usize,
                    r.get::<_, i64>(8)? != 0,
                    r.get::<_, i64>(9)? != 0,
                    r.get::<_, f64>(10)?,
                ))
            }) {
                for row in rows.flatten() {
                    turn_cand_rows.insert(
                        row.0,
                        (
                            row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9, row.10,
                        ),
                    );
                }
            }
        }
    }

    // Fast B-tree index prefix lookup on `turns.ask_norm` (0.05ms vs 65ms full scan)
    let norm_chars = qa.norm.chars().count();
    if norm_chars >= 4 {
        let probe20: String = qa.norm.chars().take(20).collect();
        let bound20 = next_prefix_bound(&probe20);
        let mut prefix_hits = 0usize;
        if let Ok(mut stmt) = con.prepare(
            "SELECT turn_id, rid, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_refusal, is_digest
             FROM turns
             WHERE ask_norm = ?1 OR (ask_norm >= ?2 AND ask_norm < ?3)
             LIMIT 40",
        ) {
            if let Ok(rows) = stmt.query_map(params![qa.norm, probe20, bound20], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)? as usize,
                    r.get::<_, i64>(7)? as usize,
                    r.get::<_, i64>(8)? != 0,
                    r.get::<_, i64>(9)? != 0,
                ))
            }) {
                for row in rows.flatten() {
                    prefix_hits += 1;
                    turn_cand_rows.entry(row.0).or_insert((
                        row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9, 20.0,
                    ));
                }
            }
        }
        if prefix_hits == 0 && norm_chars >= 10 {
            let probe10: String = qa.norm.chars().take(10).collect();
            let bound10 = next_prefix_bound(&probe10);
            if let Ok(mut stmt) = con.prepare(
                "SELECT turn_id, rid, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_refusal, is_digest
                 FROM turns
                 WHERE ask_norm >= ?1 AND ask_norm < ?2
                 LIMIT 30",
            ) {
                if let Ok(rows) = stmt.query_map(params![probe10, bound10], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)? as usize,
                        r.get::<_, i64>(7)? as usize,
                        r.get::<_, i64>(8)? != 0,
                        r.get::<_, i64>(9)? != 0,
                    ))
                }) {
                    for row in rows.flatten() {
                        turn_cand_rows.entry(row.0).or_insert((
                            row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9, 18.0,
                        ));
                    }
                }
            }
        }
    }

    for (tid, (rid, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_ref, is_dig, fts_sc)) in
        turn_cand_rows
    {
        let cand = score_turn_candidate(
            tid,
            ask_raw,
            ans_raw,
            &ask_norm,
            hm,
            ask_line,
            ans_line,
            is_ref,
            is_dig,
            fts_sc,
            &qa,
            &tok_weights,
            total_query_weight,
        );

        // Never let a refused question-only turn overwrite a valid answered turn on the same page
        match best_turn_by_rid.get(&rid) {
            None => {
                best_turn_by_rid.insert(rid, cand);
            }
            Some(prev) => {
                let replace = if prev.is_refusal && !cand.is_refusal {
                    true
                } else if !prev.is_refusal && cand.is_refusal {
                    false
                } else {
                    cand.turn_score > prev.turn_score
                };
                if replace {
                    best_turn_by_rid.insert(rid, cand);
                }
            }
        }
    }

    // 3. Stage B: Document-level FTS5 retrieval + merging with Stage A
    let mut doc_base_scores: HashMap<i64, f64> = HashMap::new();
    let mut doc_fts_toks = select_fts_tokens(&qa, &df_map, 14, false);
    for t in doc_fts_toks.clone() {
        if let Some(forms) = form_variants.get(&t) {
            for f in forms {
                if !doc_fts_toks.contains(f) {
                    doc_fts_toks.push(f.clone());
                }
            }
        }
    }
    if let Some(fts_q) = fts_or_query(&doc_fts_toks) {
        if let Ok(mut stmt) = con.prepare(
            "SELECT rowid, -bm25(docs_fts, 5.0, 4.5, 1.0) AS sc
             FROM docs_fts
             WHERE docs_fts MATCH ?1
             ORDER BY sc DESC
             LIMIT 90",
        ) {
            if let Ok(rows) =
                stmt.query_map(params![fts_q], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))
            {
                for row in rows.flatten() {
                    doc_base_scores.insert(row.0, row.1.max(0.0));
                }
            }
        }
    }
    for (&rid, tm) in &best_turn_by_rid {
        doc_base_scores.entry(rid).or_insert(tm.turn_score * 0.25);
    }

    // Guarantee active `correction`, `guardrail`, and `rule` pages are always evaluated (~95 pages total, <0.1ms)
    // so short authoritative rules never fall outside `docs_fts LIMIT 90` on broad queries!
    if let Ok(mut rule_stmt) = con.prepare(
        "SELECT rid, name_norm, title_raw FROM docs_meta
         WHERE kb_kind = '' AND tier <> 'dead'
           AND ((doc_type IN ('correction', 'guardrail') AND status = 'active') OR tier = 'rule')",
    ) {
        if let Ok(rows) = rule_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (rrid, rname, rtitle) in rows.flatten() {
                if doc_base_scores.contains_key(&rrid) {
                    continue;
                }
                let tset: HashSet<String> = tokens(&rtitle).into_iter().collect();
                let hit = (!qa.norm.is_empty() && rname.contains(&qa.norm))
                    || qa.content_tokens.iter().any(|qt| tset.contains(qt));
                if hit {
                    doc_base_scores.insert(rrid, 10.0);
                }
            }
        }
    }

    // Backfill exact per-doc turn alignment for all `docs_fts` candidate `rid`s so multi-turn sessions
    // whose turn fell outside `turns_fts LIMIT 90` (or with multiple matching turns on the same page!)
    // still receive exact turn scoring and prefer the fuller, later answer!
    if let Ok(mut fill_stmt) = con.prepare(
        "SELECT turn_id, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_refusal, is_digest
         FROM turns WHERE rid = ?1",
    ) {
        let doc_rids: Vec<i64> = doc_base_scores.keys().copied().collect();
        for rid in doc_rids {
            if let Ok(rows) = fill_stmt.query_map(params![rid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)? as usize,
                    r.get::<_, i64>(6)? as usize,
                    r.get::<_, i64>(7)? != 0,
                    r.get::<_, i64>(8)? != 0,
                ))
            }) {
                for row in rows.flatten() {
                    let (tid, ask_raw, ans_raw, ask_norm, hm, ask_line, ans_line, is_ref, is_dig) =
                        row;
                    let cand = score_turn_candidate(
                        tid,
                        ask_raw,
                        ans_raw,
                        &ask_norm,
                        hm,
                        ask_line,
                        ans_line,
                        is_ref,
                        is_dig,
                        12.0,
                        &qa,
                        &tok_weights,
                        total_query_weight,
                    );
                    match best_turn_by_rid.get(&rid) {
                        None => {
                            best_turn_by_rid.insert(rid, cand);
                        }
                        Some(prev) => {
                            let replace = if prev.is_refusal && !cand.is_refusal {
                                true
                            } else if !prev.is_refusal && cand.is_refusal {
                                false
                            } else {
                                cand.turn_score > prev.turn_score
                            };
                            if replace {
                                best_turn_by_rid.insert(rid, cand);
                            }
                        }
                    }
                }
            }
        }
    }

    #[derive(Debug, Clone)]
    struct ScoredDoc {
        rid: i64,
        rel: String,
        canon_rel: String,
        tier: String,
        status: String,
        doc_type: String,
        date: String,
        title: String,
        how: String,
        kb_kind: String,
        kb_signals: String,
        source_url: String,
        #[allow(dead_code)]
        is_undistilled: bool,
        score: f64,
        idf_cov: f64,
        strong_count: usize,
        anchor_hits: usize,
        exact_memory_hit: bool,
        matched_terms: HashSet<String>,
    }

    let mut mem_cands: Vec<ScoredDoc> = Vec::new();
    let mut kb_cands: Vec<ScoredDoc> = Vec::new();
    let mut asked_pages: Vec<(String, f64)> = Vec::new();

    // Pre-expand query lookup terms (content_tokens + Latin stem matches + anchor tokens) for point lookups on `doc_terms`
    let mut lookup_terms: Vec<String> = Vec::new();
    let mut lookup_seen: HashSet<String> = HashSet::new();
    for qt in &qa.content_tokens {
        if lookup_seen.insert(qt.clone()) {
            lookup_terms.push(qt.clone());
        }
        if let Some(forms) = form_variants.get(qt) {
            for f in forms {
                if lookup_seen.insert(f.clone()) {
                    lookup_terms.push(f.clone());
                }
            }
        }
        if !is_cjk_bigram(qt) {
            let stem = latin_stem(qt);
            if stem != *qt && stem.len() >= 4 {
                if lookup_seen.insert(stem.clone()) {
                    lookup_terms.push(stem.clone());
                }
                let pat = format!("{stem}%");
                if let Ok(mut sstmt) =
                    con.prepare("SELECT term FROM term_stats WHERE term LIKE ?1 LIMIT 16")
                {
                    if let Ok(srows) = sstmt.query_map(params![pat], |r| r.get::<_, String>(0)) {
                        for st in srows.flatten() {
                            if lookup_seen.insert(st.clone()) {
                                lookup_terms.push(st);
                            }
                        }
                    }
                }
            }
        }
    }
    for anc in &qa.anchors {
        for at in tokens(anc) {
            if lookup_seen.insert(at.clone()) {
                lookup_terms.push(at);
            }
        }
    }
    for ident in &qa.upper_identifiers {
        let low = ident.to_lowercase();
        if lookup_seen.insert(low.clone()) {
            lookup_terms.push(low);
        }
    }
    lookup_terms.truncate(120);

    let dterm_sql = if lookup_terms.is_empty() {
        "SELECT term, in_title FROM doc_terms WHERE rid = ?1 AND 0".to_string()
    } else {
        let ph: String = (0..lookup_terms.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(",");
        format!("SELECT term, in_title FROM doc_terms WHERE rid = ?1 AND term IN ({ph})")
    };

    let mut meta_stmt = con
        .prepare(
            "SELECT rel, canon_rel, tier, status, doc_type, scope, date, project, project_root, title_raw, how, name_norm,
                    kb_kind, kb_signals, source_url, is_undistilled
             FROM docs_meta WHERE rid = ?1",
        )
        .unwrap();
    let mut dterm_stmt = con.prepare(&dterm_sql).unwrap();
    let mut doc_turns_stmt = con
        .prepare("SELECT ask_raw, ans_raw, is_refusal FROM turns WHERE rid = ?1 AND is_digest = 0")
        .unwrap();

    let mut anchor_present_in_vault: HashSet<String> = HashSet::new();
    let mut raw_doc_cache: HashMap<i64, String> = HashMap::new();
    let qset_all: HashSet<&str> = qa.raw_tokens.iter().map(String::as_str).collect();

    for (&rid, &base_bm25) in &doc_base_scores {
        let Ok((
            rel,
            canon_rel,
            tier,
            status,
            doc_type,
            doc_scope,
            date,
            project,
            doc_project_root,
            title_raw,
            how,
            name_norm,
            kb_kind,
            kb_signals,
            source_url,
            is_undist,
        )) = meta_stmt.query_row(params![rid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
                r.get::<_, i64>(15)? != 0,
            ))
        }) else {
            continue;
        };

        if !in_scope(&rel) {
            continue;
        }
        // Strict scope isolation for project-scoped guardrails (never leak across projects unless explicitly named)
        let mut guardrail_matches_ctx = false;
        if doc_type == "guardrail" && doc_scope == "project" {
            if let Some(ctx) = project_ctx {
                let matched = ctx.matches_doc(&project, &doc_project_root);
                let explicitly_asked = !project.is_empty()
                    && query.to_lowercase().contains(&project.to_lowercase());
                if !matched && !explicitly_asked {
                    continue;
                }
                guardrail_matches_ctx = matched;
            }
        }
        // Skip machine-generated logs unless explicitly scoped
        if scope_clean.is_empty() && status == "generated" {
            continue;
        }

        // Zero-disk-read `asked_only` check via SQLite `turns` table
        if kb_kind.is_empty() && is_undist && doc_type == "session-excerpt" {
            let already_answered = best_turn_by_rid.get(&rid).map_or(false, |tm| {
                !tm.is_refusal && !tm.is_digest && tm.ans_raw.trim().chars().count() >= 2
            });
            if !already_answered {
                let mut saw_question_only = false;
                let mut saw_substantive = false;
                if let Ok(rows) = doc_turns_stmt.query_map(params![rid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? != 0,
                    ))
                }) {
                    for row in rows.flatten() {
                        let (ask_r, ans_r, is_ref) = row;
                        let has_ans = !is_ref && !is_refusal_answer(&ans_r);
                        if has_ans && tokens(&ans_r).iter().any(|t| qset_all.contains(t.as_str())) {
                            saw_substantive = true;
                            break;
                        }
                        let ask_toks: HashSet<String> = tokens(&ask_r).into_iter().collect();
                        let matched_q = qa
                            .content_tokens
                            .iter()
                            .filter(|t| ask_toks.contains(*t))
                            .count();
                        let matched_non_gen = qa
                            .content_tokens
                            .iter()
                            .filter(|t| {
                                ask_toks.contains(*t)
                                    && !GENERIC_WORKFLOW_TERMS.contains(t.as_str())
                                    && !LEXICON_GENERIC_ZH.contains(*t)
                            })
                            .count();
                        if matched_non_gen >= 2 || (matched_q >= 1 && matched_q * 2 >= qa.content_tokens.len().max(1)) {
                            if !is_question_text(&ask_r)
                                || (has_ans && ans_r.trim().chars().count() >= 2)
                            {
                                saw_substantive = true;
                                break;
                            }
                            saw_question_only = true;
                        }
                    }
                }
                if saw_question_only && !saw_substantive {
                    asked_pages.push((rel, base_bm25));
                    continue;
                }
            }
        }

        // Fast point-lookup on `doc_terms` (O(|query|) instead of O(|doc|))
        let mut doc_term_map: HashMap<String, bool> = HashMap::new();
        if kb_kind.is_empty() && tier != "dead" {
            if !lookup_terms.is_empty() {
                let mut sql_params: Vec<&dyn rusqlite::ToSql> =
                    Vec::with_capacity(1 + lookup_terms.len());
                sql_params.push(&rid);
                for lt in &lookup_terms {
                    sql_params.push(lt);
                }
                if let Ok(rows) = dterm_stmt.query_map(rusqlite::params_from_iter(sql_params), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
                }) {
                    for (t, in_t) in rows.flatten() {
                        doc_term_map.insert(t, in_t);
                    }
                }
            }
        } else {
            let raw_text = raw_doc_cache
                .entry(rid)
                .or_insert_with(|| fs::read_to_string(vault.join(&rel)).unwrap_or_default());
            for t in tokens(raw_text) {
                doc_term_map.entry(t).or_insert(false);
            }
        }

        let mut matched_w = 0.0;
        let mut strong_count = 0usize;
        let mut title_hits = 0usize;
        let mut matched_terms = HashSet::new();

        for (qt, &w) in &tok_weights {
            let stem = latin_stem(qt);
            let hit_entry = doc_term_map
                .get_key_value(qt)
                .or_else(|| {
                    form_variants
                        .get(qt)
                        .and_then(|fs| fs.iter().find_map(|f| doc_term_map.get_key_value(f)))
                })
                .or_else(|| {
                    if stem != *qt {
                        doc_term_map.iter().find(|(k, _)| k.starts_with(&stem))
                    } else {
                        None
                    }
                });
            if let Some((_, &in_title)) = hit_entry {
                matched_w += w;
                matched_terms.insert(qt.clone());
                if in_title {
                    title_hits += 1;
                }
                let is_generic = GENERIC_WORKFLOW_TERMS.contains(qt.as_str())
                    || LEXICON_GENERIC_ZH.contains(qt);
                if !is_generic || in_title || w >= 1.6 {
                    strong_count += 1;
                }
            }
        }
        let idf_cov = (matched_w / total_query_weight).clamp(0.0, 1.0);

        // Zero-disk-read anchor matching via `doc_term_map` + `rel` + `title_raw` + `best_turn`
        let mut anchor_hits = 0usize;
        if !qa.anchors.is_empty() {
            let rel_title_low = format!("{} {}", rel.to_lowercase(), title_raw.to_lowercase());
            let best_turn_low = best_turn_by_rid.get(&rid).map(|tm| {
                format!(
                    "{} {}",
                    tm.ask_raw.to_lowercase(),
                    tm.ans_raw.to_lowercase()
                )
            });
            for anc in &qa.anchors {
                let alow = anc.to_lowercase();
                let anc_toks = tokens(&alow);
                let in_meta_or_turn = rel_title_low.contains(&alow)
                    || best_turn_low
                        .as_ref()
                        .map_or(false, |bt| bt.contains(&alow));
                let in_dterms = !anc_toks.is_empty()
                    && anc_toks.iter().all(|t| doc_term_map.contains_key(t));
                if in_meta_or_turn || in_dterms {
                    anchor_hits += 1;
                    anchor_present_in_vault.insert(alow);
                }
            }
        }

        let mut tier_mult: f64 = match tier.as_str() {
            "rule" => 1.42,
            "topic" => {
                if title_hits > 0 {
                    1.55
                } else {
                    1.20
                }
            }
            "project" => 1.18,
            "dead" => 0.06,
            _ => 1.0,
        };
        if doc_type == "correction" && status == "active" {
            tier_mult = tier_mult.max(1.48);
        }
        if doc_type == "guardrail" && status == "active" {
            tier_mult = tier_mult.max(if guardrail_matches_ctx { 1.62 } else { 1.55 });
        }
        if status == "provisional"
            || rel.ends_with("纠正候选.md")
            || rel.ends_with("Correction candidates.md")
        {
            tier_mult *= 0.35;
        }

        let quoted_norms: Vec<String> = QUOTED_SUBJECT_RE
            .captures_iter(&qa.cleaned)
            .filter_map(|c| {
                c.get(1)
                    .or_else(|| c.get(2))
                    .or_else(|| c.get(3))
                    .or_else(|| c.get(4))
                    .or_else(|| c.get(5))
                    .map(|m| compact_norm(m.as_str()))
            })
            .filter(|s| s.chars().count() >= 4)
            .collect();

        let exact_turn_hit = best_turn_by_rid
            .get(&rid)
            .map_or(false, |tm| tm.is_exact_ask);
        let eff_bm25 = if exact_turn_hit && doc_type == "session-excerpt" {
            // Exact turn-ask match on a session log: neutralize whole-page BM25 length bias completely
            // so 1-turn stubs never outrank multi-turn sessions matching the exact same question!
            12.0 + base_bm25.clamp(0.0, 20.0) * 0.05
        } else {
            // Cap extreme long-query BM25 spikes on tiny files that merely echo the query in an answer.
            base_bm25.min(120.0)
        };
        let mut score = if exact_turn_hit && doc_type == "session-excerpt" {
            eff_bm25 * tier_mult
        } else {
            eff_bm25 * tier_mult * (0.55 + 0.95 * idf_cov)
        };
        let mut exact_memory_hit = false;

        // Apply filename/title boost only on curated pages (or session pages without an exact turn match),
        // preventing Turn-1 filenames from double-counting and penalizing Turn 2..N in multi-turn sessions!
        if doc_type != "session-excerpt" || !exact_turn_hit {
            if !qa.norm.is_empty() && name_norm.contains(&qa.norm) && qa.norm.chars().count() >= 4 {
                score *= 1.75;
                score += 35.0;
                exact_memory_hit = true;
            } else if !name_norm.is_empty()
                && qa.norm.contains(&name_norm)
                && name_norm.chars().count() >= 10
            {
                score *= 1.65;
                score += 40.0;
                exact_memory_hit = true;
            } else if !name_norm.is_empty()
                && qa.norm.contains(&name_norm)
                && name_norm.chars().count() >= 6
            {
                score *= 1.45;
            }
        }

        // Active correction / rule pages whose title directly contains the query's quoted/distinctive subject
        if (doc_type == "correction" && status == "active") || tier == "rule" {
            let tnorm = compact_norm(&title_raw);
            let quoted_title_match = quoted_norms
                .iter()
                .any(|qn| name_norm.contains(qn.as_str()) || tnorm.contains(qn.as_str()));
            let mut non_gen_total = 0usize;
            let mut non_gen_in_title = 0usize;
            for tok in &qa.content_tokens {
                if GENERIC_WORKFLOW_TERMS.contains(tok.as_str())
                    || LEXICON_GENERIC_ZH.contains(tok)
                    || matches!(
                        tok.as_str(),
                        "关于" | "现在" | "在是" | "是怎" | "怎么" | "规定" | "定的" | "具体" | "做法" | "规则"
                    )
                {
                    continue;
                }
                non_gen_total += 1;
                if doc_term_map.get(tok).copied() == Some(true) {
                    non_gen_in_title += 1;
                }
            }
            if quoted_title_match || (non_gen_total >= 2 && non_gen_in_title * 5 >= non_gen_total * 4) {
                score += 140.0;
                exact_memory_hit = true;
                strong_count = strong_count.max(3);
            }
        }

        if !project.is_empty() && qa.cleaned.to_lowercase().contains(&project.to_lowercase()) {
            score += 14.0;
        }

        // Align explicit calendar date cues in the query (`YYYY-MM-DD`, `M月D日/号`, `M月初/中旬/月底`)
        // with `docs_meta.date` once topical relevance is established.
        if strong_count >= 2 || anchor_hits >= 1 || exact_turn_hit {
            score += doc_date_alignment_bonus(&date, &exact_query_days, &query_month_periods);
        }

        if let Some(tm) = best_turn_by_rid.get(&rid) {
            if !tm.is_refusal {
                score += tm.turn_score;
                if tm.is_exact_ask {
                    exact_memory_hit = true;
                    strong_count = strong_count.max(3);
                    // On exact-matched duplicate turns across dates/agents, prefer the newer session copy!
                    if date.len() == 10 {
                        if let Ok(d) = chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                            let epoch_days = (d - chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap())
                                .num_days()
                                .max(0) as f64;
                            score += epoch_days * 6.0;
                        }
                    }
                }
            }
        }

        score += (anchor_hits as f64) * 26.0;

        let sd = ScoredDoc {
            rid,
            rel,
            canon_rel,
            tier,
            status,
            doc_type,
            date,
            title: title_raw,
            how,
            kb_kind: kb_kind.clone(),
            kb_signals,
            source_url,
            is_undistilled: is_undist,
            score,
            idf_cov,
            strong_count,
            anchor_hits,
            exact_memory_hit,
            matched_terms,
        };
        if kb_kind.is_empty() {
            mem_cands.push(sd);
        } else {
            kb_cands.push(sd);
        }
    }

    // Penalize candidates missing a verified technical anchor that another vault page possesses
    if !anchor_present_in_vault.is_empty() {
        for sd in &mut mem_cands {
            if sd.anchor_hits == 0 && !sd.exact_memory_hit {
                sd.score *= 0.42;
            }
        }
    }

    // Enforce literal UPPER_SNAKE_CASE identifier filter (reading disk ONLY for candidates matching the lowercased term!)
    let mut missing_identifiers = Vec::new();
    if !qa.upper_identifiers.is_empty() {
        for ident in &qa.upper_identifiers {
            let low = ident.to_lowercase();
            let any_has = mem_cands.iter().any(|sd| {
                if !sd.matched_terms.contains(&low) && !sd.rel.to_lowercase().contains(&low) {
                    return false;
                }
                let txt = raw_doc_cache
                    .entry(sd.rid)
                    .or_insert_with(|| fs::read_to_string(vault.join(&sd.rel)).unwrap_or_default());
                txt.contains(ident)
            });
            if !any_has {
                missing_identifiers.push(ident.clone());
            }
        }
        if missing_identifiers.is_empty() {
            mem_cands.retain(|sd| {
                let txt = raw_doc_cache
                    .entry(sd.rid)
                    .or_insert_with(|| fs::read_to_string(vault.join(&sd.rel)).unwrap_or_default());
                qa.upper_identifiers.iter().all(|id| txt.contains(id))
            });
        } else if gate {
            mem_cands.clear();
        }
    }

    // Separate live vs dead/superseded candidates (keep dead trailing if superseded by a live hit)
    let mut live_cands: Vec<ScoredDoc> = mem_cands
        .iter()
        .filter(|d| d.tier != "dead")
        .cloned()
        .collect();
    let mut dead_cands: Vec<ScoredDoc> = mem_cands
        .into_iter()
        .filter(|d| d.tier == "dead")
        .collect();

    // Fast SQL prefilter for pages involved in ANY `supersedes` edge (avoids 140 disk reads per query!)
    let mut supersede_involved: HashSet<String> = HashSet::new();
    if let Ok(mut sup_stmt) = con.prepare(
        "SELECT DISTINCT rel FROM edges WHERE kind = 'supersedes'
         UNION
         SELECT DISTINCT n.rel FROM edges e JOIN names n ON n.key = e.key WHERE e.kind = 'supersedes'",
    ) {
        if let Ok(rows) = sup_stmt.query_map([], |r| r.get::<_, String>(0)) {
            for r in rows.flatten() {
                supersede_involved.insert(r);
            }
        }
    }
    if !supersede_involved.is_empty() {
        let live_score_map: HashMap<String, (f64, f64)> = live_cands
            .iter()
            .map(|d| (d.rel.clone(), (d.score, d.idf_cov)))
            .collect();
        let mut boost_targets: HashMap<String, f64> = HashMap::new();
        for sd in &mut live_cands {
            if !supersede_involved.contains(&sd.rel) {
                continue;
            }
            let (_, replaced_by) = associate::supersede_sides(con, vault, &sd.rel);
            if !replaced_by.is_empty() {
                // Rule/topic/project pages are superseded wholesale.
                // Multi-turn `session-excerpt` logs contain many unrelated Q&A turns: only demote
                // a session-excerpt if the superseding correction page itself matches this query!
                let should_demote = if sd.doc_type != "session-excerpt" {
                    true
                } else {
                    replaced_by.iter().any(|rb| {
                        live_score_map.get(rb).map_or(false, |&(rb_sc, rb_cov)| {
                            if sd.exact_memory_hit {
                                rb_cov >= 0.45 && rb_sc >= 18.0
                            } else {
                                rb_cov >= 0.35 || rb_sc >= sd.score * 0.25
                            }
                        })
                    })
                };
                if should_demote {
                    let explicit_hist_day_keep = sd.doc_type == "session-excerpt"
                        && doc_matches_exact_query_day(&sd.date, &exact_query_days)
                        && replaced_by.iter().any(|rb| !rb.contains(&sd.date));
                    for rb in &replaced_by {
                        if live_score_map.contains_key(rb) {
                            let entry = boost_targets.entry(rb.clone()).or_insert(0.0);
                            *entry = entry.max(sd.score + 50.0);
                        }
                    }
                    if explicit_hist_day_keep {
                        // Keep the superseding correction ranked #1 via `boost_targets`, while softening
                        // demotion so explicitly date-queried historical sessions stay inside Top 3.
                        sd.status = "superseded".to_string();
                        sd.score *= 0.72;
                    } else {
                        sd.tier = "dead".to_string();
                        sd.status = "superseded".to_string();
                        sd.score *= 0.08;
                    }
                }
            }
        }
        for sd in &mut live_cands {
            if let Some(&min_sc) = boost_targets.get(&sd.rel) {
                if sd.tier != "dead" && sd.score < min_sc {
                    sd.score = min_sc;
                    sd.exact_memory_hit = true;
                }
            }
        }
    }
    let newly_dead: Vec<ScoredDoc> = live_cands
        .iter()
        .filter(|d| d.tier == "dead")
        .cloned()
        .collect();
    live_cands.retain(|d| d.tier != "dead");
    dead_cands.extend(newly_dead);

    live_cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.date.cmp(&a.date))
            .then_with(|| b.rel.cmp(&a.rel))
    });
    dead_cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    asked_pages.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let top_asked_score = asked_pages.first().map(|x| x.1).unwrap_or(0.0);
    let top_live_score = live_cands.first().map(|x| x.score).unwrap_or(0.0);
    let top_is_authoritative = live_cands.first().map_or(false, |d| {
        d.exact_memory_hit || d.tier == "rule" || (d.doc_type == "correction" && d.status == "active")
    });
    let asked_lead = !top_is_authoritative && !asked_pages.is_empty() && top_asked_score > top_live_score;
    let asked_list: Vec<String> = asked_pages.into_iter().take(3).map(|x| x.0).collect();

    // Build KB hits (independent of whether personal memory matched or refused!)
    kb_cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.rel.cmp(&b.rel))
    });
    let kb_hits: Vec<KbHit> = kb_cands
        .into_iter()
        .filter(|d| d.score >= 5.0 && (d.strong_count >= 1 || d.idf_cov >= 0.45))
        .take(3)
        .map(|d| {
            let snips = build_snippets_for_hit(
                con,
                vault,
                d.rid,
                &d.rel,
                &d.canon_rel,
                &d.doc_type,
                &qa,
                None,
                false,
                1,
            );
            KbHit {
                rel: d.rel,
                kb: d.kb_kind,
                tier: d.tier,
                status: d.status,
                score: (d.score * 1000.0).round() / 1000.0,
                title: redact(&d.title),
                source: redact(&d.source_url),
                signals: d.kb_signals,
                snippets: snips,
            }
        })
        .collect();
    let kb_confidence = if kb_hits.is_empty() {
        None
    } else {
        Some("medium".to_string())
    };

    // 4. Stage C: Principled Out-of-Vault Refusal Gate
    if live_cands.is_empty() {
        return RecallResult {
            hits: Vec::new(),
            assoc: Vec::new(),
            kb: kb_hits,
            kb_confidence,
            conflict: None,
            confidence: "none".to_string(),
            margin: 0.0,
            strong: 0,
            partial: false,
            clipped: false,
            query_tokens: qa.raw_tokens,
            stats,
            asked: asked_list,
            asked_lead,
            missing_identifiers,
            history_matches: None,
            unseen_note: None,
        };
    }

    let top = &live_cands[0];
    let second_score = live_cands
        .get(1)
        .map(|d| d.score)
        .unwrap_or(0.0)
        .max(kb_hits.first().map(|k| k.score * 0.6).unwrap_or(0.0));
    let margin = if second_score > 0.001 {
        ((top.score / second_score) * 100.0).round() / 100.0
    } else {
        9.9
    };

    let scale = ((n_live_docs as f64 / 200.0).ln_1p() / 6.0_f64.ln()).min(1.0).max(0.25);
    let single_concept = qa.content_tokens.len() <= 1;

    // Count truly unseen distinctive terms (df == 0 across entire vault)
    let mut unseen_latin = Vec::new();
    let mut unseen_cjk_words = Vec::new();
    let mut top_missing_distinctive = 0usize;
    let mut total_distinctive = 0usize;
    let mut matched_cjk_content = 0usize;

    let long_hangul: Vec<&String> = qa
        .content_tokens
        .iter()
        .filter(|t| {
            t.chars().count() >= 3
                && t.chars().all(|c| matches!(c as u32, 0xAC00..=0xD7AF))
        })
        .collect();

    for tok in &qa.content_tokens {
        let is_gen = GENERIC_WORKFLOW_TERMS.contains(tok.as_str())
            || LEXICON_GENERIC_ZH.contains(tok)
            || EURO_STOP.contains(tok.as_str());
        if is_gen {
            continue;
        }
        // Skip 2-char Hangul sub-bigrams when the full >=3-char Hangul word is already evaluated
        if tok.chars().count() == 2
            && tok.chars().all(|c| matches!(c as u32, 0xAC00..=0xD7AF))
            && long_hangul.iter().any(|lh| lh.contains(tok.as_str()))
        {
            continue;
        }
        let df = *df_map.get(tok).unwrap_or(&0);
        if !is_cjk_bigram(tok) {
            let char_cnt = tok.chars().count();
            let min_len = if tok.is_ascii() { 3 } else { 2 };
            if char_cnt >= min_len && !tok.chars().all(|c| c.is_ascii_digit()) {
                total_distinctive += 1;
                if df == 0 {
                    unseen_latin.push(tok.clone());
                }
                if !top.matched_terms.contains(tok) {
                    top_missing_distinctive += 1;
                }
            }
        } else if LEXICON_CONTENT_ZH.contains(tok) || (df > 0 && df * 6 <= n_live_docs.max(12)) {
            total_distinctive += 1;
            if df == 0 {
                unseen_cjk_words.push(tok.clone());
            } else if LEXICON_CONTENT_ZH.contains(tok) && top.matched_terms.contains(tok) {
                matched_cjk_content += 1;
            }
            if !top.matched_terms.contains(tok) {
                top_missing_distinctive += 1;
            }
        }
    }

    let mut refuse = false;
    let mut stage_c_rescued = false;
    if gate && !top.exact_memory_hit {
        if top.strong_count == 0 && !single_concept {
            refuse = true;
        } else if single_concept {
            if top.score < 4.5 * scale || !unseen_latin.is_empty() {
                refuse = true;
            }
        } else {
            if top.score < 7.5 * scale {
                refuse = true;
            }
            if top.strong_count < 2 && top.score < 22.0 * scale && total_distinctive >= 2 {
                refuse = true;
            }
            // Central Latin/entity word never seen anywhere in the vault
            if !unseen_latin.is_empty() && (top.idf_cov < 0.58 || top.strong_count <= 2) {
                refuse = true;
            }
            if unseen_latin.len() >= 2 && unseen_latin.len() + 1 >= top.strong_count {
                refuse = true;
            }
            // Multiple unseen Chinese content words outweigh matched words (`值班表是怎么排的`, `咖啡机除垢`, `房贷利率`)
            if unseen_cjk_words.len() >= 1 && top.strong_count <= 1 && top.idf_cov < 0.55 {
                refuse = true;
            }
            let effective_cjk_or_anchor = matched_cjk_content + top.anchor_hits * 2;
            if unseen_cjk_words.len() >= 2
                && ((top.idf_cov < 0.52 && top.anchor_hits < 2)
                    || unseen_cjk_words.len() >= effective_cjk_or_anchor)
            {
                refuse = true;
            }
            // Low overall distinctive coverage (`off_vault`: out-of-vault session sharing only side words)
            if total_distinctive >= 3
                && top_missing_distinctive * 2 > total_distinctive
                && top.idf_cov < 0.44
                && margin < 2.4
            {
                refuse = true;
            }
            if asked_lead && top.idf_cov < 0.55 && margin < 1.35 {
                refuse = true;
            }
            // Rescue high-evidence conversational retrospectives (`strong_count >= 6`, no unseen Latin entities)
            // as `low` confidence instead of hard-wiping candidates on colloquial phrasing words.
            if refuse
                && !asked_lead
                && top.strong_count >= 6
                && unseen_latin.is_empty()
                && top.score >= 30.0 * scale
            {
                refuse = false;
                stage_c_rescued = true;
            }
        }
    }

    if refuse {
        return RecallResult {
            hits: Vec::new(),
            assoc: Vec::new(),
            kb: kb_hits,
            kb_confidence,
            conflict: None,
            confidence: "none".to_string(),
            margin,
            strong: top.strong_count,
            partial: false,
            clipped: false,
            query_tokens: qa.raw_tokens,
            stats,
            asked: asked_list,
            asked_lead,
            missing_identifiers,
            history_matches: None,
            unseen_note: None,
        };
    }

    // Check newer-vs-older conflict on top two live pages
    let mut top_tuples: Vec<(String, String, String, String, f64)> = live_cands
        .iter()
        .take(2)
        .map(|d| {
            (
                d.rel.clone(),
                d.tier.clone(),
                d.status.clone(),
                d.date.clone(),
                d.score,
            )
        })
        .collect();
    let conflict_info = associate::resolve_top_conflict(vault, &mut top_tuples);
    if let Some(ref ci) = conflict_info {
        if ci.reorder && live_cands.len() >= 2 {
            live_cands.swap(0, 1);
        }
    }

    let top_after = &live_cands[0];
    let partial = !single_concept && top_after.strong_count < 2 && !top_after.exact_memory_hit;
    let confidence = if partial || stage_c_rescued {
        "low"
    } else if margin >= 1.5 && matches!(top_after.tier.as_str(), "rule" | "topic") {
        "high"
    } else if margin >= 1.15 || top_after.exact_memory_hit {
        "medium"
    } else {
        "low"
    };

    // Unseen term warning note on low/medium hits when top page omits a distinctive word
    let unseen_note = {
        let qchars: Vec<char> = qa.cleaned.chars().collect();
        let is_bg_covered = |bg: &str| -> bool {
            top_after.matched_terms.contains(bg)
                || GENERIC_WORKFLOW_TERMS.contains(bg)
                || LEXICON_GENERIC_ZH.contains(bg)
                || ZH_QUERY_STOP.contains(bg)
                || is_colloquial_time_or_retro_term(bg)
        };
        let mut missing_on_top: Vec<String> = qa
            .content_tokens
            .iter()
            .filter(|t| {
                if top_after.matched_terms.contains(*t)
                    || GENERIC_WORKFLOW_TERMS.contains(t.as_str())
                    || LEXICON_GENERIC_ZH.contains(*t)
                    || ZH_QUERY_STOP.contains(t.as_str())
                    || is_colloquial_time_or_retro_term(t)
                {
                    return false;
                }
                if is_cjk_bigram(t) {
                    if !LEXICON_CONTENT_ZH.contains(*t) {
                        return false;
                    }
                    let mut it = t.chars();
                    if let (Some(c0), Some(c1)) = (it.next(), it.next()) {
                        let mut occ = 0usize;
                        let mut all_bridged = true;
                        for idx in 0..qchars.len().saturating_sub(1) {
                            if qchars[idx] == c0 && qchars[idx + 1] == c1 {
                                occ += 1;
                                let bridged = idx > 0
                                    && idx + 2 < qchars.len()
                                    && is_cjk(qchars[idx - 1])
                                    && is_cjk(qchars[idx + 2])
                                    && is_bg_covered(&format!("{}{}", qchars[idx - 1], c0))
                                    && is_bg_covered(&format!("{}{}", c1, qchars[idx + 2]));
                                if !bridged {
                                    all_bridged = false;
                                    break;
                                }
                            }
                        }
                        if occ > 0 && all_bridged {
                            return false;
                        }
                    }
                    true
                } else {
                    let char_cnt = t.chars().count();
                    let min_len = if t.is_ascii() { 3 } else { 2 };
                    char_cnt >= min_len && !t.chars().all(|c| c.is_ascii_digit())
                }
            })
            .take(3)
            .cloned()
            .collect();
        missing_on_top.dedup();
        if !missing_on_top.is_empty() && !top_after.exact_memory_hit && confidence == "low" {
            if zones::lang(vault) == "en" {
                Some(format!(
                    "the top page does not mention {}; unless it states the answer outright, treat as not covered",
                    missing_on_top
                        .iter()
                        .map(|w| format!("\"{w}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            } else {
                Some(format!(
                    "排在第一的这一页没有提到{}。除非页面明确写了答案，否则按库里没有处理。",
                    missing_on_top
                        .iter()
                        .map(|w| format!("「{w}」"))
                        .collect::<Vec<_>>()
                        .join("")
                ))
            }
        } else {
            None
        }
    };

    // Associative spread
    let keep_direct = limit.min(DIRECT_FIRST).min(live_cands.len());
    let mut exclude_rels: HashSet<String> = live_cands
        .iter()
        .take(keep_direct)
        .map(|d| d.rel.clone())
        .collect();
    for a in &asked_list {
        exclude_rels.insert(a.clone());
    }
    let seeds: Vec<(String, f64)> = live_cands
        .iter()
        .take(keep_direct)
        .map(|d| (d.rel.clone(), d.score))
        .collect();
    let assoc_slots = if !partial && limit > keep_direct {
        limit - keep_direct
    } else {
        0
    };
    let assoc_hits = associate::spread(con, &seeds, &exclude_rels, &scope_clean, assoc_slots);
    for ah in &assoc_hits {
        exclude_rels.insert(ah.rel.clone());
    }

    let mut chosen_docs: Vec<ScoredDoc> = live_cands.iter().take(keep_direct).cloned().collect();
    let remaining_slots = limit.saturating_sub(chosen_docs.len() + assoc_hits.len());
    if remaining_slots > 0 {
        for d in live_cands.iter().skip(keep_direct) {
            if chosen_docs.len() >= keep_direct + remaining_slots {
                break;
            }
            if !exclude_rels.contains(&d.rel) {
                chosen_docs.push(d.clone());
            }
        }
    }

    // If there is still a slot (or top hit explicitly supersedes an older page), append 1 superseded dead page
    // so callers (`lmemory demo`, `why`, SDKs) can see what was replaced without offering it as the answer!
    if !dead_cands.is_empty() && chosen_docs.len() < limit {
        chosen_docs.push(dead_cands[0].clone());
    }

    let cards_map = load_answer_cards_map(vault);
    let mut final_hits = Vec::new();
    for (idx, d) in chosen_docs.into_iter().enumerate() {
        let is_rank1 = idx == 0 && d.tier != "dead";
        let best_turn = best_turn_by_rid.get(&d.rid);
        let snips = build_snippets_for_hit(
            con,
            vault,
            d.rid,
            &d.rel,
            &d.canon_rel,
            &d.doc_type,
            &qa,
            best_turn,
            is_rank1,
            lines_budget,
        );

        let mut gen_ans = None;
        if !partial && d.tier != "dead" {
            if let Some(cards) = cards_map.get(&d.rel) {
                if let Ok(bytes) = fs::read(vault.join(&d.rel)) {
                    let hashes = page_card_hashes(&bytes);
                    for card in cards {
                        if hashes.contains(&card.sha) {
                            let combined = if card.alts.is_empty() {
                                format!("{} {}", card.q, card.a)
                            } else {
                                format!("{} {} {}", card.q, card.alts.join(" "), card.a)
                            };
                            let ctoks: HashSet<String> = tokens(&combined).into_iter().collect();
                            let matched = qa.content_tokens.iter().any(|qt| {
                                ctoks.contains(qt)
                                    || form_variants
                                        .get(qt)
                                        .map_or(false, |fs| fs.iter().any(|f| ctoks.contains(f)))
                            });
                            if matched {
                                gen_ans = Some(redact(&card.a));
                                break;
                            }
                        }
                    }
                }
            }
        }

        let conf_tag = conflict_info.as_ref().and_then(|ci| {
            if d.rel == ci.newer {
                Some("newer".to_string())
            } else if d.rel == ci.older {
                Some("older".to_string())
            } else {
                None
            }
        });

        final_hits.push(RecallHit {
            rel: d.rel,
            tier: d.tier,
            status: d.status,
            doc_type: d.doc_type,
            date: d.date,
            title: d.title,
            how: d.how,
            score: (d.score * 1000.0).round() / 1000.0,
            conflict: conf_tag,
            generated_answer: gen_ans,
            snippets: snips,
        });
    }

    RecallResult {
        hits: final_hits,
        assoc: assoc_hits,
        kb: kb_hits,
        kb_confidence,
        conflict: conflict_info,
        confidence: confidence.to_string(),
        margin,
        strong: top_after.strong_count,
        partial,
        clipped: false,
        query_tokens: qa.raw_tokens,
        stats,
        asked: asked_list,
        asked_lead,
        missing_identifiers,
        history_matches: None,
        unseen_note,
    }
}

pub fn cli_recall(args: &[String]) -> i32 {
    let mut vault: Option<PathBuf> = None;
    let mut query = String::new();
    let mut scope = String::new();
    let mut proj_arg = String::new();
    let mut limit = DEFAULT_LIMIT;
    let mut lines = 1usize;
    let mut as_json = false;
    let mut rebuild = false;
    let mut stats_only = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--query" if i + 1 < args.len() => {
                query = args[i + 1].clone();
                i += 2;
            }
            "--scope" if i + 1 < args.len() => {
                scope = args[i + 1].clone();
                i += 2;
            }
            "--project" | "--cwd" if i + 1 < args.len() => {
                proj_arg = args[i + 1].clone();
                i += 2;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse().unwrap_or(DEFAULT_LIMIT);
                i += 2;
            }
            "--lines" if i + 1 < args.len() => {
                lines = args[i + 1].parse().unwrap_or(1);
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--rebuild" => {
                rebuild = true;
                i += 1;
            }
            "--stats" => {
                stats_only = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault");
        return 2;
    };
    if !v.is_dir() {
        eprintln!("memory folder not found: {}", v.display());
        return 1;
    }
    let db_path = index::cache_path(&v);
    let Ok(mut con) = index::connect(&db_path) else {
        eprintln!("failed to open index db");
        return 1;
    };

    if stats_only || query.trim().is_empty() {
        match index::refresh(&v, &mut con, rebuild) {
            Ok(st) => {
                println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
                return 0;
            }
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }

    if rebuild {
        let _ = index::refresh(&v, &mut con, true);
    }
    let proj_ctx = RecallProjectCtx::from_arg(&proj_arg);
    let res = recall_with_project(&v, &mut con, &query, &scope, limit, lines, true, true, proj_ctx.as_ref());
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
    } else {
        println!("confidence: {}", res.confidence);
        for h in &res.hits {
            println!("- {} tier={} score={}", h.rel, h.tier, h.score);
            if !h.how.is_empty() {
                println!("  how: {}", h.how);
            }
            for sn in &h.snippets {
                println!("  L{}: {}", sn.line, sn.text);
            }
        }
    }
    0
}

fn extract_query_date_cues(query: &str) -> (Vec<(Option<u16>, u8, u8)>, Vec<(u8, u8, u8)>) {
    let mut exact = Vec::new();
    let mut periods = Vec::new();
    for caps in EXPLICIT_ISO_DATE_RE.captures_iter(query) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            caps[1].parse::<u16>(),
            caps[2].parse::<u8>(),
            caps[3].parse::<u8>(),
        ) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                let item = (Some(y), m, d);
                if !exact.contains(&item) {
                    exact.push(item);
                }
            }
        }
    }
    for caps in EXPLICIT_ZH_MD_RE.captures_iter(query) {
        if let (Ok(m), Ok(d)) = (caps[1].parse::<u8>(), caps[2].parse::<u8>()) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                let item = (None, m, d);
                if !exact.iter().any(|&(_, em, ed)| em == m && ed == d) {
                    exact.push(item);
                }
            }
        }
    }
    for caps in EXPLICIT_ZH_PERIOD_RE.captures_iter(query) {
        if let Ok(m) = caps[1].parse::<u8>() {
            if (1..=12).contains(&m) {
                let (lo, hi) = match &caps[2] {
                    "初" | "上旬" => (1, 10),
                    "中" | "中旬" => (11, 20),
                    _ => (21, 31),
                };
                let item = (m, lo, hi);
                if !periods.contains(&item) {
                    periods.push(item);
                }
            }
        }
    }
    (exact, periods)
}

fn parse_doc_ymd(date: &str) -> Option<(u16, u8, u8)> {
    if date.len() != 10 {
        return None;
    }
    let y = date.get(0..4)?.parse::<u16>().ok()?;
    let m = date.get(5..7)?.parse::<u8>().ok()?;
    let d = date.get(8..10)?.parse::<u8>().ok()?;
    Some((y, m, d))
}

fn doc_matches_exact_query_day(date: &str, exact_days: &[(Option<u16>, u8, u8)]) -> bool {
    let Some((dy, dm, dd)) = parse_doc_ymd(date) else {
        return false;
    };
    exact_days
        .iter()
        .any(|&(qy, qm, qd)| qm == dm && qd == dd && qy.map_or(true, |y| y == dy))
}

fn doc_date_alignment_bonus(
    date: &str,
    exact_days: &[(Option<u16>, u8, u8)],
    periods: &[(u8, u8, u8)],
) -> f64 {
    let Some((dy, dm, dd)) = parse_doc_ymd(date) else {
        return 0.0;
    };
    if exact_days
        .iter()
        .any(|&(qy, qm, qd)| qm == dm && qd == dd && qy.map_or(true, |y| y == dy))
    {
        return 38.0;
    }
    if periods
        .iter()
        .any(|&(pm, lo, hi)| pm == dm && (lo..=hi).contains(&dd))
    {
        return 16.0;
    }
    0.0
}

fn is_colloquial_time_or_retro_term(tok: &str) -> bool {
    matches!(
        tok,
        "月初"
            | "月中"
            | "月底"
            | "月末"
            | "上旬"
            | "中旬"
            | "下旬"
            | "年初"
            | "年中"
            | "年底"
            | "当时"
            | "那次"
            | "上次"
            | "之前"
            | "此前"
            | "后来"
            | "最后"
            | "最终"
            | "收尾"
            | "复原"
            | "恢复"
            | "原状"
            | "做成"
            | "改成"
            | "调成"
            | "查出"
            | "出来"
            | "实际"
            | "章节"
            | "拆成"
            | "部分"
            | "情况"
            | "定下"
            | "落地"
            | "哪个"
            | "哪些"
            | "哪里"
            | "哪几"
            | "几部"
            | "几个"
            | "几项"
            | "怎样"
            | "多少"
            | "两边"
            | "区分"
            | "各自"
            | "分别"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_vault(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lmemory_test_{name}_{nanos}"));
        fs::create_dir_all(dir.join("02 经验与方法")).unwrap();
        fs::create_dir_all(dir.join("90 系统文件/自动化")).unwrap();
        dir
    }

    #[test]
    fn inflection_and_cross_lingual_card_alts_hit() {
        let vault = make_temp_vault("alts_inflect");
        let page = vault.join("02 经验与方法/日志封账规范.md");
        let content = "---\ntitle: 日志封账规范\n---\n# 日志封账规范\n\n- 我们把 snapshot 统一 store 在本地归档目录。\n- 每天 00:05 自动执行日志封账与状态校验。\n";
        fs::write(&page, content).unwrap();
        for n in 1..=4 {
            fs::write(
                vault.join(format!("02 经验与方法/背景规则{n}.md")),
                format!("---\ntitle: 背景规则{n}\n---\n# 背景规则{n}\n\n这里记录第 {n} 条常规项目说明。\n"),
            )
            .unwrap();
        }
        let sha = index::page_card_hashes(content.as_bytes())
            .into_iter()
            .next()
            .unwrap();
        let card = serde_json::json!({
            "rel": "02 经验与方法/日志封账规范.md",
            "sha": sha,
            "q": "每天什么时候执行日志封账？",
            "alts": ["When does daily log sealing run?"],
            "a": "每天 00:05 自动执行日志封账与状态校验。"
        });
        fs::write(
            vault.join("90 系统文件/自动化/下意识问答.jsonl"),
            format!("{card}\n"),
        )
        .unwrap();

        let db_p = vault.join(".test_recall.sqlite");
        let mut con = index::connect(&db_p).unwrap();

        // 1. Cross-lingual query via `alts` hits Chinese page & attaches generated_answer
        let res_en = recall(&vault, &mut con, "When does daily log sealing run?", "", 3, 1, true, true);
        assert_ne!(res_en.confidence, "none", "cross-lingual alts query should hit");
        assert_eq!(res_en.hits[0].rel, "02 经验与方法/日志封账规范.md");
        assert_eq!(
            res_en.hits[0].generated_answer.as_deref(),
            Some("每天 00:05 自动执行日志封账与状态校验。")
        );

        // 2. Inflectional query (`stored` matches `store`)
        let res_inf = recall(&vault, &mut con, "where are snapshots stored", "", 3, 1, false, true);
        assert_ne!(res_inf.confidence, "none");
        assert_eq!(res_inf.hits[0].rel, "02 经验与方法/日志封账规范.md");

        // 3. Two unseen out-of-vault words refuse cleanly
        let res_oof = recall(&vault, &mut con, "kubernetes helm deployment", "", 3, 1, false, true);
        assert_eq!(res_oof.confidence, "none");

        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn screenshot_short_ask_selects_turn_with_answer_anchors() {
        let vault = std::env::temp_dir().join(format!("lmemory-shot-turn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&vault);
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-22｜如图所示在codex中没有生效（7333f84e）.md"),
            "---\ntitle: \"如图所示在codex中没有生效\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-11-22\nagent: antigravity\nsession: 7333f84e\nturns: 2\n---\n\n# 如图所示在codex中没有生效\n\n## 摘录（2026-11-22 · general · antigravity · 2 轮）\n\n- **问**（09:00）：如图所示在codex中没有生效\n  **答**：Codex 里没生效是因为 config.toml 里的 [hooks.state] 缺少 prompt-optimizer-hook.js 对应的 trusted_hash 信任记录。\n\n- **问**（11:18）：为什么 prompt-optimizer 在 Pi 里也没有生效？\n  **答**：根本原因：之前只给 Codex 配了 Hook，还没有给 Pi 写对应的 Extension。\n",
        )
        .unwrap();

        let db_p = vault.join(".test_shot.sqlite");
        let mut con = index::connect(&db_p).unwrap();
        let res = recall(
            &vault,
            &mut con,
            "11月22日那次在 Codex 里新加的 prompt-optimizer-hook.js 一直没生效，当时查出来是 config.toml 里的 hooks.state 出了什么问题？",
            "",
            3,
            1,
            true,
            true,
        );
        assert!(!res.hits.is_empty());
        let joined: String = res.hits[0]
            .snippets
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("hooks.state") && joined.contains("trusted_hash"),
            "expected Turn 1 answer with hooks.state/trusted_hash, got: {joined}"
        );

        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn stage_c_rescues_strong6_retrospective_as_low_and_filters_colloquial_unseen_note() {
        let vault = make_temp_vault("stage_c_strong6");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-08-28｜ppt统计图导出（01a04885）.md"),
            "---\ntitle: \"ppt统计图导出\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-08-28\nturns: 1\n---\n\n# ppt统计图导出\n\n- **问**（21:18）：图中ppt的页面还是有问题，统计图和原页面不一致\n  **答**：这两页的收录漏斗在网页里是梯形渐变图，现在会按网页 SVG 截图导出，不再换成 Office 条形图。\n",
        )
        .unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-27｜TodoNotch轮询（8c0a2d90）.md"),
            "---\ntitle: \"TodoNotch轮询\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-11-27\nturns: 1\n---\n\n# TodoNotch轮询\n\n- **问**（13:13）：为什么github只有一个dmg版本，我之前传过一个啊\n  **答**：两个版本都在，打开的是 v1.1.0 单版本详情页；总列表页可同时看到 v1.1.0 和 v1.0.0 的 DMG。\n",
        )
        .unwrap();

        let db_p = vault.join(".test_stage_c.sqlite");
        let mut con = index::connect(&db_p).unwrap();

        // Q0299-like retrospective with >=6 strong hits and no unseen Latin entities rescues as `low`
        let r1 = recall(
            &vault,
            &mut con,
            "11月27号我问GitHub上TodoNotch怎么只有一个DMG版本，当时查出来我之前传的v1.0.0和v1.1.0实际上是什么情况？",
            "",
            3,
            1,
            true,
            true,
        );
        assert_ne!(r1.confidence, "none", "expected Q0299-like query to recall hit");
        assert!(r1.hits.iter().any(|h| h.rel.contains("8c0a2d90")));

        // Q0562-like `8月底` period matches `2026-08-28` and omits colloquial `月底` from `unseen_note`
        let r2 = recall(
            &vault,
            &mut con,
            "8月底做PPT时，里的收录漏斗图和原网页不一致，最后是怎么改成按 SVG 截图导出的？",
            "",
            3,
            1,
            false,
            true,
        );
        assert!(!r2.hits.is_empty());
        assert!(r2.hits[0].rel.contains("2026-08-28"));
        if let Some(ref note) = r2.unseen_note {
            assert!(!note.contains("月底"), "colloquial period word leaked into unseen_note: {note}");
        }

        // Cross-word bridging bigrams (`关内` in `相关内容`) + interrogative words (`哪个`, `几部`) + bare numbers do not leak into `unseen_note`
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-09-08｜外贸行业政策与年度报告（01a07ee0）.md"),
            "---\ntitle: \"外贸行业政策与年度报告\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-09-08\nturns: 1\n---\n\n# 外贸行业政策与年度报告\n\n- **问**：如果把这些外贸行业分析放进年度报告可以么\n  **答**：适合作为「外部经营环境与未来展望」的一部分，建议分成三个部分。\n",
        )
        .unwrap();
        let r_q0636 = recall(
            &vault,
            &mut con,
            "9月8号聊把相关内容放进年度报告时，当时建议把它放进哪个章节并拆成哪几部分来写？",
            "",
            3,
            1,
            true,
            true,
        );
        assert_eq!(r_q0636.unseen_note, None, "unexpected unseen_note on Q0636 pattern: {:?}", r_q0636.unseen_note);

        // Unseen Latin tech entity still refuses cleanly even alongside matched Chinese words
        let r_oof = recall(
            &vault,
            &mut con,
            "11月27号在GitHub上配置 kubernetes argo 部署版本的情况",
            "",
            3,
            1,
            false,
            true,
        );
        assert_eq!(r_oof.confidence, "none");

        let _ = fs::remove_dir_all(&vault);
    }

    #[test]
    fn explicit_date_keeps_superseded_session_in_compact_top3_behind_correction() {
        let vault = make_temp_vault("supersede_hist_day");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        let target_rel = "05 时间日志/会话摘录/2026-11-28｜ZeroGrok双Bot侧栏核对（7a1294de）.md";
        let target_stem = "05 时间日志/会话摘录/2026-11-28｜ZeroGrok双Bot侧栏核对（7a1294de）";
        fs::write(
            vault.join(target_rel),
            "---\ntitle: \"ZeroGrok双Bot侧栏核对\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: 2026-11-28\nturns: 2\n---\n\n# ZeroGrok双Bot侧栏核对\n\n- **问**（21:30）：我要新增一个功能，在调用其他bot的时候红色区域要展示调用了哪些bot\n  **答**：已完成 styles.css 美化。\n\n- **问**（22:01）：另一个会话跑完后执行 install:plugin 重装 ZeroGrok 并重启 MCP 服务，真实派发多 bot 协作核对侧栏明暗模式。\n  **答**：已重装 ZeroGrok 并重启 MCP 服务，typecheck、112 项单测与 validate 零告警通过，双 Bot 明暗模式实测通过。\n",
        )
        .unwrap();
        for (d, id) in [("2026-11-27", "80a3c2f4"), ("2026-11-28", "b2fc8107")] {
            fs::write(
                vault.join(format!("05 时间日志/会话摘录/{d}｜ZeroGrok插件面板讨论（{id}）.md")),
                format!("---\ntitle: \"ZeroGrok插件面板讨论\"\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: {d}\nturns: 1\n---\n\n# ZeroGrok插件面板讨论\n\n- **问**：美化右侧面板 styles.css 并跑 validate 测试\n  **答**：仅用浏览器预览了静态页面，尚未重装 MCP 做双 Bot 实测。\n"),
            )
            .unwrap();
        }
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-29｜纠正｜ZeroGrok当前运行面板.md"),
            format!("---\ntitle: \"纠正：ZeroGrok当前运行面板\"\ntype: correction\nstatus: active\ndate: 2026-11-29\nsupersedes: \"[[{target_stem}]]\"\n---\n\n# 纠正：ZeroGrok当前运行面板\n\n- 现在：ZeroGrok 面板改为按项目切换统计卡片与协作流程图（涉及插件、MCP 与 Bot 协作）。\n- 取代 [[{target_stem}]]。\n"),
        )
        .unwrap();

        let db_p = vault.join(".test_sup_day.sqlite");
        let mut con = index::connect(&db_p).unwrap();

        let res = recall(
            &vault,
            &mut con,
            "2026-11-28 重装 ZeroGrok 插件并重启 MCP 服务后，真实派发双 Bot 协作并在侧栏核对 styles.css 美化效果，那次 validate 结果怎么样？",
            "",
            COMPACT_LIMIT,
            1,
            true,
            true,
        );
        assert!(res.hits.len() >= 2);
        assert!(
            res.hits[0].rel.contains("2026-11-29｜纠正"),
            "active correction must stay #1, got: {}",
            res.hits[0].rel
        );
        assert!(
            res.hits.iter().take(COMPACT_LIMIT).any(|h| h.rel == target_rel),
            "superseded 2026-11-28 session should remain inside Top 3 on explicit date query, got: {:?}",
            res.hits.iter().map(|h| &h.rel).collect::<Vec<_>>()
        );

        // Also verify no-space adjacent CJK ISO date (`在2026-11-28重装...`) and zero false conflict
        let res_glued = recall(
            &vault,
            &mut con,
            "在2026-11-28重装ZeroGrok插件并重启MCP服务后，真实派发双Bot协作并在侧栏核对styles.css美化效果，那次validate结果怎么样？",
            "",
            COMPACT_LIMIT,
            1,
            false,
            true,
        );
        assert!(res_glued.hits[0].rel.contains("2026-11-29｜纠正"));
        assert!(res_glued.hits.iter().take(COMPACT_LIMIT).any(|h| h.rel == target_rel));
        assert!(res_glued.conflict.is_none(), "superseded session must not trigger top conflict");

        let _ = fs::remove_dir_all(&vault);
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*HISTORY_QUOTE_RE,
        &*HISTORY_CTX_RE,
        &*DAY_REQ_RE,
        &*EXPLICIT_ISO_DATE_RE,
        &*EXPLICIT_ZH_MD_RE,
        &*EXPLICIT_ZH_PERIOD_RE,
        &*QUOTED_SUBJECT_RE,
    ] {
        let _ = re.as_str();
    }
}
