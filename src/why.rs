use crate::canonical;
use crate::config::{vault_path, vault_settings, vault_state_dir};
use crate::index;
use crate::markdown::{first_heading, in_force, split_frontmatter, DEAD_STATUSES};
use crate::recall::{self, DEFAULT_LIMIT, DIRECT_FIRST};
use crate::redact::redact;
use crate::tokenize::{analyze_query, compact_norm, tokens};
use crate::zones;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};

fn page_title_of(vault: &Path, rel: &str) -> String {
    if let Ok(raw) = fs::read_to_string(vault.join(rel)) {
        let (meta, body) = split_frontmatter(&raw);
        if let Some(t) = meta.get("title").filter(|s| !s.trim().is_empty()) { return t.clone(); }
        let h = first_heading(body);
        if !h.is_empty() { return h; }
    }
    Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or(rel).to_string()
}

fn explain_lock(vault: &Path, q: &str, ctx: Option<&recall::RecallProjectCtx>) -> Value {
    let (_, mp_exists) = canonical::map_path_for(vault);
    if q.is_empty() || !mp_exists { return json!({ "state": "none", "near": [] }); }
    let rows = crate::route::scoped_aliases(vault, q, ctx);
    if rows.is_empty() { return json!({ "state": "none", "near": [] }); }
    match canonical::try_lock(vault, q, &rows) {
        Ok(Some(hit)) if !vault.join(&hit.rel).is_file() => json!({ "state": "gone", "alias": hit.alias, "page": hit.rel, "near": [] }),
        Ok(Some(hit)) => json!({ "state": "locked", "id": hit.id, "alias": hit.alias, "kind": hit.kind, "page": hit.rel, "how": hit.anchor, "near": [] }),
        Err(tie) => json!({ "state": "tie", "left": tie.left_alias, "lp": tie.left_rel, "right": tie.right_alias, "rp": tie.right_rel, "near": [] }),
        Ok(None) => {
            let today = crate::ops::effective_today().to_string();
            for row in &rows {
                let p = vault.join(&row.rel);
                let st = if !p.is_file() { Some("gone") } else if fs::read_to_string(&p).ok().is_some_and(|t| !in_force(&split_frontmatter(&t).0, &today)) { Some("dead") } else { None };
                if let Some(state) = st {
                    if let Some(a) = row.aliases.iter().find(|a| canonical::alias_score(q, a) >= canonical::LOCK_BAND) {
                        return json!({ "state": state, "alias": a, "page": row.rel, "near": [] });
                    }
                }
            }
            let near: Vec<Value> = canonical::suggestions(vault, q, &rows, 3).into_iter().filter(|s| s.score >= 60)
                .map(|s| json!({ "alias": s.alias, "page": s.rel, "score": s.score })).collect();
            json!({ "state": "none", "near": near })
        }
    }
}

fn query_term_df(con: &Connection, words: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    if let Ok(mut stmt) = con.prepare("SELECT df FROM term_stats WHERE term = ?1") {
        for w in words { map.insert(w.clone(), stmt.query_row(params![w], |r| r.get(0)).unwrap_or(0)); }
    }
    map
}

fn page_facts(con: &Connection, vault: &Path, rel: &str, qtok: &[String], qname: &str, score: f64, top_score: f64) -> Value {
    let Ok((rid, tier, status, name_norm, how)) = con.query_row(
        "SELECT f.rid, d.tier, d.status, d.name_norm, d.how FROM files f JOIN docs_meta d ON d.rid = f.rid WHERE f.rel = ?1",
        params![rel], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
    ) else {
        return json!({ "rel": rel, "score": score, "title": page_title_of(vault, rel), "tier": "", "status": "", "how": "", "matched": [], "boosts": [], "base": Value::Null, "explained": false, "ratio": 100 });
    };
    let mut matched = Vec::new();
    let mut title_hits = 0usize;
    if let Ok((ft, ftr, fb)) = con.query_row("SELECT title, triggers, body FROM docs_fts WHERE rowid = ?1", params![rid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
        let (st, strg, sb): (HashSet<&str>, HashSet<&str>, HashSet<&str>) = (ft.split_whitespace().collect(), ftr.split_whitespace().collect(), fb.split_whitespace().collect());
        for w in qtok {
            let mut wh = Vec::new();
            if st.contains(w.as_str()) { wh.push("title"); title_hits += 1; }
            if strg.contains(w.as_str()) { wh.push("trigger"); }
            if sb.contains(w.as_str()) { wh.push("body"); }
            if !wh.is_empty() { matched.push(json!({ "word": w, "where": wh })); }
        }
    }
    let tier_f = match tier.as_str() { "rule" => 1.42, "topic" => if title_hits > 0 { 1.55 } else { 1.20 }, "project" => 1.18, "dead" => 0.06, _ => 1.0 };
    let mut boosts = vec![json!({ "code": "tier", "tier": tier, "f": tier_f })];
    if qname.chars().count() >= 2 && name_norm.contains(qname) { boosts.push(json!({ "code": "title", "f": 1.75 })); }
    let ratio = if top_score > 0.0 { ((100.0 * score) / top_score).round() as i64 } else { 100 };
    json!({ "rel": rel, "score": score, "title": page_title_of(vault, rel), "tier": tier, "status": status, "how": how, "matched": matched, "boosts": boosts, "base": score, "explained": true, "ratio": ratio })
}

fn explain_cards(vault: &Path, q: &str, res: &recall::RecallResult) -> Value {
    let on = crate::config::env_flag_on("LMEMORY_CARDS", true);
    let cards = index::load_answer_cards_map(vault);
    let total: usize = cards.values().map(Vec::len).sum();
    let qtoks: BTreeSet<String> = tokens(q).into_iter().collect();
    let today = crate::ops::effective_today().to_string();
    let mut from_pages = Vec::new();
    // Explain only the card actually selected by recall, after rechecking its current source.
    for hit in &res.hits {
        let Some(a) = hit.generated_answer.as_deref() else { continue; };
        let Some(candidates) = cards.get(&hit.rel) else { continue; };
        let Ok(text) = fs::read_to_string(vault.join(&hit.rel)) else { continue; };
        let meta = split_frontmatter(&text).0;
        if hit.tier == "dead" || !in_force(&meta, &today)
            || crate::redact::is_secret_page(&zones::canon(vault, &hit.rel), &meta) { continue; }
        let hashes = index::page_card_hashes(text.as_bytes());
        let Some(card) = candidates.iter().find(|c| hashes.contains(&c.sha) && redact(&c.a) == a) else { continue; };
        let ctoks: BTreeSet<String> = tokens(&format!("{} {} {}", card.q, card.alts.join(" "), a)).into_iter().collect();
        let overlap: Vec<_> = qtoks.intersection(&ctoks).collect();
        from_pages.push(json!({ "rel": hit.rel, "answer": a, "overlap": overlap, "status": "hit" }));
    }
    json!({ "on": on, "total": total, "digest_max": 30, "overlap": [], "from_pages": from_pages, "hot_days": 30 })
}

// Inspect the entire log for damage while keeping only the newest records in memory.
pub(crate) fn read_recalled(vault: &Path, limit: usize) -> io::Result<(Vec<Value>, usize, usize)> {
    let file = match fs::File::open(vault_state_dir(vault).join("recalled.jsonl")) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0, 0)),
        Err(e) => return Err(e),
    };
    fs2::FileExt::lock_shared(&file)?;
    let mut rows = BTreeMap::new();
    let (mut total, mut invalid) = (0, 0);
    for line in io::BufReader::new(file).split(b'\n') {
        let row = serde_json::from_slice::<Value>(&line?).ok();
        let Some(d) = row.filter(|r| r["page"].as_str().is_some_and(|p| !p.trim().is_empty())) else {
            invalid += 1;
            continue;
        };
        total += 1;
        rows.insert((d["ts"].as_str().unwrap_or("").to_owned(), total), d);
        if rows.len() > limit { rows.pop_first(); }
    }
    Ok((rows.into_values().rev().collect(), total, invalid))
}

fn explain_mention(vault: &Path, q: &str, top_rels: &[String], include_history: bool) -> Value {
    let settings = vault_settings(vault);
    let hook_on = env::var("LMEMORY_RECALL_PROMPT").ok().as_deref() != Some("0") && settings.get("recollection").map(String::as_str) != Some("off");
    let index_on = env::var("LMEMORY_RECALL_INDEX").ok().as_deref() != Some("0");
    let mut pages_json = Vec::new();
    if let Some(rel) = top_rels.first() {
        let p = vault.join(rel);
        if let Ok(txt) = fs::read_to_string(&p) {
            let (meta, _) = split_frontmatter(&txt);
            let st = meta.get("status").cloned().unwrap_or_default();
            if !DEAD_STATUSES.contains(&st.to_lowercase().as_str()) {
                let qset: HashSet<String> = tokens(q).into_iter().collect();
                let mut words = Vec::new();
                for t in tokens(&txt) {
                    if qset.contains(&t) && !words.contains(&t) { words.push(t); }
                    if words.len() >= 6 { break; }
                }
                if !words.is_empty() {
                    pages_json.push(json!({ "rel": rel, "title": page_title_of(vault, rel), "kind": "topic", "words": words }));
                }
            }
        }
    }
    let mut mention = json!({ "hook_on": hook_on, "index_on": index_on, "hook": [], "pages": pages_json, "history": [] });
    if include_history {
        match read_recalled(vault, 5) {
            Ok((rows, _, invalid)) => {
                mention["history"] = json!(rows);
                mention["invalid_rows"] = json!(invalid);
            }
            Err(e) => mention["history_error"] = json!(e.to_string()),
        }
    }
    mention
}

// Counts of lexical matches excluded by policy, not a list of private pages.
fn exclusions(vault: &Path, con: &Connection, words: &[String], ctx: Option<&recall::RecallProjectCtx>) -> Value {
    let mut counts = json!({
        "experience_directory": 0,
        "skill_directory": 0,
        "project_scope": 0,
        "project_context_unknown": 0,
        "inactive_status": 0,
        "validity_window": 0,
        "access_policy": 0,
    });
    let Some(q) = recall::fts_or_query(words) else { return counts; };
    let Ok(mut st) = con.prepare(
        "SELECT d.canon_rel,d.doc_type,d.scope,d.project,d.project_root,d.status,COALESCE(i.valid_from,''),COALESCE(i.invalid_at,'')
         FROM docs_fts JOIN docs_meta d ON d.rid=docs_fts.rowid LEFT JOIN doc_inputs i ON i.rel=d.rel WHERE docs_fts MATCH ?1"
    ) else { return Value::Null; };
    let Ok(rows) = st.query_map([q], |r| Ok((
        r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,String>(2)?, r.get::<_,String>(3)?,
        r.get::<_,String>(4)?, r.get::<_,String>(5)?, r.get::<_,String>(6)?, r.get::<_,String>(7)?,
    ))) else { return Value::Null; };
    let today = crate::ops::effective_today().to_string();
    for (rel, kind, scope, project, root, status, vfrom, vuntil) in rows.flatten() {
        let reason = if crate::redact::redact_enabled() && fs::read_to_string(zones::path(vault, &rel))
            .is_ok_and(|raw| crate::redact::is_secret_page(&rel, &split_frontmatter(&raw).0)) { "access_policy" }
            else if rel.starts_with("02 经验与方法/经验卡/") { "experience_directory" }
            else if rel.starts_with("02 经验与方法/技能/") { "skill_directory" }
            else if kind == "guardrail" && (status != "active" || !crate::markdown::in_valid_window(&vfrom, &vuntil, &today)
                || fs::read_to_string(zones::path(vault, &rel)).is_ok_and(|raw| !in_force(&split_frontmatter(&raw).0, &today))) { "inactive_status" }
            else if kind == "guardrail" && scope != "global" && ctx.is_none() { "project_context_unknown" }
            else if kind == "guardrail" && scope != "global" && ctx.is_some_and(|c| !c.matches_rule(&project, &root)) { "project_scope" }
            else if kind != "guardrail" && !crate::markdown::in_valid_window(&vfrom, &vuntil, &today) { "validity_window" }
            else { continue };
        counts[reason] = json!(counts[reason].as_u64().unwrap_or(0) + 1);
    }
    counts
}

pub fn explain_json(vault: &Path, question: &str, lang_opt: Option<&str>) -> Value {
    explain_project(vault, question, lang_opt, None)
}

fn explain_project(vault: &Path, question: &str, lang_opt: Option<&str>, ctx: Option<&recall::RecallProjectCtx>) -> Value {
    let q = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let vlang = zones::lang(vault);
    let lang = match lang_opt { Some("en") => "en", Some("zh") => "zh", _ => vlang.as_str() };
    let lock = explain_lock(vault, &q, ctx);
    let Ok(mut con) = index::preview_snapshot(vault) else {
        return json!({
            "question": q, "lang": lang, "vault_lang": vlang, "vault": vault.to_string_lossy(),
            "lock": lock, "confidence": "none", "margin": 0.0, "partial": false, "clipped": false,
            "words": { "raw": [], "used": [], "absent": [] }, "pages": [], "assoc": [], "conflict": Value::Null,
            "kb": [], "kb_only": false, "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST },
            "refusal": [{ "code": "r_index_unavailable" }], "cards": { "on": false, "total": 0, "digest_max": 30, "overlap": [], "from_pages": [], "hot_days": 30 },
            "mention": { "hook_on": false, "index_on": false, "hook": [], "pages": [], "history": [] }, "verdict": "none"
        });
    };
    let mut res = if q.is_empty() {
        recall::RecallResult { confidence: "none".into(), ..Default::default() }
    } else {
        recall::recall_with_models(vault, &mut con, &q, "", (DEFAULT_LIMIT, DIRECT_FIRST), 1, false, true, ctx, false)
    };
    let supplemental = res.present_rule_supplement();
    res.assoc.retain(|a| !crate::route::hit_belongs_to_other_project(vault, &a.rel, &q, ctx, true));
    let qa = analyze_query(&q);
    let raw_words = if q.is_empty() { Vec::new() } else { qa.raw_tokens.clone() };
    let df = query_term_df(&con, &raw_words);
    let used_words = if res.query_tokens.is_empty() { raw_words.clone() } else { res.query_tokens.clone() };
    let absent_words: Vec<String> = raw_words.iter().filter(|w| *df.get(*w).unwrap_or(&0) == 0).cloned().collect();
    let qname = compact_norm(&q);
    let top_score = res.hits.iter().map(|h| h.score).fold(0.0_f64, f64::max);
    let pages: Vec<Value> = res.hits.iter().enumerate().map(|(idx, h)| {
        let mut info = page_facts(&con, vault, &h.rel, &res.query_tokens, &qname, h.score, top_score);
        let (replaces, replaced_by) = res.relations.verified_sides(&con, vault, &h.rel);
        let reordered = res.conflict.as_ref().is_some_and(|c| c.reorder && h.rel == c.newer && idx == 0);
        if let Some(obj) = info.as_object_mut() {
            obj.insert("how".into(), json!(h.how));
            obj.insert("n".into(), json!(idx + 1));
            obj.insert("conflict".into(), json!(h.conflict.clone().unwrap_or_default()));
            obj.insert("replaces".into(), json!(replaces));
            obj.insert("replaced_by".into(), json!(replaced_by));
            obj.insert("reordered".into(), json!(reordered));
            if let Some(ref bd) = h.score_breakdown {
                obj.insert("score_breakdown".into(), json!(bd));
            }
        }
        info
    }).collect();
    let assoc_json: Vec<Value> = res.assoc.iter().enumerate().map(|(idx, a)| {
        json!({ "n": idx + 1, "rel": a.rel, "tier": a.tier, "status": a.status, "how": a.how, "score": a.score, "title": page_title_of(vault, &a.rel), "via": a.via })
    }).collect();
    let kb_only = (res.confidence == "none" || res.hits.is_empty()) && !res.kb.is_empty();
    let refusal = if res.confidence == "none" {
        let legacy_code = if !res.missing_identifiers.is_empty() { "r_identifier" }
            else if raw_words.is_empty() { "r_no_words" }
            else { "r_nothing" };
        if !res.refusal_reasons.is_empty() {
            res.refusal_reasons.iter().map(|rr| {
                let mut item = json!({ "code": legacy_code, "gate_code": rr.gate_code });
                if !rr.detail.is_null() { item["detail"] = rr.detail.clone(); }
                if legacy_code == "r_identifier" { item["names"] = json!(res.missing_identifiers.join(", ")); }
                else if legacy_code == "r_nothing" { item["absent"] = json!(absent_words); }
                item
            }).collect()
        } else if !res.missing_identifiers.is_empty() {
            vec![json!({ "code": "r_identifier", "gate_code": "missing_identifiers", "names": res.missing_identifiers.join(", ") })]
        } else if raw_words.is_empty() {
            vec![json!({ "code": "r_no_words", "gate_code": "empty_query" })]
        } else {
            vec![json!({ "code": "r_nothing", "gate_code": "no_candidates", "absent": absent_words })]
        }
    } else { Vec::new() };
    let shown_rels: Vec<String> = res.hits.iter().map(|h| h.rel.clone()).collect();
    let verdict = if lock.get("state").and_then(Value::as_str) == Some("locked") { "locked" }
        else if res.confidence == "none" { "none" }
        else if res.partial || res.conflict.as_ref().is_some_and(|c| !c.sure) { "partial" } else { "answer" };
    json!({
        "question": q, "lang": lang, "vault_lang": vlang, "vault": vault.to_string_lossy(),
        "lock": lock, "confidence": res.confidence, "margin": res.margin, "partial": res.partial, "clipped": res.clipped,
        "words": { "raw": raw_words, "used": used_words, "absent": absent_words },
        "pages": pages, "assoc": assoc_json, "conflict": res.conflict, "kb": res.kb, "kb_only": kb_only,
        "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST, "supplemental_rule": supplemental }, "refusal": refusal,
        "excluded": exclusions(vault, &con, &raw_words, ctx),
        "project_rules": res.rule_trace.explain(&res.hits, verdict == "locked", crate::config::strict_mode(vault)),
        "cards": explain_cards(vault, &q, &res),
        "mention": explain_mention(vault, &q, &shown_rels.iter().take(1).cloned().collect::<Vec<_>>(), ctx.is_none()),
        "verdict": verdict
    })
}

pub fn why_blocks(exp: &Value) -> Vec<Value> {
    let en = exp.get("lang").and_then(Value::as_str) != Some("zh");
    let mut out = Vec::new();
    let h = |out: &mut Vec<Value>, s: &str| out.push(json!({ "t": "h", "x": s }));
    let p = |out: &mut Vec<Value>, s: String| out.push(json!({ "t": "p", "x": s }));
    let li = |out: &mut Vec<Value>, s: String, lvl: usize, page: &str| out.push(json!({ "t": "li", "x": s, "lvl": lvl, "page": page }));
    let q = exp.get("question").and_then(Value::as_str).unwrap_or("");
    let verdict = exp.get("verdict").and_then(Value::as_str).unwrap_or("none");
    let conf = exp.get("confidence").and_then(Value::as_str).unwrap_or("none");
    let margin = exp.get("margin").and_then(Value::as_f64).unwrap_or(0.0);

    h(&mut out, if en { "Question" } else { "问题" });
    p(&mut out, if q.is_empty() { "(empty)".into() } else { q.into() });
    p(&mut out, match (en, verdict) {
        (true, "locked") => "Answered by alias lock.".into(),
        (false, "locked") => "别名锁直接命中。".into(),
        (true, "none") => "Memory does not know this (refused cleanly).".into(),
        (false, "none") => "库里没有足够证据（诚实拒答）。".into(),
        (true, _) => format!("Ranked hybrid recall matched (confidence: {conf}, margin: {margin})."),
        (false, _) => format!("混合召回命中（置信度：{conf}，分差比：{margin}）。"),
    });

    h(&mut out, if en { "1. Alias lock" } else { "一、别名锁" });
    if let Some(counts) = exp.get("excluded") {
        let label = if en { "Excluded lexical matches (counts only)" } else { "字面命中但排除（经验卡、技能、项目范围、未生效规则、访问限制；仅计数）" };
        p(&mut out, format!("{label}: {counts}"));
    }
    let lock = exp.get("lock").cloned().unwrap_or_else(|| json!({}));
    let lstate = lock.get("state").and_then(Value::as_str).unwrap_or("none");
    p(&mut out, if lstate == "locked" {
        format!("{} -> {}", lock.get("alias").and_then(Value::as_str).unwrap_or(""), lock.get("page").and_then(Value::as_str).unwrap_or(""))
    } else if en { format!("Alias lock state: {lstate}") } else { format!("别名锁状态：{lstate}") });

    h(&mut out, if en { "2. Query tokens" } else { "二、检索词" });
    let used: Vec<&str> = exp["words"]["used"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let absent: Vec<&str> = exp["words"]["absent"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    p(&mut out, if en { format!("used: {} | absent: {}", used.join(", "), absent.join(", ")) } else { format!("检索词：{} | 库外未见词：{}", used.join("、"), absent.join("、")) });

    h(&mut out, if en { "3. Candidate pages" } else { "三、候选页排序" });
    if let Some(pages) = exp.get("pages").and_then(Value::as_array) {
        if pages.is_empty() { p(&mut out, if en { "No candidate pages.".into() } else { "无候选页面。".into() }); }
        for pg in pages {
            let rel = pg["rel"].as_str().unwrap_or("");
            let sc = pg["score"].as_f64().unwrap_or(0.0);
            let tier = pg["tier"].as_str().unwrap_or("");
            let mut extras = Vec::new();
            if let Some(bd) = pg.get("score_breakdown").and_then(Value::as_object) {
                if let Some(v) = bd.get("sem_cos").and_then(Value::as_f64).filter(|v| *v > 0.0) { extras.push(format!("sem={v:.3}")); }
                if let Some(v) = bd.get("turn_score").and_then(Value::as_f64).filter(|v| *v > 0.0) { extras.push(format!("turn={v:.1}")); }
                if let Some(v) = bd.get("rerank_delta").and_then(Value::as_f64).filter(|v| v.abs() > 0.01) { extras.push(format!("rerank={v:+.1}")); }
                if bd.get("stale_revalidated").and_then(Value::as_bool) == Some(true) { extras.push("stale_revalidated".into()); }
            }
            let detail = if extras.is_empty() { format!("tier={tier}, score={sc}") } else { format!("tier={tier}, score={sc}, {}", extras.join(", ")) };
            li(&mut out, format!("{rel} ({detail})"), 0, rel);
        }
    }

    h(&mut out, if en { "4. Confidence & refusal gate" } else { "四、置信度与拒答门控" });
    let ref_codes: Vec<String> = exp["refusal"].as_array().map(|a| a.iter().filter_map(|r| {
        let c = r["code"].as_str()?;
        Some(match r.get("gate_code").and_then(Value::as_str) {
            Some(gc) => format!("{c} ({gc})"),
            None => c.to_string(),
        })
    }).collect()).unwrap_or_default();
    p(&mut out, if ref_codes.is_empty() { format!("confidence={conf}, margin={margin}") } else { format!("refusal={}", ref_codes.join(", ")) });

    h(&mut out, if en { "5. Associations" } else { "五、顺藤摸瓜关联" });
    let assoc = exp["assoc"].as_array().cloned().unwrap_or_default();
    if assoc.is_empty() { p(&mut out, if en { "None.".into() } else { "无关联补页。".into() }); }
    for a in &assoc {
        let rel = a["rel"].as_str().unwrap_or("");
        li(&mut out, format!("{rel} (assoc={})", a["score"].as_f64().unwrap_or(0.0)), 0, rel);
    }

    h(&mut out, if en { "6. Conflicts & supersession" } else { "六、新旧冲突与取代" });
    if let Some(cf) = exp.get("conflict").filter(|v| !v.is_null()) {
        let relation = match (cf["sure"].as_bool() == Some(true), en) {
            (true,true) => "explicitly replaces", (true,false) => "明确取代",
            (false,true) => "needs verification against", (false,false) => "与下列记录互斥，待核实",
        };
        p(&mut out, format!("{} ({}) {relation} {} ({})", cf["newer"].as_str().unwrap_or(""), cf["newer_day"].as_str().unwrap_or(""), cf["older"].as_str().unwrap_or(""), cf["older_day"].as_str().unwrap_or("")));
    } else { p(&mut out, if en { "No top conflict.".into() } else { "无新旧冲突。".into() }); }

    h(&mut out, if en { "7. Knowledge base" } else { "七、参考资料库" });
    let kb = exp["kb"].as_array().cloned().unwrap_or_default();
    if kb.is_empty() { p(&mut out, if en { "No KB hits.".into() } else { "未命中参考资料。".into() }); }
    for k in &kb {
        let rel = k["rel"].as_str().unwrap_or("");
        li(&mut out, format!("{rel} (kb={})", k["kb"].as_str().unwrap_or("")), 0, rel);
    }

    h(&mut out, if en { "8. Subconscious & answer cards" } else { "八、下意识触发与问答卡" });
    let card_hits = exp["cards"]["from_pages"].as_array().map_or(0, Vec::len);
    let m_hits = exp["mention"]["pages"].as_array().map_or(0, Vec::len);
    p(&mut out, if en { format!("card_hits={card_hits}, topic_mentions={m_hits}") } else { format!("命中问答卡 {card_hits} 条，主题提醒 {m_hits} 条") });
    out
}

pub fn pages_in_why(exp: &Value) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut add = |s: &str| { if !s.is_empty() && seen.insert(s.to_string()) { out.push(s.to_string()); } };
    if let Some(p) = exp.pointer("/lock/page").and_then(Value::as_str) { add(p); }
    for arr_k in ["pages", "assoc", "kb"] {
        if let Some(arr) = exp.get(arr_k).and_then(Value::as_array) {
            for item in arr { if let Some(r) = item.get("rel").and_then(Value::as_str) { add(r); } }
        }
    }
    out
}

pub fn render_why_text(exp: &Value) -> String {
    let mut lines = Vec::new();
    for b in why_blocks(exp) {
        let t = b["t"].as_str().unwrap_or("p");
        let x = b["x"].as_str().unwrap_or("");
        if t == "h" { if !lines.is_empty() { lines.push(String::new()); } lines.push(format!("## {x}")); }
        else if t == "li" { lines.push(format!("- {x}")); }
        else { lines.push(x.to_string()); }
    }
    lines.join("\n")
}

pub fn cli_why(vault_opt: Option<&Path>, question: &str, lang_opt: Option<&str>, as_json: bool, project: &str) -> i32 {
    let Some(v) = vault_opt.map(PathBuf::from).or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault"); return 2;
    };
    if !v.is_dir() { eprintln!("memory folder does not exist: {}", v.display()); return 1; }
    let ctx = recall::RecallProjectCtx::local(project);
    let mut exp = explain_project(&v, question, lang_opt, ctx.as_ref());
    if as_json && exp.is_object() && (crate::assist::enabled_for(&v,ctx.as_ref().map_or("",|c|&c.project_root)) || crate::assist::observing()) {
        let blocked = exp["verdict"] == "locked" || exp["conflict"]["sure"] == false;
        if blocked {
            exp["assist"]=json!({"reason":"restricted","selected":[]});
        } else {
            let receipt=exp["pages"].to_string();
            exp["assist"]=crate::assist::preview(&v,ctx.as_ref(),question,&receipt).info;
            exp["assist"]["basis"]=json!("lexical_preview");
        }
    }
    println!("{}", if as_json { serde_json::to_string_pretty(&exp).unwrap_or_default() } else { render_why_text(&exp) });
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reg41_why_propagates_gate_code_score_breakdown_effective_today_and_exclusions() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-reg41-why-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(43)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/SecretProj")).unwrap();
        fs::create_dir_all(vault.join("01 项目")).unwrap();
        fs::create_dir_all(vault.join("90 系统文件")).unwrap();
        _env.set("LMEMORY_CACHE_DIR", base.join("cache").to_string_lossy().into_owned());
        _env.set("LMEMORY_STATE_DIR", base.join("state").to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_TODAY", "2026-12-16");

        fs::write(vault.join("01 项目/发布规范.md"), "---\ntitle: 发布规范\nstatus: active\ndate: 2026-12-16\n---\n\n# 发布规范\n\n灰度发布前必须运行定向测试并确认数据库备份完成。\n").unwrap();
        fs::write(vault.join("01 项目/未来计划.md"), "---\ntitle: 未来计划\nstatus: active\nvalid_from: 2099-01-01\n---\n\n# 未来计划\n\n灰度发布将在未来自动切换。\n").unwrap();
        fs::write(vault.join("02 经验与方法/防错规则/项目/SecretProj/rule.md"), "---\ntitle: SecretProj 灰度约束\ntype: guardrail\nscope: project\nproject: SecretProj\nproject_root: /opt/secret-proj\nstatus: active\nwhen: \"灰度发布\"\n---\n\n- 正确规则：SecretProj 禁止周五灰度发布。\n").unwrap();
        fs::write(vault.join("90 系统文件/canonical_sources.psv"), "Q01|旧发版|01 项目/过期发版.md|旧规则\n").unwrap();
        fs::write(vault.join("01 项目/过期发版.md"), "---\ntitle: 过期发版\nstatus: active\ninvalid_at: 2026-12-10\n---\n\n旧规则\n").unwrap();

        // 1) Hit includes score_breakdown and exclusions without leaking SecretProj text.
        let hit_exp = explain_json(&vault, "灰度发布 定向测试", Some("zh"));
        assert_eq!(hit_exp["verdict"], "answer");
        assert!(hit_exp["pages"][0]["score_breakdown"].is_object(), "missing score_breakdown: {hit_exp}");
        assert!(hit_exp["excluded"]["project_context_unknown"].as_u64().unwrap_or(0) >= 1, "excluded={}", hit_exp["excluded"]);
        assert!(hit_exp["excluded"]["validity_window"].as_u64().unwrap_or(0) >= 1, "excluded={}", hit_exp["excluded"]);
        assert!(!hit_exp.to_string().contains("禁止周五灰度发布"));

        // 2) Refusals preserve legacy code AND propagate exact Stage 3 gate_code (both no_candidates and hard_unseen_proper).
        let ref_empty = explain_json(&vault, "Kubernetes Terraform EKS 升级窗口", Some("zh"));
        assert_eq!(ref_empty["verdict"], "none");
        assert_eq!(ref_empty["refusal"][0]["code"], "r_nothing");
        assert_eq!(ref_empty["refusal"][0]["gate_code"], "no_candidates");

        let ref_proper = explain_json(&vault, "Kubernetes Terraform EKS 灰度发布", Some("zh"));
        assert_eq!(ref_proper["verdict"], "none");
        assert_eq!(ref_proper["refusal"][0]["code"], "r_nothing");
        assert_eq!(ref_proper["refusal"][0]["gate_code"], "hard_unseen_proper");

        // 3) explain_lock honors LMEMORY_TODAY (2026-12-16 > invalid_at 2026-12-10 -> dead).
        let lock_exp = explain_json(&vault, "旧发版", Some("zh"));
        assert_eq!(lock_exp["lock"]["state"], "dead");

        // 4) scoped_aliases hides project-scoped guardrail aliases when ctx=None or foreign ctx,
        // while preserving expired ("dead") and missing ("gone") ordinary alias pages even inside a Git repo (ctx=Some).
        fs::write(
            vault.join("90 系统文件/canonical_sources.psv"),
            "Q01|旧发版|01 项目/过期发版.md|旧规则\nQ02|禁令别名|02 经验与方法/防错规则/项目/SecretProj/rule.md|禁止周五灰度发布\nQ03|丢失页|01 项目/不存在.md|已删除说明\n",
        ).unwrap();
        let leak_exp = explain_json(&vault, "禁令别名", Some("zh"));
        assert_eq!(leak_exp["lock"]["state"], "none", "project guardrail alias leaked when ctx=None: {leak_exp}");
        assert!(!leak_exp.to_string().contains("禁止周五灰度发布"));

        let other_ctx = recall::RecallProjectCtx { project_root: "/opt/other".into(), project_name: "OtherProj".into(), ..Default::default() };
        let dead_with_ctx = explain_project(&vault, "旧发版", Some("zh"), Some(&other_ctx));
        assert_eq!(dead_with_ctx["lock"]["state"], "dead", "expired alias lost dead state with ctx=Some: {dead_with_ctx}");
        let gone_with_ctx = explain_project(&vault, "丢失页", Some("zh"), Some(&other_ctx));
        assert_eq!(gone_with_ctx["lock"]["state"], "gone", "missing alias lost gone state with ctx=Some: {gone_with_ctx}");
        let foreign_guardrail = explain_project(&vault, "禁令别名", Some("zh"), Some(&other_ctx));
        assert_eq!(foreign_guardrail["lock"]["state"], "none", "foreign guardrail leaked with ctx=Some: {foreign_guardrail}");

        let _ = fs::remove_dir_all(&base);
    }
}
