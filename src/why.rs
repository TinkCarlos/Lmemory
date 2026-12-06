use crate::associate;
use crate::canonical;
use crate::config::{state_dir, vault_path, vault_settings};
use crate::index;
use crate::markdown::{first_heading, in_force, split_frontmatter, DEAD_STATUSES};
use crate::recall::{self, DEFAULT_LIMIT, DIRECT_FIRST};
use crate::redact::redact;
use crate::tokenize::{analyze_query, compact_norm, tokens};
use crate::zones;
use chrono::Local;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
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

fn explain_lock(vault: &Path, q: &str) -> Value {
    let (_, mp_exists) = canonical::map_path_for(vault);
    if q.is_empty() || !mp_exists { return json!({ "state": "none", "near": [] }); }
    let rows = canonical::load_rows(vault);
    if rows.is_empty() { return json!({ "state": "none", "near": [] }); }
    match canonical::try_lock(vault, q, &rows) {
        Ok(Some(hit)) if !vault.join(&hit.rel).is_file() => json!({ "state": "gone", "alias": hit.alias, "page": hit.rel, "near": [] }),
        Ok(Some(hit)) => json!({ "state": "locked", "id": hit.id, "alias": hit.alias, "kind": hit.kind, "page": hit.rel, "how": hit.anchor, "near": [] }),
        Err(tie) => json!({ "state": "tie", "left": tie.left_alias, "lp": tie.left_rel, "right": tie.right_alias, "rp": tie.right_rel, "near": [] }),
        Ok(None) => {
            let today = Local::now().format("%Y-%m-%d").to_string();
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

fn explain_cards(vault: &Path, q: &str, shown_rels: &[String]) -> Value {
    let on = env::var("LMEMORY_CARDS").ok().as_deref() != Some("0");
    let sys_dir = zones::path(vault, "90 系统文件");
    let mut cards = Vec::new();
    if sys_dir.is_dir() {
        for e in walkdir::WalkDir::new(sys_dir).max_depth(2).into_iter().flatten() {
            let name = e.file_name().to_string_lossy();
            if e.file_type().is_file() && name.starts_with("下意识问答") && name.ends_with(".jsonl") {
                if let Ok(raw) = fs::read_to_string(e.path()) {
                    for line in raw.lines() {
                        if let Ok(v) = serde_json::from_str::<Value>(line) {
                            if v.get("empty").and_then(|x| x.as_bool()) != Some(true) { cards.push(v); }
                        }
                    }
                }
            }
        }
    }
    let qtoks: HashSet<String> = tokens(q).into_iter().collect();
    let mut from_pages = Vec::new();
    for rel in shown_rels {
        if let Some(c) = cards.iter().find(|v| v.get("rel").and_then(Value::as_str) == Some(rel.as_str())) {
            let a = c.get("a").and_then(Value::as_str).unwrap_or("");
            let ctoks: HashSet<String> = tokens(&format!("{} {}", c.get("q").and_then(Value::as_str).unwrap_or(""), a)).into_iter().collect();
            let overlap: Vec<String> = qtoks.intersection(&ctoks).cloned().collect();
            if !overlap.is_empty() {
                from_pages.push(json!({ "rel": rel, "answer": redact(a), "overlap": overlap, "status": "hit" }));
            }
        }
    }
    json!({ "on": on, "total": cards.len(), "digest_max": 30, "overlap": [], "from_pages": from_pages, "hot_days": 30 })
}

fn explain_mention(vault: &Path, q: &str, top_rels: &[String]) -> Value {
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
    let rec_p = state_dir().join("recalled.jsonl");
    let mut history_json = Vec::new();
    if let Ok(raw) = fs::read_to_string(&rec_p) {
        for line in raw.lines().rev().take(5) {
            if let Ok(v) = serde_json::from_str::<Value>(line) { history_json.push(v); }
        }
    }
    json!({ "hook_on": hook_on, "index_on": index_on, "hook": [], "pages": pages_json, "history": history_json })
}

pub fn explain_json(vault: &Path, question: &str, lang_opt: Option<&str>) -> Value {
    let q = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let vlang = zones::lang(vault);
    let lang = match lang_opt { Some("en") => "en", Some("zh") => "zh", _ => vlang.as_str() };
    let lock = explain_lock(vault, &q);
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else {
        return json!({
            "question": q, "lang": lang, "vault_lang": vlang, "vault": vault.to_string_lossy(),
            "lock": lock, "confidence": "none", "margin": 0.0, "partial": false, "clipped": false,
            "words": { "raw": [], "used": [], "absent": [] }, "pages": [], "assoc": [], "conflict": Value::Null,
            "kb": [], "kb_only": false, "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST },
            "refusal": [{ "code": "r_no_words" }], "cards": { "on": false, "total": 0, "digest_max": 30, "overlap": [], "from_pages": [], "hot_days": 30 },
            "mention": { "hook_on": false, "index_on": false, "hook": [], "pages": [], "history": [] }, "verdict": "none"
        });
    };
    let res = if q.is_empty() {
        let _ = index::refresh(vault, &mut con, false);
        recall::RecallResult { confidence: "none".into(), ..Default::default() }
    } else {
        recall::recall(vault, &mut con, &q, "", DEFAULT_LIMIT, 0, true, true)
    };
    let qa = analyze_query(&q);
    let raw_words = if q.is_empty() { Vec::new() } else { qa.raw_tokens.clone() };
    let df = query_term_df(&con, &raw_words);
    let used_words = if res.query_tokens.is_empty() { raw_words.clone() } else { res.query_tokens.clone() };
    let absent_words: Vec<String> = raw_words.iter().filter(|w| *df.get(*w).unwrap_or(&0) == 0).cloned().collect();
    let qname = compact_norm(&q);
    let top_score = res.hits.iter().map(|h| h.score).fold(0.0_f64, f64::max);
    let pages: Vec<Value> = res.hits.iter().enumerate().map(|(idx, h)| {
        let mut info = page_facts(&con, vault, &h.rel, &res.query_tokens, &qname, h.score, top_score);
        let (replaces, replaced_by) = associate::supersede_sides(&con, vault, &h.rel);
        let reordered = res.conflict.as_ref().is_some_and(|c| c.reorder && h.rel == c.newer && idx == 0);
        if let Some(obj) = info.as_object_mut() {
            obj.insert("n".into(), json!(idx + 1));
            obj.insert("conflict".into(), json!(h.conflict.clone().unwrap_or_default()));
            obj.insert("replaces".into(), json!(replaces));
            obj.insert("replaced_by".into(), json!(replaced_by));
            obj.insert("reordered".into(), json!(reordered));
        }
        info
    }).collect();
    let assoc_json: Vec<Value> = res.assoc.iter().enumerate().map(|(idx, a)| {
        json!({ "n": idx + 1, "rel": a.rel, "tier": a.tier, "status": a.status, "how": a.how, "score": a.score, "title": page_title_of(vault, &a.rel), "via": a.via })
    }).collect();
    let kb_only = (res.confidence == "none" || res.hits.is_empty()) && !res.kb.is_empty();
    let refusal = if res.confidence == "none" {
        if !res.missing_identifiers.is_empty() { vec![json!({ "code": "r_identifier", "names": res.missing_identifiers.join(", ") })] }
        else if raw_words.is_empty() { vec![json!({ "code": "r_no_words" })] }
        else { vec![json!({ "code": "r_nothing", "absent": absent_words })] }
    } else { Vec::new() };
    let shown_rels: Vec<String> = res.hits.iter().map(|h| h.rel.clone()).collect();
    let verdict = if lock.get("state").and_then(Value::as_str) == Some("locked") { "locked" }
        else if res.confidence == "none" { "none" }
        else if res.partial { "partial" } else { "answer" };
    json!({
        "question": q, "lang": lang, "vault_lang": vlang, "vault": vault.to_string_lossy(),
        "lock": lock, "confidence": res.confidence, "margin": res.margin, "partial": res.partial, "clipped": res.clipped,
        "words": { "raw": raw_words, "used": used_words, "absent": absent_words },
        "pages": pages, "assoc": assoc_json, "conflict": res.conflict, "kb": res.kb, "kb_only": kb_only,
        "slots": { "n": DEFAULT_LIMIT, "k": DIRECT_FIRST }, "refusal": refusal,
        "cards": explain_cards(vault, &q, &shown_rels),
        "mention": explain_mention(vault, &q, &shown_rels.iter().take(1).cloned().collect::<Vec<_>>()),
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
            li(&mut out, format!("{rel} (tier={tier}, score={sc})"), 0, rel);
        }
    }

    h(&mut out, if en { "4. Confidence & refusal gate" } else { "四、置信度与拒答门控" });
    let ref_codes: Vec<&str> = exp["refusal"].as_array().map(|a| a.iter().filter_map(|r| r["code"].as_str()).collect()).unwrap_or_default();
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
        p(&mut out, format!("{} ({}) > {} ({})", cf["newer"].as_str().unwrap_or(""), cf["newer_day"].as_str().unwrap_or(""), cf["older"].as_str().unwrap_or(""), cf["older_day"].as_str().unwrap_or("")));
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

pub fn cli_why(vault_opt: Option<&Path>, question: &str, lang_opt: Option<&str>, as_json: bool) -> i32 {
    let Some(v) = vault_opt.map(PathBuf::from).or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault"); return 2;
    };
    if !v.is_dir() { eprintln!("memory folder does not exist: {}", v.display()); return 1; }
    let exp = explain_json(&v, question, lang_opt);
    println!("{}", if as_json { serde_json::to_string_pretty(&exp).unwrap_or_default() } else { render_why_text(&exp) });
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {}
