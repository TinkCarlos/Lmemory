use crate::associate;
use crate::canonical;
use crate::capture;
use crate::config::{state_dir, vault_path, vault_settings};
use crate::index;
use crate::markdown::{first_heading, in_force, split_frontmatter, DEAD_STATUSES};
use crate::recall::{self, DIRECT_FIRST, DEFAULT_LIMIT};
use crate::redact::redact;
use crate::tokenize::{
    analyze_query, compact_norm, is_cjk_bigram, latin_forms, latin_stem, tokens, EN_STOP,
    EURO_STOP, GENERIC_WORKFLOW_TERMS, LEXICON_CONTENT_ZH, LEXICON_GENERIC_ZH,
};
use crate::zones;
use chrono::Local;
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

static CARD_FIELD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*[-*]\s*(处境|做法|结果|通用说法|适用于|出处|Situation|Action|Result|Lesson|When|Source)\s*[:：]\s*(.+)$")
        .unwrap()
});
static CARD_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[;；,，、/|]").unwrap());

fn page_title_of(vault: &Path, rel: &str) -> String {
    let p = vault.join(rel);
    if let Ok(raw) = fs::read_to_string(&p) {
        let (meta, body) = split_frontmatter(&raw);
        if let Some(t) = meta.get("title").filter(|s| !s.trim().is_empty()) {
            return t.clone();
        }
        let h = first_heading(body);
        if !h.is_empty() {
            return h;
        }
    }
    Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel)
        .to_string()
}

fn explain_lock(vault: &Path, q: &str) -> Value {
    let (_mp, mp_exists) = canonical::map_path_for(vault);
    if q.is_empty() || !mp_exists {
        return json!({ "state": "none", "near": [] });
    }
    let rows = canonical::load_rows(vault);
    if rows.is_empty() {
        return json!({ "state": "none", "near": [] });
    }

    match canonical::try_lock(vault, q, &rows) {
        Ok(Some(hit)) => {
            if !vault.join(&hit.rel).is_file() {
                return json!({
                    "state": "gone",
                    "alias": hit.alias,
                    "page": hit.rel,
                    "near": []
                });
            }
            return json!({
                "state": "locked",
                "id": hit.id,
                "alias": hit.alias,
                "kind": hit.kind,
                "page": hit.rel,
                "how": hit.anchor,
                "near": []
            });
        }
        Err(tie) => {
            return json!({
                "state": "tie",
                "left": tie.left_alias,
                "lp": tie.left_rel,
                "right": tie.right_alias,
                "rp": tie.right_rel,
                "near": []
            });
        }
        Ok(None) => {}
    }

    // Check if an alias matched >= LOCK_BAND on a missing or dead/out-of-force page
    let today = Local::now().format("%Y-%m-%d").to_string();
    let mut blocked_best: Option<(i32, String, String, &'static str)> = None;
    for row in &rows {
        let p = vault.join(&row.rel);
        let state_if_blocked = if !p.is_file() {
            Some("gone")
        } else if let Ok(txt) = fs::read_to_string(&p) {
            let (meta, _) = split_frontmatter(&txt);
            if !in_force(&meta, &today) {
                Some("dead")
            } else {
                None
            }
        } else {
            Some("gone")
        };
        if let Some(st) = state_if_blocked {
            for a in &row.aliases {
                let sc = canonical::alias_score(q, a);
                if sc >= canonical::LOCK_BAND
                    && blocked_best.as_ref().map_or(true, |(b, _, _, _)| sc > *b)
                {
                    blocked_best = Some((sc, a.clone(), row.rel.clone(), st));
                }
            }
        }
    }
    if let Some((_, alias, page, st)) = blocked_best {
        return json!({
            "state": st,
            "alias": alias,
            "page": page,
            "near": []
        });
    }

    let near: Vec<Value> = canonical::suggestions(vault, q, &rows, 3)
        .into_iter()
        .filter(|s| s.score >= 60)
        .map(|s| json!({ "alias": s.alias, "page": s.rel, "score": s.score }))
        .collect();

    json!({
        "state": "none",
        "near": near
    })
}

fn filter_real_words(con: &Connection, words: &[String], fallback: bool) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    let pairs: Vec<&String> = words.iter().filter(|w| is_cjk_bigram(w)).collect();
    let mut named_pairs: HashSet<String> = HashSet::new();
    if !pairs.is_empty() {
        for p in &pairs {
            let q_fts = format!("\"{}\"", p.replace('"', ""));
            if let Ok(cnt) = con.query_row(
                "SELECT COUNT(*) FROM docs_fts WHERE docs_fts MATCH ?1",
                params![format!("{{title triggers}} : {q_fts}")],
                |r| r.get::<_, i64>(0),
            ) {
                if cnt > 0 {
                    named_pairs.insert((*p).clone());
                }
            }
        }
    }
    let kept: Vec<String> = words
        .iter()
        .filter(|w| {
            !is_cjk_bigram(w)
                || LEXICON_CONTENT_ZH.contains(*w)
                || LEXICON_GENERIC_ZH.contains(*w)
                || named_pairs.contains(*w)
        })
        .cloned()
        .collect();
    if kept.is_empty() && fallback {
        words.to_vec()
    } else {
        kept
    }
}

fn query_term_df(con: &Connection, words: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let Ok(mut stmt) = con.prepare("SELECT df FROM term_stats WHERE term = ?1") else {
        return map;
    };
    for w in words {
        let mut df: usize = stmt.query_row(params![w], |r| r.get(0)).unwrap_or(0);
        if df == 0 && !is_cjk_bigram(w) {
            let stem = latin_stem(w);
            if stem != *w {
                let stem_df: usize = con
                    .query_row(
                        "SELECT COALESCE(MAX(df), 0) FROM term_stats WHERE term LIKE ?1",
                        params![format!("{stem}%")],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                df = df.max(stem_df);
            }
        }
        map.insert(w.clone(), df);
    }
    map
}

fn page_facts(
    con: &Connection,
    vault: &Path,
    rel: &str,
    qtok: &[String],
    qname: &str,
    score: f64,
    top_score: f64,
) -> Value {
    let row_opt: Option<(i64, String, String, String, String)> = con
        .query_row(
            "SELECT f.rid, d.tier, d.status, d.name_norm, d.how
             FROM files f JOIN docs_meta d ON d.rid = f.rid
             WHERE f.rel = ?1",
            params![rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok();

    let Some((rid, tier, status, name_norm, how)) = row_opt else {
        return json!({
            "rel": rel,
            "score": score,
            "title": page_title_of(vault, rel),
            "tier": "",
            "status": "",
            "how": "",
            "matched": [],
            "boosts": [],
            "base": Value::Null,
            "explained": false,
            "ratio": 100
        });
    };

    let title = page_title_of(vault, rel);
    let mut matched_list = Vec::new();
    let mut base_bm25: Option<f64> = None;
    let mut title_hits = 0usize;

    if !qtok.is_empty() {
        if let Ok((fts_t, fts_tr, fts_b)) = con.query_row(
            "SELECT title, triggers, body FROM docs_fts WHERE rowid = ?1",
            params![rid],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        ) {
            let set_t: HashSet<&str> = fts_t.split_whitespace().collect();
            let set_tr: HashSet<&str> = fts_tr.split_whitespace().collect();
            let set_b: HashSet<&str> = fts_b.split_whitespace().collect();

            let has_tok = |set: &HashSet<&str>, w: &str| -> bool {
                if set.contains(w) {
                    return true;
                }
                let stem = latin_stem(w);
                stem != w && set.iter().any(|k| k.starts_with(&stem))
            };

            for w in qtok {
                let mut wheres = Vec::new();
                if has_tok(&set_t, w) {
                    wheres.push("title");
                    title_hits += 1;
                }
                if has_tok(&set_tr, w) {
                    wheres.push("trigger");
                }
                if has_tok(&set_b, w) {
                    wheres.push("body");
                }
                if !wheres.is_empty() {
                    matched_list.push(json!({ "word": w, "where": wheres }));
                }
            }
        }

        let fts_terms: Vec<String> = qtok
            .iter()
            .map(|w| w.replace('"', ""))
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\""))
            .collect();
        if !fts_terms.is_empty() {
            let match_expr = format!("{{title triggers body}} : ({})", fts_terms.join(" OR "));
            if let Ok(raw_bm) = con.query_row(
                "SELECT bm25(docs_fts, 4.0, 4.0, 1.0) FROM docs_fts WHERE docs_fts MATCH ?1 AND rowid = ?2",
                params![match_expr, rid],
                |r| r.get::<_, f64>(0),
            ) {
                base_bm25 = Some(((-raw_bm) * 1000.0).round() / 1000.0);
            }
        }
    }

    let mut boosts = Vec::new();
    let tier_f = match tier.as_str() {
        "rule" => 1.42,
        "topic" => 1.0,
        "project" => 1.08,
        "log" => 0.72,
        "dead" => 0.15,
        _ => 1.0,
    };
    boosts.push(json!({ "code": "tier", "tier": tier, "f": tier_f }));
    let mut factor = tier_f;
    if tier == "topic" {
        let tf = if title_hits > 0 { 1.55 } else { 0.85 };
        boosts.push(json!({
            "code": if title_hits > 0 { "topic_named" } else { "topic_unnamed" },
            "f": tf
        }));
        factor *= tf;
    }
    if qname.chars().count() >= 2 && name_norm.contains(qname) {
        boosts.push(json!({ "code": "title", "f": 1.35 }));
        factor *= 1.35;
    }

    let explained = base_bm25.map_or(false, |b| ((b * factor) - score).abs() < 0.01);
    let ratio = if top_score > 0.0 {
        ((100.0 * score) / top_score).round() as i64
    } else {
        100
    };

    json!({
        "rel": rel,
        "score": score,
        "title": title,
        "tier": tier,
        "status": status,
        "how": how,
        "matched": matched_list,
        "boosts": boosts,
        "base": base_bm25,
        "explained": explained,
        "ratio": ratio
    })
}

fn compute_refusal_reasons(
    con: &Connection,
    vault: &Path,
    q: &str,
    raw_tokens: &[String],
    df: &HashMap<String, usize>,
    res: &recall::RecallResult,
    opened: &recall::RecallResult,
) -> Vec<Value> {
    if !res.missing_identifiers.is_empty() {
        return vec![json!({
            "code": "r_identifier",
            "names": res.missing_identifiers.join(", ")
        })];
    }
    if raw_tokens.is_empty() {
        return vec![json!({ "code": "r_no_words" })];
    }
    let absent_all: Vec<String> = raw_tokens
        .iter()
        .filter(|t| *df.get(*t).unwrap_or(&0) == 0)
        .cloned()
        .collect();
    let absent = filter_real_words(con, &absent_all, false);

    if opened.hits.is_empty() {
        return vec![json!({ "code": "r_nothing", "absent": absent })];
    }

    let n_docs: usize = con
        .query_row("SELECT COUNT(*) FROM files WHERE 1=1", [], |r| r.get(0))
        .unwrap_or(1)
        .max(1);
    let scale = ((n_docs as f64 / 200.0).ln_1p() / 6.0_f64.ln()).clamp(0.25, 1.0);
    let qa = analyze_query(q);
    let single = qa.content_tokens.len() <= 1;
    let top_score = opened.hits[0].score;
    let strong = opened.strong;

    let mut unseen_latin = Vec::new();
    let mut unseen_cjk = Vec::new();
    let mut total_distinctive = 0usize;
    let long_hangul: Vec<&String> = qa
        .content_tokens
        .iter()
        .filter(|t| {
            t.chars().count() >= 3
                && t.chars().all(|c| matches!(c as u32, 0xAC00..=0xD7AF))
        })
        .collect();
    for tok in &qa.content_tokens {
        if GENERIC_WORKFLOW_TERMS.contains(tok.as_str())
            || LEXICON_GENERIC_ZH.contains(tok)
            || EURO_STOP.contains(tok.as_str())
        {
            continue;
        }
        if tok.chars().count() == 2
            && tok.chars().all(|c| matches!(c as u32, 0xAC00..=0xD7AF))
            && long_hangul.iter().any(|lh| lh.contains(tok.as_str()))
        {
            continue;
        }
        let mut t_df = *df.get(tok).unwrap_or(&0);
        if t_df == 0 && !is_cjk_bigram(tok) && tok.is_ascii() {
            if let Ok(mut stmt) = con.prepare("SELECT df FROM term_stats WHERE term = ?1") {
                for f in latin_forms(tok) {
                    let fd: usize = stmt.query_row(params![&f], |r| r.get(0)).unwrap_or(0);
                    if fd > 0 {
                        t_df = fd;
                        break;
                    }
                }
            }
        }
        if !is_cjk_bigram(tok) {
            let min_len = if tok.is_ascii() { 3 } else { 2 };
            if tok.chars().count() >= min_len && !tok.chars().all(|c| c.is_ascii_digit()) {
                total_distinctive += 1;
                if t_df == 0 {
                    unseen_latin.push(tok.clone());
                }
            }
        } else if LEXICON_CONTENT_ZH.contains(tok) || (t_df > 0 && t_df * 6 <= n_docs.max(12)) {
            total_distinctive += 1;
            if t_df == 0 {
                unseen_cjk.push(tok.clone());
            }
        }
    }

    // Count how many query words matched the top page
    let top_rel = &opened.hits[0].rel;
    let top_doc_toks: HashSet<String> = fs::read_to_string(vault.join(top_rel))
        .map(|txt| tokens(&txt).into_iter().collect())
        .unwrap_or_default();
    let top_matched_cnt = qa
        .content_tokens
        .iter()
        .filter(|qt| {
            let st = latin_stem(qt);
            top_doc_toks.contains(*qt)
                || (qt.is_ascii() && latin_forms(qt).iter().any(|f| top_doc_toks.contains(f)))
                || (st != **qt && top_doc_toks.iter().any(|dt| dt.starts_with(&st)))
        })
        .count();

    let mut reasons = Vec::new();
    if !unseen_latin.is_empty() && (unseen_latin.len() >= 2 && unseen_latin.len() + 1 >= strong || strong <= 2) {
        reasons.push(json!({ "code": "r_unknown", "absent": unseen_latin }));
    }
    if !unseen_cjk.is_empty() && (strong <= 1 || unseen_cjk.len() >= 2) {
        reasons.push(json!({ "code": "r_unknown", "absent": unseen_cjk }));
    }
    if !single && absent.len() >= 2 && absent.len() >= top_matched_cnt {
        reasons.push(json!({
            "code": "r_off_vault",
            "n": absent.len(),
            "m": top_matched_cnt,
            "absent": absent
        }));
    }
    if single {
        let bar = ((4.5 * scale) * 10.0).round() / 10.0;
        if top_score < 4.5 * scale {
            reasons.push(json!({
                "code": "r_score",
                "score": (top_score * 10.0).round() / 10.0,
                "bar": bar,
                "absent": absent
            }));
        }
    } else {
        if strong == 0 {
            reasons.push(json!({ "code": "r_no_strong", "absent": absent }));
        } else if strong < 2 && top_score < 22.0 * scale && total_distinctive >= 2 {
            reasons.push(json!({
                "code": "r_one_word",
                "n": strong,
                "score": (top_score * 10.0).round() / 10.0,
                "bar": ((22.0 * scale) * 10.0).round() / 10.0,
                "absent": absent
            }));
        }
        if top_score < 7.5 * scale {
            reasons.push(json!({
                "code": "r_score",
                "score": (top_score * 10.0).round() / 10.0,
                "bar": ((7.5 * scale) * 10.0).round() / 10.0,
                "absent": absent
            }));
        }
    }

    if reasons.is_empty() {
        if !absent.is_empty() {
            reasons.push(json!({ "code": "r_unknown", "absent": absent }));
        } else {
            reasons.push(json!({
                "code": "r_one_word",
                "n": strong,
                "score": (top_score * 10.0).round() / 10.0,
                "bar": ((22.0 * scale) * 10.0).round() / 10.0,
                "absent": absent
            }));
        }
    }
    reasons
}

fn card_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for t in tokens(text) {
        if !EN_STOP.contains(t.as_str()) && t.chars().count() >= 2 && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

fn explain_cards(vault: &Path, q: &str, shown_rels: &[String]) -> Value {
    let on = crate::ops::experience_digest_on();
    let settings = vault_settings(vault);
    let hot_days: i64 = settings
        .get("hot_days")
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);

    let folder = zones::path(vault, "02 经验与方法/经验卡");
    let mut cards = Vec::new();
    if folder.is_dir() {
        if let Ok(rd) = fs::read_dir(&folder) {
            let mut paths: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
                .collect();
            paths.sort();
            for p in paths {
                let Ok(raw) = fs::read_to_string(&p) else {
                    continue;
                };
                let (meta, body) = split_frontmatter(&raw);
                if meta.get("type").map(String::as_str) != Some("experience-card") {
                    continue;
                }
                let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_default();
                if DEAD_STATUSES.contains(&st.as_str()) {
                    continue;
                }
                let mut fields: HashMap<String, String> = HashMap::new();
                for line in body.lines() {
                    if let Some(caps) = CARD_FIELD_RE.captures(line) {
                        let k = match caps[1].to_lowercase().as_str() {
                            "situation" | "处境" => "处境",
                            "lesson" | "通用说法" => "通用说法",
                            "when" | "适用于" => "适用于",
                            "source" | "出处" => "出处",
                            _ => "",
                        };
                        if !k.is_empty() {
                            fields.entry(k.to_string()).or_insert_with(|| caps[2].trim().to_string());
                        }
                    }
                }
                let rel = p
                    .strip_prefix(vault)
                    .map(|rp| rp.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let fname = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let cid = meta.get("card_id").cloned().unwrap_or_else(|| {
                    let mut h = Sha1::new();
                    h.update(fname.as_bytes());
                    format!("E{}", &hex::encode(h.finalize())[..4])
                });
                let title = meta
                    .get("title")
                    .cloned()
                    .unwrap_or_else(|| fname.trim_end_matches(".md").to_string())
                    .trim_start_matches("经验｜")
                    .trim_start_matches("Lesson: ")
                    .to_string();
                let lesson = fields.get("通用说法").cloned().unwrap_or_default();
                let when_raw = meta
                    .get("when")
                    .cloned()
                    .or_else(|| fields.get("适用于").cloned())
                    .unwrap_or_default();
                let phrases: Vec<String> = CARD_SPLIT_RE
                    .split(&when_raw)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                let src = meta
                    .get("source_ref")
                    .cloned()
                    .or_else(|| fields.get("出处").cloned())
                    .unwrap_or_default();
                cards.push((cid, rel, title, lesson, phrases, src));
            }
        }
    }

    let total = cards.len();
    if !on || total == 0 || q.is_empty() {
        return json!({
            "on": on,
            "total": total,
            "digest_max": 30,
            "overlap": [],
            "from_pages": [],
            "hot_days": hot_days
        });
    }

    let q_words: HashSet<String> = card_words(q).into_iter().collect();
    let mut scored_overlap: Vec<(f64, Value)> = Vec::new();

    for (cid, rel, title, lesson, phrases, _) in &cards {
        let mut best_cov = 0.0_f64;
        let mut best_shared: Vec<String> = Vec::new();
        for ph in phrases {
            let pw = card_words(ph);
            if pw.len() < 2 {
                continue;
            }
            let shared: Vec<String> = pw.iter().filter(|w| q_words.contains(*w)).cloned().collect();
            let cov = shared.len() as f64 / pw.len() as f64;
            if shared.len() >= 2 && cov >= 0.6 && cov > best_cov {
                best_cov = cov;
                best_shared = shared;
            }
        }
        if !best_shared.is_empty() {
            let disp_lesson = if lesson.is_empty() { title } else { lesson };
            scored_overlap.push((
                best_cov,
                json!({
                    "id": cid,
                    "rel": rel,
                    "lesson": redact(disp_lesson),
                    "words": best_shared,
                    "cold": false
                }),
            ));
        }
    }
    scored_overlap.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let overlap: Vec<Value> = scored_overlap.into_iter().take(3).map(|(_, v)| v).collect();

    let mut from_pages = Vec::new();
    for (cid, rel, title, lesson, _, src) in &cards {
        if src.is_empty() {
            continue;
        }
        for srel in shown_rels {
            let stem = Path::new(srel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !stem.is_empty() && src.contains(stem) {
                let disp_lesson = if lesson.is_empty() { title } else { lesson };
                from_pages.push(json!({
                    "id": cid,
                    "rel": rel,
                    "lesson": redact(disp_lesson),
                    "page": srel
                }));
                break;
            }
        }
    }

    json!({
        "on": on,
        "total": total,
        "digest_max": 30,
        "overlap": overlap,
        "from_pages": from_pages,
        "hot_days": hot_days
    })
}

fn explain_mention(vault: &Path, q: &str, top_rels: &[String]) -> Value {
    let hook_on = capture::prompt_routes_enabled();
    let index_on = capture::standing_index_enabled();
    let hook_hits = if !q.is_empty() && hook_on {
        capture::recollect_hits_readonly(vault, q)
    } else {
        Vec::new()
    };
    let hook_json: Vec<Value> = hook_hits
        .iter()
        .map(|h| {
            json!({
                "rel": zones::real(vault, &h.rel),
                "route": h.route,
                "word": h.word
            })
        })
        .collect();

    let mut indexed_topics: HashMap<String, String> = HashMap::new();
    if index_on && capture::has_own_alias_table(vault) {
        for r in canonical::load_rows(vault) {
            let canon = zones::canon(vault, &r.rel);
            if let Some(first_a) = r.aliases.first() {
                indexed_topics.entry(canon).or_insert_with(|| first_a.clone());
            }
        }
    }

    let mut rels_order: Vec<String> = Vec::new();
    for h in &hook_hits {
        let real = zones::real(vault, &h.rel);
        if !rels_order.contains(&real) {
            rels_order.push(real);
        }
    }
    for tr in top_rels {
        if !rels_order.contains(tr) {
            rels_order.push(tr.clone());
        }
    }

    let pages_json: Vec<Value> = rels_order
        .iter()
        .map(|rel| {
            let canon = zones::canon(vault, rel);
            if let Some(tname) = indexed_topics.get(&canon) {
                json!({ "rel": rel, "indexed": true, "name": tname })
            } else {
                json!({ "rel": rel, "indexed": false, "name": "" })
            }
        })
        .collect();

    let mut history_json: Vec<Value> = Vec::new();
    let rec_log = state_dir().join("recalled.jsonl");
    if rec_log.is_file() && !rels_order.is_empty() {
        let want: HashSet<String> = rels_order.iter().map(|r| zones::canon(vault, r)).collect();
        if let Ok(raw) = fs::read_to_string(&rec_log) {
            let all_lines: Vec<&str> = raw.lines().collect();
            let start = all_lines.len().saturating_sub(2000);
            let mut matched_rows = Vec::new();
            for line in &all_lines[start..] {
                if let Ok(d) = serde_json::from_str::<Value>(line) {
                    if let Some(pg) = d.get("page").and_then(|v| v.as_str()) {
                        if want.contains(pg) {
                            let ts: String = d
                                .get("ts")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .chars()
                                .take(20)
                                .collect();
                            matched_rows.push((
                                ts.clone(),
                                json!({
                                    "ts": ts,
                                    "agent": d.get("agent").and_then(|v| v.as_str()).unwrap_or(""),
                                    "route": d.get("route").and_then(|v| v.as_str()).unwrap_or(""),
                                    "word": d.get("word").and_then(|v| v.as_str()).unwrap_or(""),
                                    "rel": zones::real(vault, pg),
                                }),
                            ));
                        }
                    }
                }
            }
            matched_rows.sort_by(|a, b| b.0.cmp(&a.0));
            history_json = matched_rows.into_iter().take(5).map(|(_, v)| v).collect();
        }
    }

    json!({
        "hook_on": hook_on,
        "index_on": index_on,
        "hook": hook_json,
        "pages": pages_json,
        "history": history_json
    })
}

pub fn explain_json(vault: &Path, question: &str, lang_opt: Option<&str>) -> Value {
    let q = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let vlang = zones::lang(vault);
    let lang = match lang_opt {
        Some("en") => "en",
        Some("zh") => "zh",
        _ => vlang,
    };

    let lock = explain_lock(vault, &q);
    let db_path = index::cache_path(vault);
    let Ok(mut con) = index::connect(&db_path) else {
        return json!({
            "question": q,
            "lang": lang,
            "vault_lang": vlang,
            "vault": vault.to_string_lossy(),
            "lock": lock,
            "confidence": "none",
            "margin": 0.0,
            "partial": false,
            "clipped": false,
            "words": { "raw": [], "used": [], "absent": [] },
            "pages": [],
            "assoc": [],
            "conflict": Value::Null,
            "kb": [],
            "kb_only": false,
            "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST },
            "refusal": [{ "code": "r_no_words" }],
            "cards": { "on": false, "total": 0, "digest_max": 30, "overlap": [], "from_pages": [], "hot_days": 30 },
            "mention": { "hook_on": false, "index_on": false, "hook": [], "pages": [], "history": [] },
            "verdict": "none"
        });
    };

    let res = if q.is_empty() {
        let _ = index::refresh(vault, &mut con, false);
        recall::RecallResult {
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
            stats: Default::default(),
            asked: Vec::new(),
            asked_lead: false,
            missing_identifiers: Vec::new(),
            history_matches: None,
            unseen_note: None,
        }
    } else {
        recall::recall(vault, &mut con, &q, "", DEFAULT_LIMIT, 0, true, true)
    };

    let qa = analyze_query(&q);
    let raw_words = if q.is_empty() {
        Vec::new()
    } else {
        qa.raw_tokens.clone()
    };
    let df = query_term_df(&con, &raw_words);
    let used_src = if res.query_tokens.is_empty() {
        &raw_words
    } else {
        &res.query_tokens
    };
    let used_words = filter_real_words(&con, used_src, true);
    let absent_raw: Vec<String> = raw_words
        .iter()
        .filter(|w| *df.get(*w).unwrap_or(&0) == 0)
        .cloned()
        .collect();
    let absent_words = filter_real_words(&con, &absent_raw, false);

    let qname = compact_norm(&q);
    let top_score = res
        .hits
        .iter()
        .map(|h| h.score)
        .fold(0.0_f64, f64::max);

    let mut pages = Vec::new();
    for (idx, h) in res.hits.iter().enumerate() {
        let mut info = page_facts(
            &con,
            vault,
            &h.rel,
            &res.query_tokens,
            &qname,
            h.score,
            top_score,
        );
        let (replaces, replaced_by) = associate::supersede_sides(&con, vault, &h.rel);
        let reordered = res
            .conflict
            .as_ref()
            .map_or(false, |c| c.reorder && h.rel == c.newer && idx == 0);
        if let Some(obj) = info.as_object_mut() {
            obj.insert("n".to_string(), json!(idx + 1));
            obj.insert(
                "conflict".to_string(),
                json!(h.conflict.clone().unwrap_or_default()),
            );
            obj.insert("replaces".to_string(), json!(replaces));
            obj.insert("replaced_by".to_string(), json!(replaced_by));
            obj.insert("reordered".to_string(), json!(reordered));
        }
        pages.push(info);
    }

    let assoc_json: Vec<Value> = res
        .assoc
        .iter()
        .enumerate()
        .map(|(idx, a)| {
            json!({
                "n": idx + 1,
                "rel": a.rel,
                "tier": a.tier,
                "status": a.status,
                "how": a.how,
                "score": a.score,
                "title": page_title_of(vault, &a.rel),
                "via": a.via
            })
        })
        .collect();

    let kb_only = (res.confidence == "none" || res.hits.is_empty()) && !res.kb.is_empty();
    let refusal = if res.confidence == "none" {
        if q.is_empty() {
            vec![json!({ "code": "r_no_words" })]
        } else {
            let opened = recall::recall(vault, &mut con, &q, "", 5, 0, false, false);
            compute_refusal_reasons(&con, vault, &q, &raw_words, &df, &res, &opened)
        }
    } else {
        Vec::new()
    };

    let shown_rels: Vec<String> = res.hits.iter().map(|h| h.rel.clone()).collect();
    let cards = explain_cards(vault, &q, &shown_rels);
    let top1: Vec<String> = shown_rels.iter().take(1).cloned().collect();
    let mention = explain_mention(vault, &q, &top1);

    let verdict = if lock.get("state").and_then(|v| v.as_str()) == Some("locked") {
        "locked"
    } else if res.confidence == "none" {
        "none"
    } else if res.partial {
        "partial"
    } else {
        "answer"
    };

    json!({
        "question": q,
        "lang": lang,
        "vault_lang": vlang,
        "vault": vault.to_string_lossy(),
        "lock": lock,
        "confidence": res.confidence,
        "margin": res.margin,
        "partial": res.partial,
        "clipped": res.clipped,
        "words": {
            "raw": raw_words,
            "used": used_words,
            "absent": absent_words
        },
        "pages": pages,
        "assoc": assoc_json,
        "conflict": res.conflict,
        "kb": res.kb,
        "kb_only": kb_only,
        "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST },
        "refusal": refusal,
        "cards": cards,
        "mention": mention,
        "verdict": verdict
    })
}

fn tier_label(en: bool, tier: &str) -> &'static str {
    match (en, tier) {
        (true, "rule") => "rule page (decisions, preferences, corrections)",
        (true, "topic") => "topic page",
        (true, "project") => "project page",
        (true, "log") => "daily-log page",
        (true, "dead") => "page out of play (replaced, retired or machine-written)",
        (true, _) => "ordinary page",
        (false, "rule") => "规则页（决定、偏好、纠错）",
        (false, "topic") => "主题档案",
        (false, "project") => "项目页",
        (false, "log") => "时间日志页",
        (false, "dead") => "不参与作答的页（已取代、退役或机器生成）",
        (false, _) => "普通页",
    }
}

fn format_boost(en: bool, b: &Value) -> String {
    let code = b.get("code").and_then(|v| v.as_str()).unwrap_or("");
    let f = b.get("f").and_then(|v| v.as_f64()).unwrap_or(1.0);
    match (en, code) {
        (true, "tier") => {
            let tr = b.get("tier").and_then(|v| v.as_str()).unwrap_or("other");
            format!("{} ×{f}", tier_label(true, tr))
        }
        (false, "tier") => {
            let tr = b.get("tier").and_then(|v| v.as_str()).unwrap_or("other");
            format!("{} ×{f}", tier_label(false, tr))
        }
        (true, "topic_named") => format!("the question names this topic ×{f}"),
        (false, "topic_named") => format!("问题点了这个主题 ×{f}"),
        (true, "topic_unnamed") => format!("a topic page the question does not name ×{f}"),
        (false, "topic_unnamed") => format!("问题没点名的主题档案 ×{f}"),
        (true, "title") => format!("the question is this page's name ×{f}"),
        (false, "title") => format!("问题就是这一页的名字 ×{f}"),
        _ => format!("×{f}"),
    }
}

pub fn why_blocks(exp: &Value) -> Vec<Value> {
    let en = exp.get("lang").and_then(|v| v.as_str()) != Some("zh");
    let mut out: Vec<Value> = Vec::new();
    let push_h = |out: &mut Vec<Value>, s: &str| out.push(json!({ "t": "h", "x": s }));
    let push_p = |out: &mut Vec<Value>, s: String| out.push(json!({ "t": "p", "x": s }));
    let push_li = |out: &mut Vec<Value>, s: String, lvl: usize, page: &str| {
        out.push(json!({ "t": "li", "x": s, "lvl": lvl, "page": page }));
    };

    let q = exp.get("question").and_then(|v| v.as_str()).unwrap_or("");
    let verdict = exp.get("verdict").and_then(|v| v.as_str()).unwrap_or("none");
    let conf = exp.get("confidence").and_then(|v| v.as_str()).unwrap_or("none");
    let margin = exp.get("margin").and_then(|v| v.as_f64()).unwrap_or(0.0);

    // Header + Verdict
    push_h(&mut out, if en { "Question" } else { "问题" });
    push_p(&mut out, if q.is_empty() { "(empty)".to_string() } else { q.to_string() });
    let verdict_line = match (en, verdict) {
        (true, "locked") => "Answered by an alias lock: the question names a page the alias table points at.".to_string(),
        (false, "locked") => "别名锁直接答了：问题点到了别名表里指向的那一页。".to_string(),
        (true, "none") => "The memory does not know this: no page covers enough of the question, so nothing is offered.".to_string(),
        (false, "none") => "库里没有：没有哪一页覆盖了足够多的问题，所以什么也不给。".to_string(),
        (true, "partial") => "Found pages, but only one word of the question matched them. Confidence: low; they may be about something else.".to_string(),
        (false, "partial") => "找到了页面，但问题里只有一个词对上，置信度 low：它们可能说的是别的事。".to_string(),
        (true, _) => format!("The ranked search found pages. Match confidence: {conf}."),
        (false, _) => format!("排序搜索找到了页面，匹配置信度：{conf}。"),
    };
    push_p(&mut out, verdict_line);

    // 1. Alias lock
    push_h(&mut out, if en { "1. The alias lock" } else { "一、别名锁" });
    let lock = exp.get("lock").cloned().unwrap_or_else(|| json!({}));
    let lstate = lock.get("state").and_then(|v| v.as_str()).unwrap_or("none");
    match lstate {
        "locked" => {
            let kind = lock.get("kind").and_then(|v| v.as_str()).unwrap_or("exact");
            let alias = lock.get("alias").and_then(|v| v.as_str()).unwrap_or("");
            let page = lock.get("page").and_then(|v| v.as_str()).unwrap_or("");
            let how_phrase = match (en, kind) {
                (true, "inside") => "contains, and is mostly about,",
                (true, "part") => "is most of",
                (true, "token") => "has as one of its words the whole alias",
                (true, _) => "is exactly",
                (false, "inside") => "包含并且主要在问",
                (false, "part") => "占了大半个",
                (false, "token") => "里有一个词正好是整个别名",
                (false, _) => "就是",
            };
            push_li(
                &mut out,
                if en {
                    format!("The question {how_phrase} the alias “{alias}”, which the alias table lists for {page}. A lock answers at once, so the ranked search did not decide this.")
                } else {
                    format!("问题{how_phrase}别名「{alias}」，别名表把它列在 {page} 名下。锁是直接答，这一题没走排序。")
                },
                0,
                page,
            );
            if let Some(h) = lock.get("how").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                push_li(
                    &mut out,
                    if en {
                        format!("The one-line answer on file for that alias: {h}")
                    } else {
                        format!("这个别名登记的一句话答案：{h}")
                    },
                    1,
                    "",
                );
            }
        }
        "tie" => {
            let left = lock.get("left").and_then(|v| v.as_str()).unwrap_or("");
            let lp = lock.get("lp").and_then(|v| v.as_str()).unwrap_or("");
            let right = lock.get("right").and_then(|v| v.as_str()).unwrap_or("");
            let rp = lock.get("rp").and_then(|v| v.as_str()).unwrap_or("");
            push_li(
                &mut out,
                if en {
                    format!("No lock: the question matches two different pages equally well ({left} → {lp}; {right} → {rp}). A lock does not guess between them.")
                } else {
                    format!("没有锁：问题同样好地对上了两个不同的页（{left} → {lp}；{right} → {rp}）。锁不在两者之间猜。")
                },
                0,
                "",
            );
        }
        "dead" | "gone" => {
            let alias = lock.get("alias").and_then(|v| v.as_str()).unwrap_or("");
            let page = lock.get("page").and_then(|v| v.as_str()).unwrap_or("");
            let msg = if lstate == "dead" {
                if en {
                    format!("No lock: the alias “{alias}” matches, but its page {page} is no longer in force (replaced, retired or expired), so the lock does not claim it.")
                } else {
                    format!("没有锁：别名「{alias}」对上了，但它的页 {page} 已经不生效（被取代、退役或过期），锁不认领它。")
                }
            } else if en {
                format!("No lock: the alias “{alias}” matches, but its page {page} is not in the memory any more.")
            } else {
                format!("没有锁：别名「{alias}」对上了，但它的页 {page} 已经不在库里。")
            };
            push_li(&mut out, msg, 0, page);
        }
        _ => {
            push_li(
                &mut out,
                if en {
                    "No lock: no exact alias with a supported answer matched.".to_string()
                } else {
                    "没有锁：别名表里没有哪个别名和问题够接近。".to_string()
                },
                0,
                "",
            );
            if let Some(near) = lock.get("near").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
                let items: Vec<String> = near
                    .iter()
                    .map(|n| {
                        format!(
                            "“{}” → {}",
                            n.get("alias").and_then(|v| v.as_str()).unwrap_or(""),
                            n.get("page").and_then(|v| v.as_str()).unwrap_or("")
                        )
                    })
                    .collect();
                push_li(
                    &mut out,
                    if en {
                        format!("Closest aliases (hints only, never an answer): {}.", items.join("; "))
                    } else {
                        format!("最接近的别名（只是提示，不当答案）：{}。", items.join("；"))
                    },
                    1,
                    "",
                );
            }
        }
    }

    // 2. Words
    push_h(&mut out, if en { "2. The words of the question" } else { "二、问题里的词" });
    let words_obj = exp.get("words").cloned().unwrap_or_else(|| json!({}));
    let raw_arr = words_obj.get("raw").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if raw_arr.is_empty() {
        push_li(
            &mut out,
            if en {
                "Nothing is left of the question once function words are dropped, so there is nothing to look up.".to_string()
            } else {
                "去掉虚词以后问题里什么都不剩，没有可查的。".to_string()
            },
            0,
            "",
        );
    } else {
        let sep = if en { ", " } else { "、" };
        let used_strs: Vec<&str> = words_obj
            .get("used")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        push_li(
            &mut out,
            if en {
                format!("Words used to rank: {}.", used_strs.join(sep))
            } else {
                format!("用来排序的词：{}。", used_strs.join(sep))
            },
            0,
            "",
        );
        let absent_strs: Vec<&str> = words_obj
            .get("absent")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .take(10)
            .collect();
        if !absent_strs.is_empty() {
            push_li(
                &mut out,
                if en {
                    format!("Words of the question that no page contains: {}.", absent_strs.join(sep))
                } else {
                    format!("问题里整个库都没有页面含有的词：{}。", absent_strs.join(sep))
                },
                0,
                "",
            );
        }
    }

    // 3. Pages
    let h3 = match (en, verdict) {
        (true, "locked") => "3. The pages the ranked search would give (the lock answered first and skipped it)",
        (false, "locked") => "三、排序搜索会给出的页面（锁先答了，没走这一步）",
        (true, "none") => "3. The closest pages (found, but not offered: the memory refused)",
        (false, "none") => "三、最接近的页（找到了，但没有给出：库里没有）",
        (true, _) => "3. The pages, in order",
        (false, _) => "三、页面和顺序",
    };
    push_h(&mut out, h3);
    let pages_arr = exp.get("pages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if pages_arr.is_empty() {
        push_li(&mut out, if en { "none".to_string() } else { "无".to_string() }, 0, "");
    }
    for pg in &pages_arr {
        let n = pg.get("n").and_then(|v| v.as_i64()).unwrap_or(1);
        let rel = pg.get("rel").and_then(|v| v.as_str()).unwrap_or("");
        let title = pg.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let tier = pg.get("tier").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("other");
        let status = pg.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let score = pg.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let st_part = if status.is_empty() {
            String::new()
        } else if en {
            format!(", status {status}")
        } else {
            format!("，状态 {status}")
        };
        push_li(
            &mut out,
            if en {
                format!("#{n} {rel}: {title} (tier {tier}{st_part}, score {score})")
            } else {
                format!("第{n}：{rel}：{title}（层级 {tier}{st_part}，得分 {score}）")
            },
            0,
            rel,
        );

        let matched = pg.get("matched").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if !matched.is_empty() {
            let parts: Vec<String> = matched
                .iter()
                .map(|m| {
                    let w = m.get("word").and_then(|v| v.as_str()).unwrap_or("");
                    let whs: Vec<&str> = m
                        .get("where")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|x| x.as_str())
                        .map(|wh| match (en, wh) {
                            (true, "title") => "title",
                            (true, "trigger") => "aliases or triggers",
                            (true, _) => "text",
                            (false, "title") => "标题",
                            (false, "trigger") => "别名或触发词",
                            (false, _) => "正文",
                        })
                        .collect();
                    let w_joined = whs.join(" + ");
                    if en {
                        format!("{w} in the {w_joined}")
                    } else {
                        format!("{w}（在{w_joined}里）")
                    }
                })
                .collect();
            let sep = if en { "; " } else { "；" };
            push_li(
                &mut out,
                if en {
                    format!("matched the question's words {}", parts.join(sep))
                } else {
                    format!("对上了问题里的词 {}", parts.join(sep))
                },
                1,
                "",
            );
        } else {
            push_li(
                &mut out,
                if en {
                    "no word of the question is in this page by itself (it is listed for another reason, below)".to_string()
                } else {
                    "问题里的词没有哪个单独出现在这一页（它因为别的原因列在这里，见下）".to_string()
                },
                1,
                "",
            );
        }

        if pg.get("explained").and_then(|v| v.as_bool()) == Some(true) {
            let base = pg.get("base").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let boosts = pg
                .get("boosts")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .map(|b| format_boost(en, b))
                .collect::<Vec<_>>()
                .join(" × ");
            let ratio = pg.get("ratio").and_then(|v| v.as_i64()).unwrap_or(100);
            let rank_tail = if n == 1 || ratio >= 100 {
                if en {
                    "highest score of the pages that matched".to_string()
                } else {
                    "命中的页里得分最高".to_string()
                }
            } else if en {
                format!("{ratio}% of the top score")
            } else {
                format!("得分是第一名的 {ratio}%")
            };
            push_li(
                &mut out,
                if en {
                    format!("score {score} = text relevance {base} × {boosts}; {rank_tail}")
                } else {
                    format!("得分 {score} = 正文相关度 {base} × {boosts}；{rank_tail}")
                },
                1,
                "",
            );
        } else {
            push_li(
                &mut out,
                if en {
                    format!("score {score}")
                } else {
                    format!("得分 {score}")
                },
                1,
                "",
            );
        }

        if pg.get("reordered").and_then(|v| v.as_bool()) == Some(true) {
            push_li(
                &mut out,
                if en {
                    "moved to first place because it is the newer one".to_string()
                } else {
                    "因为它是较新的一页，被挪到了第一位".to_string()
                },
                1,
                "",
            );
        }
        if let Some(cf) = pg.get("conflict").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            let cf_msg = match (en, cf) {
                (true, "newer") => "the newer of two pages that say different things about this (see section 6)",
                (true, "older") => "the older of two pages that say different things about this (see section 6)",
                (true, _) => "one of two pages that may disagree (see section 6)",
                (false, "newer") => "两个说法不同的页里较新的一页（见第六节）",
                (false, "older") => "两个说法不同的页里较早的一页（见第六节）",
                (false, _) => "可能互相矛盾的两页之一（见第六节）",
            };
            push_li(&mut out, cf_msg.to_string(), 1, "");
        }
        let rep_by: Vec<&str> = pg
            .get("replaced_by")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        if !rep_by.is_empty() {
            push_li(
                &mut out,
                if en {
                    format!("this page was replaced by {}: shown so you can see what changed, never offered as the answer", rep_by.join(", "))
                } else {
                    format!("这一页已被 {} 取代：列出来是让你看到改了什么，不会当答案给", rep_by.join(", "))
                },
                1,
                "",
            );
        }
        let reps: Vec<&str> = pg
            .get("replaces")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .collect();
        if !reps.is_empty() {
            push_li(
                &mut out,
                if en {
                    format!("this page replaces {}", reps.join(", "))
                } else {
                    format!("这一页取代了 {}", reps.join(", "))
                },
                1,
                "",
            );
        }
        if let Some(how) = pg.get("how").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            push_li(
                &mut out,
                if en {
                    format!("one-line answer (from the page): {how}")
                } else {
                    format!("一句话答案（取自这一页）：{how}")
                },
                1,
                "",
            );
        }
    }

    if !pages_arr.is_empty() && verdict != "none" {
        let n_slots = exp.get("slots").and_then(|s| s.get("n")).and_then(|v| v.as_i64()).unwrap_or(5);
        let k_slots = exp.get("slots").and_then(|s| s.get("k")).and_then(|v| v.as_i64()).unwrap_or(3);
        push_p(
            &mut out,
            if en {
                format!("A lookup gives {n_slots} pages: the first {k_slots} are always the question's own matches, the rest go to connected pages when there are any.")
            } else {
                format!("一次查询给 {n_slots} 页：前 {k_slots} 页永远是问题自己的命中，后面的位置有联想页就给联想页。")
            },
        );
    }

    let kb_arr = exp.get("kb").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if !kb_arr.is_empty() {
        push_p(
            &mut out,
            if en {
                "In your knowledge base (reference material someone else wrote: listed apart, never counted as something you decided, and it sets no confidence):".to_string()
            } else {
                "知识库里的页（别人写的参考资料：单列，不算你定过的事，也不影响置信度）：".to_string()
            },
        );
        for k in &kb_arr {
            let rel = k.get("rel").and_then(|v| v.as_str()).unwrap_or("");
            let title = k.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let kind = k.get("kb").and_then(|v| v.as_str()).unwrap_or("declared");
            let sig = k.get("signals").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("-");
            let score = k.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let why_kb = match (en, kind) {
                (true, "clippings") => "a clipping".to_string(),
                (true, "auto") => format!("recognised as reference material by how it reads ({sig}); `lmemory kb mine PAGE` says it is yours"),
                (true, _) => "in a declared knowledge-base folder".to_string(),
                (false, "clippings") => "剪藏".to_string(),
                (false, "auto") => format!("按页面特征自动认作参考资料（{sig}）；`lmemory kb mine 页面` 可标成你自己的"),
                (false, _) => "在声明过的知识库文件夹里".to_string(),
            };
            push_li(
                &mut out,
                if en {
                    format!("{rel}: {title} ({why_kb}, score {score})")
                } else {
                    format!("{rel}：{title}（{why_kb}，得分 {score}）")
                },
                0,
                rel,
            );
            if let Some(src) = k.get("source").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                push_li(
                    &mut out,
                    if en { format!("source: {src}") } else { format!("出处：{src}") },
                    1,
                    "",
                );
            }
        }
    }

    // 4. Confidence
    push_h(&mut out, if en { "4. Why this confidence" } else { "四、为什么是这个置信度" });
    if conf == "none" {
        push_li(
            &mut out,
            if en {
                "none: the memory refused. Reasons below.".to_string()
            } else {
                "none：库里没有。原因见下。".to_string()
            },
            0,
            "",
        );
        if exp.get("kb_only").and_then(|v| v.as_bool()) == Some(true) {
            push_li(
                &mut out,
                if en {
                    "Only your knowledge base matched: your memory has nothing on this, and the receipt's first line says so.".to_string()
                } else {
                    "只有知识库对得上：你的记忆里没有这件事，回执第一行就这么说。".to_string()
                },
                1,
                "",
            );
        }
        let used_fallback: Vec<&str> = words_obj
            .get("used")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .take(6)
            .collect();
        let sep = if en { ", " } else { "、" };
        for r in exp.get("refusal").and_then(|v| v.as_array()).into_iter().flatten() {
            let code = r.get("code").and_then(|v| v.as_str()).unwrap_or("r_unknown_reason");
            let r_abs: Vec<&str> = r
                .get("absent")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .take(6)
                .collect();
            let w_list = if r_abs.is_empty() {
                used_fallback.join(sep)
            } else {
                r_abs.join(sep)
            };
            let msg = match (en, code) {
                (true, "r_no_words") => "the question has only function words, nothing to match".to_string(),
                (false, "r_no_words") => "问题里只有虚词，没有可匹配的内容".to_string(),
                (true, "r_identifier") => format!("no matching memory page contains the complete identifiers ({})", r.get("names").and_then(|v| v.as_str()).unwrap_or("")),
                (false, "r_identifier") => format!("匹配的记忆页没有完整标识符（{}）", r.get("names").and_then(|v| v.as_str()).unwrap_or("")),
                (true, "r_nothing") => format!("no page contains the question's words ({w_list})"),
                (false, "r_nothing") => format!("没有哪一页含有问题里的词（{w_list}）"),
                (true, "r_unknown") => format!("the question's central word never appears in the memory ({w_list}); the pages found only share side words"),
                (false, "r_unknown") => format!("问题的核心词在库里一次都没出现（{w_list}），找到的页只是沾了边角词"),
                (true, "r_off_vault") => format!("most of the question's real words ({}) appear nowhere in the memory, more than the best page matched ({}): it asks about something else", r.get("n").and_then(|v| v.as_i64()).unwrap_or(0), r.get("m").and_then(|v| v.as_i64()).unwrap_or(0)),
                (false, "r_off_vault") => format!("问题里的真词有 {} 个整库都没有，比最好的一页对上的（{} 个）还多：问的是库外的事", r.get("n").and_then(|v| v.as_i64()).unwrap_or(0), r.get("m").and_then(|v| v.as_i64()).unwrap_or(0)),
                (true, "r_no_strong") => "the best page matches none of the question's words that count as real words".to_string(),
                (false, "r_no_strong") => "最好的一页没有对上问题里任何一个算得上真词的词".to_string(),
                (true, "r_one_word") => format!("the best page matched only {} real word(s) and its score ({}) is under the bar for a one-word match ({})", r.get("n").and_then(|v| v.as_i64()).unwrap_or(1), r.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0), r.get("bar").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                (false, "r_one_word") => format!("最好的一页只对上 {} 个真词，得分（{}）也没达到单词命中的门槛（{}）", r.get("n").and_then(|v| v.as_i64()).unwrap_or(1), r.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0), r.get("bar").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                (true, "r_score") => format!("the best page's score ({}) is under the minimum ({})", r.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0), r.get("bar").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                (false, "r_score") => format!("最好的一页得分（{}）低于下限（{}）", r.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0), r.get("bar").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                (true, _) => "the check that refused could not be reproduced here; run `lmemory ask` for the raw receipt".to_string(),
                (false, _) => "拒答是哪一道检查拦的，这里没能复现；用 `lmemory ask` 看原始回执".to_string(),
            };
            push_li(&mut out, msg, 1, "");
        }
    } else if exp.get("clipped").and_then(|v| v.as_bool()) == Some(true) {
        push_li(
            &mut out,
            if en {
                "low (capped): every page found is a clipped web page, reference someone else wrote, not your own notes.".to_string()
            } else {
                "low（封顶）：找到的全是网页剪藏，是别人写的参考材料，不是你自己的笔记。".to_string()
            },
            0,
            "",
        );
    } else if exp.get("partial").and_then(|v| v.as_bool()) == Some(true) {
        push_li(
            &mut out,
            if en {
                "low: only one word of the question matched the top page, so it may be about something else.".to_string()
            } else {
                "low：问题里只有一个词对上了第一名，它可能说的是别的事。".to_string()
            },
            0,
            "",
        );
    } else if conf == "high" {
        push_li(
            &mut out,
            if en {
                format!("high: the top page scores at least 1.5× the second ({margin}×), it is a rule or topic page, and the question's words matched it well.")
            } else {
                format!("high：第一名得分至少是第二名的 1.5 倍（{margin} 倍），它是规则页或主题档案，问题的词对得上。")
            },
            0,
            "",
        );
    } else if conf == "medium" {
        let top_tier = pages_arr
            .first()
            .and_then(|p| p.get("tier"))
            .and_then(|v| v.as_str())
            .unwrap_or("other");
        if matches!(top_tier, "rule" | "topic") || margin < 1.5 {
            push_li(
                &mut out,
                if en {
                    format!("medium: the top page scores {margin}× the second, enough to prefer it, not enough for high (high needs 1.5× and a rule or topic page).")
                } else {
                    format!("medium：第一名是第二名的 {margin} 倍，够优先它，但不到 high（high 要 1.5 倍并且是规则页或主题档案）。")
                },
                0,
                "",
            );
        } else {
            let tl = tier_label(en, top_tier);
            push_li(
                &mut out,
                if en {
                    format!("medium: the top page leads clearly ({margin}×) but it is a {tl} rather than a rule or topic page, which high requires.")
                } else {
                    format!("medium：第一名明显领先（{margin} 倍），但它是{tl}，不是 high 要求的规则页或主题档案。")
                },
                0,
                "",
            );
        }
    } else {
        push_li(
            &mut out,
            if en {
                format!("low: the top two pages score close together ({margin}× apart): the question does not single one out.")
            } else {
                format!("low：前两名得分很接近（只差 {margin} 倍）：问题没有单点出哪一页。")
            },
            0,
            "",
        );
    }

    // 5. Assoc
    push_h(
        &mut out,
        if en {
            "5. Pages that came along a connection"
        } else {
            "五、沿联想带出来的页"
        },
    );
    let assoc_arr = exp.get("assoc").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if assoc_arr.is_empty() {
        push_li(
            &mut out,
            if en {
                "None. Either nothing is connected strongly enough, or the lookup was refused (a refusal stays a refusal).".to_string()
            } else {
                "没有。要么没有哪一页连得足够紧，要么这次查询被拒答了（拒答就是拒答，联想不会把没有变成有）。".to_string()
            },
            0,
            "",
        );
    } else {
        push_p(
            &mut out,
            if en {
                "These pages are connected to the pages above but the question did not name them; read one only if the pages above leave part of it open.".to_string()
            } else {
                "这些页和上面的页相连，但问题没有点到它们；只有上面的页没把问题答全时才值得读。".to_string()
            },
        );
        for a in &assoc_arr {
            let rel = a.get("rel").and_then(|v| v.as_str()).unwrap_or("");
            let title = a.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let tier = a.get("tier").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("other");
            let score = a.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
            push_li(
                &mut out,
                if en {
                    format!("{rel}: {title} (tier {tier}, association {score})")
                } else {
                    format!("{rel}：{title}（层级 {tier}，联想分 {score}）")
                },
                0,
                rel,
            );
            for v in a.get("via").and_then(|x| x.as_array()).into_iter().flatten() {
                let kind = v.get("kind").and_then(|x| x.as_str()).unwrap_or("");
                let from = v.get("from").and_then(|x| x.as_str()).unwrap_or("");
                let w_arr: Vec<&str> = v
                    .get("words")
                    .and_then(|x| x.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str())
                    .collect();
                let w_str = if w_arr.is_empty() {
                    String::new()
                } else if en {
                    format!(" ({})", w_arr.join(", "))
                } else {
                    format!("（{}）", w_arr.join("、"))
                };
                let via_line = match (en, kind) {
                    (true, "link") => format!("linked with {from}"),
                    (false, "link") => format!("和 {from} 互相链接"),
                    (true, "supersedes") => format!("replaces or is replaced by {from}"),
                    (false, "supersedes") => format!("取代或被取代，对方是 {from}"),
                    (true, "session") => format!("same session as {from}"),
                    (false, "session") => format!("和 {from} 同一次会话"),
                    (true, "day") => format!("same day as {from}"),
                    (false, "day") => format!("和 {from} 同一天"),
                    (true, "cocite") => format!("cited together with {from} in earlier lookups"),
                    (false, "cocite") => format!("以前的查询里和 {from} 一起被引用过"),
                    (true, "words") => format!("shares rare words with {from}{w_str}"),
                    (false, "words") => format!("和 {from} 共有少见的词{w_str}"),
                    _ => kind.to_string(),
                };
                push_li(&mut out, via_line, 1, from);
            }
        }
    }

    // 6. Conflict
    push_h(&mut out, if en { "6. Old and new" } else { "六、新旧冲突" });
    if let Some(c) = exp.get("conflict").and_then(|v| v.as_object()) {
        let newer = c.get("newer").and_then(|v| v.as_str()).unwrap_or("");
        let nd = c.get("newer_day").and_then(|v| v.as_str()).unwrap_or("");
        let older = c.get("older").and_then(|v| v.as_str()).unwrap_or("");
        let od = c.get("older_day").and_then(|v| v.as_str()).unwrap_or("");
        let sure = c.get("sure").and_then(|v| v.as_bool()).unwrap_or(false);
        push_li(
            &mut out,
            if sure {
                if en {
                    format!("{newer} ({nd}) changes what {older} ({od}) says. The newer page is listed first; answer from it and say it was changed.")
                } else {
                    format!("{newer}（{nd}）改了 {older}（{od}）说的事。较新的页排在前面，按它回答并说明改过。")
                }
            } else if en {
                format!("{newer} ({nd}) and {older} ({od}) are both about this and may disagree. They carry the same date, so which is newer cannot be told; the order was not changed. Read both.")
            } else {
                format!("{newer}（{nd}）和 {older}（{od}）都在说这件事，可能互相矛盾。两页日期相同，分不出谁新，顺序没动。两页都读。")
            },
            0,
            newer,
        );
    } else {
        push_li(
            &mut out,
            if en {
                "No two of the top pages look like the same thing said twice at different dates.".to_string()
            } else {
                "前几名里没有两页像是「同一件事在不同日期说了两次」。".to_string()
            },
            0,
            "",
        );
    }
    let dead_rels: Vec<&str> = pages_arr
        .iter()
        .filter(|pg| {
            pg.get("tier").and_then(|v| v.as_str()) == Some("dead")
                || matches!(
                    pg.get("status").and_then(|v| v.as_str()),
                    Some("superseded" | "retired")
                )
        })
        .filter_map(|pg| pg.get("rel").and_then(|v| v.as_str()))
        .collect();
    if !dead_rels.is_empty() {
        push_li(
            &mut out,
            if en {
                format!("Replaced pages among those shown: {}.", dead_rels.join(", "))
            } else {
                format!("显示的页里已被取代的：{}。", dead_rels.join(", "))
            },
            0,
            "",
        );
    }

    // 7. Experience cards
    push_h(&mut out, if en { "7. Experience cards" } else { "七、经验卡" });
    let cards_obj = exp.get("cards").cloned().unwrap_or_else(|| json!({}));
    if cards_obj.get("on").and_then(|v| v.as_bool()) != Some(true) {
        push_li(
            &mut out,
            if en {
                "Experience cards are switched off (LMEMORY_EXPERIENCE=0).".to_string()
            } else {
                "经验卡功能关着（LMEMORY_EXPERIENCE=0）。".to_string()
            },
            0,
            "",
        );
    } else {
        let total_c = cards_obj.get("total").and_then(|v| v.as_i64()).unwrap_or(0);
        if total_c == 0 {
            push_li(
                &mut out,
                if en {
                    "No experience cards in this memory.".to_string()
                } else {
                    "这个库里没有经验卡。".to_string()
                },
                0,
                "",
            );
        } else {
            let dmax = cards_obj.get("digest_max").and_then(|v| v.as_i64()).unwrap_or(30);
            push_li(
                &mut out,
                if en {
                    format!("Cards are not matched to a question: the agent is handed the whole digest ({total_c} card(s), at most {dmax}) when a session starts and judges the situation itself.")
                } else {
                    format!("经验卡不按问题匹配：会话开始时把整份摘要（{total_c} 张，最多 {dmax} 条）交给 agent，由它自己判断处境像不像。")
                },
                0,
                "",
            );
            let ov_arr = cards_obj.get("overlap").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let fp_arr = cards_obj.get("from_pages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let sep = if en { ", " } else { "、" };
            for c in &ov_arr {
                let cid = c.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let crel = c.get("rel").and_then(|v| v.as_str()).unwrap_or("");
                let lesson = c.get("lesson").and_then(|v| v.as_str()).unwrap_or("");
                let wds: Vec<&str> = c
                    .get("words")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .collect();
                push_li(
                    &mut out,
                    if en {
                        format!("Cards whose situation shares words with this question (a hint, not a rule): 〔{cid}〕 {lesson} (shares: {})", wds.join(sep))
                    } else {
                        format!("处境和这个问题共有词的卡（提示，不是规则）：〔{cid}〕{lesson}（共有：{}）", wds.join(sep))
                    },
                    1,
                    crel,
                );
            }
            for c in &fp_arr {
                let cid = c.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let crel = c.get("rel").and_then(|v| v.as_str()).unwrap_or("");
                let lesson = c.get("lesson").and_then(|v| v.as_str()).unwrap_or("");
                let pg = c.get("page").and_then(|v| v.as_str()).unwrap_or("");
                push_li(
                    &mut out,
                    if en {
                        format!("Cards taken from a page shown above: 〔{cid}〕 {lesson} ← {pg}")
                    } else {
                        format!("出处是上面某一页的卡：〔{cid}〕 {lesson} ← {pg}")
                    },
                    1,
                    crel,
                );
            }
            if ov_arr.is_empty() && fp_arr.is_empty() {
                push_li(
                    &mut out,
                    if en {
                        "No card's situation reads like this question.".to_string()
                    } else {
                        "没有哪张卡的处境读起来像这个问题。".to_string()
                    },
                    1,
                    "",
                );
            }
        }
    }

    // 8. Mention / Standing Index
    if let Some(mn) = exp.get("mention").and_then(|v| v.as_object()) {
        push_h(
            &mut out,
            if en {
                "8. Brought by the prompt hook, or fetched from the index"
            } else {
                "八、是钩子递的，还是宿主看了索引自己取的"
            },
        );
        let hook_on = mn.get("hook_on").and_then(|v| v.as_bool()).unwrap_or(false);
        let hook_arr = mn.get("hook").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let route_desc = |r: &str| -> &'static str {
            match (en, r) {
                (true, "alias") => "a name in the alias table",
                (true, "trigger") => "a trigger word",
                (true, _) => "recall with a wide lead",
                (false, "alias") => "别名表里的名字",
                (false, "trigger") => "触发词",
                (false, _) => "领先很多的召回",
            }
        };
        if !hook_on {
            push_li(
                &mut out,
                if en {
                    "The prompt hook is off (LMEMORY_RECALL_PROMPT=0), so nothing is brought with a message.".to_string()
                } else {
                    "提问钩子关着（LMEMORY_RECALL_PROMPT=0），消息不会带上任何一页。".to_string()
                },
                0,
                "",
            );
        } else if !hook_arr.is_empty() {
            for x in &hook_arr {
                let rel = x.get("rel").and_then(|v| v.as_str()).unwrap_or("");
                let rt = route_desc(x.get("route").and_then(|v| v.as_str()).unwrap_or(""));
                let wd = x.get("word").and_then(|v| v.as_str()).unwrap_or("");
                push_li(
                    &mut out,
                    if en {
                        format!("Said in a message, this sentence makes the prompt hook bring {rel} itself ({rt}: “{wd}”): the agent gets it with the message and need not fetch it.")
                    } else {
                        format!("这句话要是出现在用户的消息里，提问钩子会自己把 {rel} 递过去（{rt}：「{wd}」）：agent 随消息就拿到了，不用自己取。")
                    },
                    0,
                    rel,
                );
            }
        } else {
            push_li(
                &mut out,
                if en {
                    "Said in a message, this sentence makes the prompt hook bring nothing.".to_string()
                } else {
                    "这句话出现在用户的消息里，提问钩子什么都不会递。".to_string()
                },
                0,
                "",
            );
        }

        if mn.get("index_on").and_then(|v| v.as_bool()) != Some(true) {
            push_li(
                &mut out,
                if en {
                    "The session-start index is off (LMEMORY_RECALL_INDEX=0).".to_string()
                } else {
                    "会话开始的索引关着（LMEMORY_RECALL_INDEX=0）。".to_string()
                },
                0,
                "",
            );
        } else {
            let brought: HashSet<&str> = hook_arr
                .iter()
                .filter_map(|x| x.get("rel").and_then(|v| v.as_str()))
                .collect();
            for pg in mn.get("pages").and_then(|v| v.as_array()).into_iter().flatten() {
                let rel = pg.get("rel").and_then(|v| v.as_str()).unwrap_or("");
                let indexed = pg.get("indexed").and_then(|v| v.as_bool()).unwrap_or(false);
                let name = pg.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let line = if indexed && brought.contains(rel) {
                    if en {
                        format!("{rel} is also in the session-start index (topic “{name}”), but for this sentence the hook brings it first.")
                    } else {
                        format!("{rel} 也在会话开始的索引里（主题「{name}」），但这句话钩子会先递过去。")
                    }
                } else if indexed {
                    if en {
                        format!("{rel} is in the session-start index (topic “{name}”): an agent that used it without the hook bringing it fetched it itself after reading the index.")
                    } else {
                        format!("{rel} 在会话开始的下意识索引里（主题「{name}」）：钩子没递而 agent 用上了它，就是 agent 看了索引自己取的。")
                    }
                } else if en {
                    format!("{rel} is not in the session-start index: unless the hook brings it, an agent finds it only by asking.")
                } else {
                    format!("{rel} 不在会话开始的索引里：钩子不递的话，agent 只有自己去问才找得到。")
                };
                push_li(&mut out, line, 0, rel);
            }
        }

        for r in mn.get("history").and_then(|v| v.as_array()).into_iter().flatten() {
            let ts = r.get("ts").and_then(|v| v.as_str()).unwrap_or("");
            let ag = r.get("agent").and_then(|v| v.as_str()).unwrap_or("");
            let rt = route_desc(r.get("route").and_then(|v| v.as_str()).unwrap_or(""));
            let wd = r.get("word").and_then(|v| v.as_str()).unwrap_or("");
            let rel = r.get("rel").and_then(|v| v.as_str()).unwrap_or("");
            push_li(
                &mut out,
                if en {
                    format!("The hook brought it before: {ts}, {ag}, {rt} “{wd}”.")
                } else {
                    format!("钩子以前递过它：{ts}，{ag}，{rt}「{wd}」。")
                },
                1,
                rel,
            );
        }
    }

    out
}

pub fn pages_in_why(exp: &Value) -> Vec<String> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let add = |found: &mut BTreeSet<String>, v: Option<&Value>| {
        if let Some(s) = v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
            found.insert(s.to_string());
        }
    };
    if let Some(lock) = exp.get("lock") {
        add(&mut found, lock.get("page"));
        add(&mut found, lock.get("lp"));
        add(&mut found, lock.get("rp"));
    }
    for pg in exp.get("pages").and_then(|v| v.as_array()).into_iter().flatten() {
        add(&mut found, pg.get("rel"));
        for r in pg.get("replaced_by").and_then(|v| v.as_array()).into_iter().flatten() {
            add(&mut found, Some(r));
        }
        for r in pg.get("replaces").and_then(|v| v.as_array()).into_iter().flatten() {
            add(&mut found, Some(r));
        }
    }
    for k in exp.get("kb").and_then(|v| v.as_array()).into_iter().flatten() {
        add(&mut found, k.get("rel"));
    }
    for a in exp.get("assoc").and_then(|v| v.as_array()).into_iter().flatten() {
        add(&mut found, a.get("rel"));
        for v in a.get("via").and_then(|x| x.as_array()).into_iter().flatten() {
            add(&mut found, v.get("from"));
        }
    }
    if let Some(c) = exp.get("conflict") {
        add(&mut found, c.get("newer"));
        add(&mut found, c.get("older"));
    }
    if let Some(cd) = exp.get("cards") {
        for x in cd.get("overlap").and_then(|v| v.as_array()).into_iter().flatten() {
            add(&mut found, x.get("rel"));
        }
        for x in cd.get("from_pages").and_then(|v| v.as_array()).into_iter().flatten() {
            add(&mut found, x.get("rel"));
            add(&mut found, x.get("page"));
        }
    }
    let mut vec: Vec<String> = found.into_iter().collect();
    vec.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    vec
}

pub fn render_why_text(exp: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    for b in why_blocks(exp) {
        let t = b.get("t").and_then(|v| v.as_str()).unwrap_or("p");
        let x = b.get("x").and_then(|v| v.as_str()).unwrap_or("");
        if t == "h" {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(x.to_string());
            lines.push(String::new());
        } else if t == "p" {
            lines.push(x.to_string());
        } else {
            let lvl = b.get("lvl").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            lines.push(format!("{}- {}", "  ".repeat(lvl), x));
        }
    }
    format!("{}\n", lines.join("\n").trim())
}

pub fn cli_why(
    vault_opt: Option<&Path>,
    question: &str,
    lang_opt: Option<&str>,
    as_json: bool,
) -> i32 {
    env::set_var("LMEMORY_NO_QUERY_LOG", "1");
    let Some(v) = vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT to your memory folder, or pass --vault");
        return 2;
    };
    if !v.is_dir() {
        eprintln!("memory folder not found: {}", v.display());
        return 1;
    }
    let exp = explain_json(&v, question, lang_opt);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&exp).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        print!("{}", render_why_text(&exp));
    }
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*CARD_FIELD_RE, &*CARD_SPLIT_RE] {
        let _ = re.as_str();
    }
}
