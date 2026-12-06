use crate::associate;
use crate::capture;
use crate::config::{env_flag_on, env_lang, state_dir, vault_path, vault_settings, VERSION};
use crate::demo;
use crate::index;
use crate::kb;
use crate::markdown::{extract_wikilinks, first_heading, split_frontmatter, DEAD_STATUSES};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{is_cjk, tokens};
use crate::why;
use crate::zones;
use chrono::{DateTime, Local, TimeZone, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Response, Server, StatusCode};

const INDEX_HTML: &[u8] = include_bytes!("../sdk/lmemory/view_ui/index.html");
const APP_JS: &[u8] = include_bytes!("../sdk/lmemory/view_ui/app.js");
const APP_CSS: &[u8] = include_bytes!("../sdk/lmemory/view_ui/app.css");
const BIND_HOST: &str = "127.0.0.1";
const CSP_VALUE: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const REFRESH_EVERY_SECS: u64 = 20;
const MAX_LIST: usize = 200;
const SEARCH_CAP: usize = 1000;
const BODY_MAX: usize = 400_000;
const NEIGHBOR_CAP: usize = 60;
const PEER_CAP: usize = 12;
const MAX_QUERY_PARAM_CHARS: usize = 500;

static LEDGER_HEAD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^## (\d{4}-\d{2}-\d{2} \d{2}:\d{2}) · (.*)$").unwrap());
static CORR_DATE_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^- \d{4}-\d{2}-\d{2} ").unwrap());
static CANDIDATE_FILE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}｜(?:纠正候选|Correction candidates)\.md$").unwrap());
static CARD_BULLET_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^\s*[-*]\s*(处境|做法|结果|通用说法|适用于|出处|Situation|Action|Result|Lesson|When|Source)\s*[:：]\s*(.+)$").unwrap());
static WHEN_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[;；,，、/|]").unwrap());
static SKILL_WHEN_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^\*\*(?:什么时候用|When to use)\*\*\s*[:：]\s*(.+)$").unwrap());

struct ViewStore { vault: PathBuf, lang: String, refresh_lock: Mutex<Option<Instant>> }

impl ViewStore {
    fn new(vault: PathBuf) -> Self { let lang = zones::lang(&vault); Self { vault, lang, refresh_lock: Mutex::new(None) } }
    fn connect(&self) -> rusqlite::Result<Connection> { index::connect(&index::cache_path(&self.vault)) }

    fn refresh(&self, force: bool) -> Result<index::RefreshStats, String> {
        let mut guard = self.refresh_lock.lock().map_err(|_| "refresh lock poisoned".to_string())?;
        if !force && guard.is_some_and(|l| l.elapsed() < Duration::from_secs(REFRESH_EVERY_SECS)) {
            return Ok(index::RefreshStats::default());
        }
        let mut con = self.connect().map_err(|e| e.to_string())?;
        let st = index::refresh(&self.vault, &mut con, false).map_err(|e| e.to_string())?;
        *guard = Some(Instant::now());
        Ok(st)
    }

    fn format_mtime(mtime_ns: i64) -> String {
        if mtime_ns <= 0 { return String::new(); }
        let (secs, nsecs) = (mtime_ns / 1_000_000_000, (mtime_ns % 1_000_000_000).max(0) as u32);
        if let Some(u) = DateTime::<Utc>::from_timestamp(secs, nsecs) { return DateTime::<Local>::from(u).format("%Y-%m-%d %H:%M").to_string(); }
        if let chrono::LocalResult::Single(l) = Local.timestamp_opt(secs, nsecs) { return l.format("%Y-%m-%d %H:%M").to_string(); }
        String::new()
    }

    fn title_of(&self, rel: &str, meta: &BTreeMap<String, String>, body: &str) -> String {
        meta.get("title").filter(|s| !s.trim().is_empty()).cloned().unwrap_or_else(|| {
            let h = first_heading(body);
            if !h.is_empty() { h } else { Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or(rel).into() }
        })
    }

    fn kb_reason(&self, con: &Connection, rel: &str) -> String {
        con.query_row("SELECT kb_kind FROM docs_meta WHERE rel = ?1", params![rel], |r| r.get(0)).unwrap_or_default()
    }

    fn decorate(&self, con: &Connection, rel: &str, tier: &str, status: &str, mtime_ns: i64, size: i64) -> Value {
        let bytes = fs::read(self.vault.join(rel)).unwrap_or_default();
        let txt = String::from_utf8_lossy(&bytes[..bytes.len().min(3000)]);
        let (meta, body) = split_frontmatter(&txt);
        let secret = is_secret_page(&zones::canon(&self.vault, rel), &meta);
        let title = if secret {
            Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or(rel).to_string()
        } else {
            redact(&self.title_of(rel, &meta, body))
        };
        let date = if secret { String::new() } else { redact(meta.get("date").map(String::as_str).unwrap_or("")) };
        json!({"rel": rel, "title": title, "tier": tier, "status": status,
            "date": date, "modified": Self::format_mtime(mtime_ns), "size": size, "kb": self.kb_reason(con, rel)})
    }

    fn known_row(&self, con: &Connection, rel: &str) -> Option<(i64, String, String, i64, i64)> {
        con.query_row("SELECT d.rid, d.tier, d.status, f.mtime_ns, f.size FROM docs_meta d JOIN files f ON f.rid = d.rid WHERE d.rel = ?1", params![rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).ok()
    }

    fn decorate_known(&self, con: &Connection, rel: &str) -> Value {
        if let Some((_, tr, st, mt, sz)) = self.known_row(con, rel) { self.decorate(con, rel, &tr, &st, mt, sz) }
        else { json!({"rel": rel, "title": rel, "tier": "unknown", "status": ""}) }
    }

    fn stats(&self) -> Result<Value, String> {
        let con = self.connect().map_err(|e| e.to_string())?;
        let mut tiers = serde_json::Map::new();
        let mut total = 0usize;
        if let Ok(mut st) = con.prepare("SELECT tier, COUNT(*) FROM docs_meta GROUP BY tier") {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))) {
                for (t, c) in rows.flatten() { total += c; tiers.insert(t, json!(c)); }
            }
        }
        let edges: i64 = con.query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0)).unwrap_or(0);
        let terms: i64 = con.query_row("SELECT COUNT(*) FROM term_stats", [], |r| r.get(0)).unwrap_or(0);
        let cocite: i64 = con.query_row("SELECT COUNT(*) FROM cocite", [], |r| r.get(0)).unwrap_or(0);
        let last_mt: i64 = con.query_row("SELECT COALESCE(MAX(mtime_ns), 0) FROM files", [], |r| r.get(0)).unwrap_or(0);
        Ok(json!({"vault": self.vault.display().to_string(), "lang": self.lang, "docs": total, "pages": total, "tiers": tiers,
            "terms": terms, "edges": edges, "cocite": cocite, "built": Self::format_mtime(last_mt)}))
    }

    fn pages(&self, q: &str, tier: &str, status: &str, sort: &str, offset: usize, limit: usize) -> Result<Value, String> {
        let limit = limit.clamp(1, MAX_LIST);
        let con = self.connect().map_err(|e| e.to_string())?;
        if !q.trim().is_empty() { return Ok(self.search_pages(&con, q, tier, status, offset, limit)); }
        let mut conds: Vec<String> = Vec::new();
        let mut pvals: Vec<String> = Vec::new();
        if !tier.is_empty() { conds.push(format!("d.tier = ?{}", pvals.len() + 1)); pvals.push(tier.into()); }
        if !status.is_empty() { conds.push(format!("d.status = ?{}", pvals.len() + 1)); pvals.push(if status == "-" { "" } else { status }.into()); }
        let wc = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
        let mut ps: Vec<&dyn rusqlite::ToSql> = pvals.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let total: usize = con.query_row(&format!("SELECT COUNT(*) FROM docs_meta d JOIN files f ON f.rid = d.rid {wc}"), rusqlite::params_from_iter(ps.clone()), |r| r.get::<_, i64>(0)).unwrap_or(0) as usize;
        let (li, oi) = (pvals.len() + 1, pvals.len() + 2);
        let (l_i, o_i) = (limit as i64, offset as i64); ps.push(&l_i); ps.push(&o_i);
        let order = if sort == "recent" { "f.mtime_ns DESC, d.rel ASC" } else { "CASE d.tier WHEN 'rule' THEN 0 WHEN 'topic' THEN 1 WHEN 'project' THEN 2 WHEN 'inbox' THEN 3 WHEN 'log' THEN 4 ELSE 5 END, f.mtime_ns DESC" };
        let sql = format!("SELECT d.rel, d.tier, d.status, f.mtime_ns, f.size FROM docs_meta d JOIN files f ON f.rid = d.rid {wc} ORDER BY {order} LIMIT ?{li} OFFSET ?{oi}");
        let mut rows = Vec::new();
        if let Ok(mut st) = con.prepare(&sql) {
            if let Ok(mapped) = st.query_map(rusqlite::params_from_iter(ps), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))) {
                rows.extend(mapped.flatten());
            }
        }
        Ok(json!({"total": total, "offset": offset, "limit": limit, "capped": false, "items": rows.into_iter().map(|(r, t, s, m, sz)| self.decorate(&con, &r, &t, &s, m, sz)).collect::<Vec<_>>()}))
    }

    fn search_pages(&self, con: &Connection, q: &str, tier: &str, status: &str, offset: usize, limit: usize) -> Value {
        let (mut ordered, mut seen) = (Vec::new(), HashSet::new());
        let pat = format!("%{}%", q.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        if let Ok(mut st) = con.prepare("SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size FROM files f JOIN docs_meta d ON d.rid = f.rid WHERE LOWER(f.rel) LIKE ?1 ESCAPE '\\' OR LOWER(d.title_raw) LIKE ?1 ESCAPE '\\' ORDER BY length(f.rel) ASC, f.rel ASC LIMIT ?2") {
            if let Ok(rows) = st.query_map(params![pat, SEARCH_CAP as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))) {
                for row in rows.flatten() { if seen.insert(row.0.clone()) { ordered.push(row); } }
            }
        }
        let all_t = tokens(q);
        let non1: Vec<String> = all_t.iter().filter(|t| !(t.chars().count() == 1 && t.chars().all(is_cjk))).cloned().collect();
        let parts: Vec<String> = (if non1.is_empty() { all_t } else { non1 }).into_iter().map(|t| t.replace('"', "")).filter(|t| !t.is_empty()).map(|t| format!("\"{t}\"")).collect();
        if !parts.is_empty() {
            if let Ok(mut st) = con.prepare("SELECT d.rel, d.tier, d.status, f.mtime_ns, f.size FROM docs_fts JOIN docs_meta d ON d.rid = docs_fts.rowid JOIN files f ON f.rid = docs_fts.rowid WHERE docs_fts MATCH ?1 ORDER BY bm25(docs_fts, 4.0, 4.0, 1.0) LIMIT ?2") {
                if let Ok(rows) = st.query_map(params![format!("{{title triggers body}} : ({})", parts.join(" OR ")), SEARCH_CAP as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))) {
                    for row in rows.flatten() { if seen.insert(row.0.clone()) { ordered.push(row); } }
                }
            }
        }
        let ws = if status == "-" { "" } else { status };
        let filtered: Vec<_> = ordered.into_iter().filter(|(_, tr, st, _, _)| (tier.is_empty() || tr == tier) && (status.is_empty() || st == ws)).collect();
        let total = filtered.len();
        json!({"total": total, "offset": offset, "limit": limit, "capped": total >= SEARCH_CAP, "items": filtered.into_iter().skip(offset).take(limit).map(|(r, t, s, m, sz)| self.decorate(con, &r, &t, &s, m, sz)).collect::<Vec<_>>()})
    }

    fn page(&self, rel: &str) -> Result<Option<Value>, String> {
        if rel.is_empty() { return Ok(None); }
        let con = self.connect().map_err(|e| e.to_string())?;
        let Some((_, tier, status, mtime_ns, size)) = self.known_row(&con, rel) else { return Ok(None); };
        let (mut meta, mut body_text, mut secret) = (BTreeMap::new(), String::new(), false);
        if let Ok(bytes) = fs::read(self.vault.join(rel)) {
            let txt = String::from_utf8_lossy(&bytes[..bytes.len().min(BODY_MAX)]);
            let (pm, _) = split_frontmatter(&txt);
            secret = is_secret_page(&zones::canon(&self.vault, rel), &pm);
            if !secret { body_text = redact(&txt); meta = pm; }
        }
        let links: serde_json::Map<String, Value> = extract_wikilinks(&body_text).into_iter().filter_map(|t| associate::resolve_name(&con, &t).map(|r| (t, Value::String(r)))).collect();
        let (owhy, oscore): (String, Option<f64>) = con.query_row("SELECT why, score FROM origin WHERE rel = ?1", params![rel], |r| Ok((r.get(0)?, Some(r.get(1)?)))).unwrap_or_else(|_| (String::new(), None));
        let (rep, rep_by) = associate::supersede_sides(&con, &self.vault, rel);
        let mut rmeta = serde_json::Map::new();
        if !secret { for (k, v) in &meta { rmeta.insert(k.clone(), Value::String(redact(v))); } }
        Ok(Some(json!({"rel": rel, "title": self.title_of(rel, &meta, &body_text), "tier": tier, "status": status, "date": meta.get("date").cloned().unwrap_or_default(),
            "modified": Self::format_mtime(mtime_ns), "size": size, "secret": secret, "truncated": (size as usize) > BODY_MAX, "kb": self.kb_reason(&con, rel),
            "origin": {"signals": owhy, "score": oscore, "marked_mine": kb::is_marked_mine(&kb::load_kb_config(&self.vault), rel)}, "meta": rmeta, "body": body_text, "links": links,
            "replaces": rep.iter().map(|r| self.decorate_known(&con, r)).collect::<Vec<_>>(), "replaced_by": rep_by.iter().map(|r| self.decorate_known(&con, r)).collect::<Vec<_>>()})))
    }

    fn neighbors(&self, rel: &str) -> Result<Option<Value>, String> {
        if rel.is_empty() { return Ok(None); }
        let con = self.connect().map_err(|e| e.to_string())?;
        if self.known_row(&con, rel).is_none() { return Ok(None); }
        let (mut found, mut seen_e): (HashMap<String, Vec<Value>>, HashSet<(String, String, String)>) = (HashMap::new(), HashSet::new());
        let mut add = |other: String, kind: &str, strength: f64, detail: String, dir: &str| {
            if other != rel && !other.is_empty() && seen_e.insert((other.clone(), kind.into(), dir.into())) {
                found.entry(other).or_default().push(json!({"kind": kind, "strength": (strength * 1000.0).round() / 1000.0, "detail": detail, "direction": dir}));
            }
        };
        let (rep, rep_by) = associate::supersede_sides(&con, &self.vault, rel);
        for r in rep { add(r, "supersedes", associate::weight_of("supersedes"), String::new(), "replaces"); }
        for r in rep_by { add(r, "supersedes", associate::weight_of("supersedes"), String::new(), "replaced_by"); }
        if let Ok(mut st) = con.prepare("SELECT key FROM edges WHERE rel = ?1 AND kind = 'link'") {
            if let Ok(rows) = st.query_map(params![rel], |r| r.get::<_, String>(0)) {
                for k in rows.flatten() { if let Some(t) = associate::resolve_name(&con, &k) { add(t, "link", associate::weight_of("link"), String::new(), "out"); } }
            }
        }
        if let Ok(mut nst) = con.prepare("SELECT DISTINCT e.rel FROM edges e JOIN names n ON e.key = n.key WHERE n.rel = ?1 AND e.kind = 'link' AND e.rel <> ?1") {
            if let Ok(rows) = nst.query_map(params![rel], |r| r.get::<_, String>(0)) { for s in rows.flatten() { add(s, "link", associate::weight_of("link"), String::new(), "in"); } }
        }
        if let Ok(mut st) = con.prepare("SELECT kind, key FROM edges WHERE rel = ?1 AND kind IN ('session', 'day')") {
            if let Ok(sks) = st.query_map(params![rel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (kind, key) in sks.flatten() {
                    if let Ok(mut pst) = con.prepare("SELECT rel FROM edges WHERE kind = ?1 AND key = ?2 AND rel <> ?3 ORDER BY rel") {
                        let peers: Vec<String> = pst.query_map(params![&kind, &key, rel], |r| r.get(0)).ok().into_iter().flatten().filter_map(Result::ok).collect();
                        let strg = associate::weight_of(&kind) / (peers.len().max(1) as f64).sqrt();
                        let det = if kind == "day" { key } else { format!("{} pages", peers.len()) };
                        for p in peers.into_iter().take(PEER_CAP) { add(p, &kind, strg, det.clone(), ""); }
                    }
                }
            }
        }
        if let Ok(mut st) = con.prepare("SELECT b, w FROM cocite WHERE a = ?1 UNION ALL SELECT a, w FROM cocite WHERE b = ?1") {
            if let Ok(rows) = st.query_map(params![rel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))) {
                for (o, w) in rows.flatten() {
                    let det = if (w - w.round()).abs() < 1e-6 { format!("{}×", w.round() as i64) } else { format!("{w:.1}×") };
                    add(o, "cocite", associate::weight_of("cocite") * (w / associate::COCITE_SAT).min(1.0), det, "");
                }
            }
        }
        for p in associate::spread(&con, &[(rel.into(), 1.0)], &HashSet::from([rel.into()]), "", NEIGHBOR_CAP) {
            if let Some(s) = p.via.iter().find(|s| s.kind == "words") { add(p.rel, "words", p.score, s.words.join(", "), ""); }
        }
        let mut ordered: Vec<_> = found.into_iter().map(|(o, e)| { let ms = e.iter().filter_map(|x| x["strength"].as_f64()).fold(0.0_f64, f64::max); (o, e, ms) }).collect();
        ordered.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b.1.len().cmp(&a.1.len())).then_with(|| a.0.cmp(&b.0)));
        let total = ordered.len();
        let nodes: Vec<Value> = ordered.into_iter().take(NEIGHBOR_CAP).map(|(o, e, ms)| {
            let mut info = self.decorate_known(&con, &o);
            if let Some(obj) = info.as_object_mut() { obj.insert("edges".into(), json!(e)); obj.insert("strength".into(), json!(ms)); }
            info
        }).collect();
        Ok(Some(json!({"center": self.decorate_known(&con, rel), "neighbors": nodes, "total": total, "capped": total > NEIGHBOR_CAP, "unused_kinds": []})))
    }

    fn experience(&self) -> Value {
        let on = crate::ops::experience_digest_on();
        let digest_max = 30usize;
        #[derive(Default, Clone)]
        struct U { offered: usize, adopted: usize, again: usize, last_offered: String, last_adopted: String, last_again: String }
        let (mut umap, mut events): (HashMap<String, U>, Vec<Value>) = (HashMap::new(), Vec::new());
        if let Ok(raw) = fs::read_to_string(zones::path(&self.vault, "90 系统文件/自动化/经验卡使用记录.jsonl")) {
            let lines: Vec<&str> = raw.lines().collect();
            for line in &lines {
                let Ok(d) = serde_json::from_str::<Value>(line) else { continue; };
                let (cid, kind, at) = (d["card"].as_str().unwrap_or(""), d["kind"].as_str().unwrap_or(""), d["at"].as_str().unwrap_or("").chars().take(19).collect::<String>());
                if !cid.is_empty() {
                    let u = umap.entry(cid.into()).or_default();
                    match kind { "offered" => { u.offered += 1; if at > u.last_offered { u.last_offered = at; } } "adopted" => { u.adopted += 1; if at > u.last_adopted { u.last_adopted = at; } } "again" => { u.again += 1; if at > u.last_again { u.last_again = at; } } _ => {} }
                }
            }
            for line in &lines[lines.len().saturating_sub(400)..] {
                if let Ok(d) = serde_json::from_str::<Value>(line) {
                    events.push(json!({"at": d["at"].as_str().unwrap_or("").chars().take(19).collect::<String>(), "card": d["card"].as_str().unwrap_or(""),
                        "kind": d["kind"].as_str().unwrap_or(""), "why": redact(d["why"].as_str().unwrap_or("")), "session": d["session"].as_str().unwrap_or("").chars().take(40).collect::<String>()}));
                }
            }
            events.sort_by(|a, b| b["at"].as_str().unwrap_or("").cmp(a["at"].as_str().unwrap_or(""))); events.truncate(30);
        }
        let sha_id = |pfx: &str, fname: &str| { let mut h = Sha1::new(); h.update(fname.as_bytes()); format!("{pfx}{}", &hex::encode(h.finalize())[..4]) };
        let mut cards = Vec::new();
        let mut cfiles: Vec<_> = fs::read_dir(zones::path(&self.vault, "02 经验与方法/经验卡")).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md")).collect();
        cfiles.sort();
        for p in cfiles {
            let Ok(raw) = fs::read_to_string(&p) else { continue; };
            let (meta, body) = split_frontmatter(&raw);
            let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_default();
            if meta.get("type").map(String::as_str) != Some("experience-card") || DEAD_STATUSES.contains(&st.as_str()) { continue; }
            let mut f = HashMap::new();
            for caps in body.lines().filter_map(|l| CARD_BULLET_RE.captures(l)) {
                let k = match caps[1].to_lowercase().as_str() { "lesson" | "通用说法" => "lesson", "when" | "适用于" => "when", "source" | "出处" => "source", _ => continue };
                f.entry(k).or_insert_with(|| caps[2].trim().to_string());
            }
            let fname = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let id = meta.get("card_id").cloned().unwrap_or_else(|| sha_id("E", &fname));
            let rel = p.strip_prefix(&self.vault).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let title = meta.get("title").cloned().unwrap_or_else(|| fname.trim_end_matches(".md").into()).trim_start_matches("经验｜").trim_start_matches("Lesson: ").to_string();
            let when_s = meta.get("when").cloned().or_else(|| f.remove("when")).unwrap_or_default();
            cards.push((id, rel, title, f.remove("lesson").unwrap_or_default(), WHEN_SPLIT_RE.split(&when_s).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>(),
                st, meta.get("date").cloned().unwrap_or_default(), meta.get("adopted_at").cloned().unwrap_or_default(), redact(&meta.get("source_ref").cloned().or_else(|| f.remove("source")).unwrap_or_default())));
        }
        let hot_d = vault_settings(&self.vault).get("hot_days").and_then(|s| s.parse().ok()).unwrap_or(30);
        let cutoff = (Local::now().date_naive() - chrono::Duration::days(hot_d)).format("%Y-%m-%d").to_string();
        let rank_k = |c: &(String, String, String, String, Vec<String>, String, String, String, String)| {
            let u = umap.get(&c.0).cloned().unwrap_or_default();
            let ad = [u.last_adopted.as_str(), u.last_again.as_str(), c.7.as_str()].into_iter().max().unwrap_or("").to_string();
            let ltd: String = [ad.as_str(), c.6.as_str(), u.last_offered.as_str()].into_iter().map(|s| s.chars().take(10).collect::<String>()).max().unwrap_or_default();
            (ltd.is_empty() || ltd >= cutoff, !ad.is_empty(), ad, !u.last_adopted.is_empty() || u.offered < 3, u.offered, c.5 == "active", c.6.as_str().max(&u.last_offered.chars().take(10).collect::<String>()).to_string(), c.1.clone())
        };
        cards.sort_by(|a, b| rank_k(b).cmp(&rank_k(a)));
        let cards_j: Vec<Value> = cards.into_iter().enumerate().map(|(idx, c)| {
            let u = umap.get(&c.0).cloned().unwrap_or_default();
            json!({"id": c.0, "rel": c.1, "title": c.2, "lesson": c.3, "when": c.4, "status": c.5, "date": c.6, "source": c.8,
                "offered": u.offered, "adopted": u.adopted, "again": u.again, "last_offered": u.last_offered, "last_adopted": u.last_adopted, "last_again": u.last_again, "rank": idx + 1, "in_digest": idx < digest_max})
        }).collect();

        let (mut drafts_j, mut skills_j) = (Vec::new(), Vec::new());
        let mut sfiles: Vec<_> = fs::read_dir(self.vault.join(zones::skills_rel(&self.vault))).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md")).collect();
        sfiles.sort();
        for p in sfiles {
            let Ok(raw) = fs::read_to_string(&p) else { continue; };
            let (meta, body) = split_frontmatter(&raw);
            let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_else(|| "draft".into());
            if meta.get("type").map(String::as_str) != Some("lmemory-skill") || DEAD_STATUSES.contains(&st.as_str()) { continue; }
            let fn_ = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let sid = meta.get("skill_id").cloned().unwrap_or_else(|| sha_id("S", &fn_));
            let rel = p.strip_prefix(&self.vault).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let name = meta.get("title").cloned().unwrap_or_else(|| fn_.trim_end_matches(".md").into()).trim_start_matches("技能｜").trim_start_matches("Skill: ").to_string();
            let uw = meta.get("use_when").cloned().or_else(|| SKILL_WHEN_LINE_RE.captures(body).map(|c| c[1].trim().into())).unwrap_or_default();
            let u = umap.get(&sid).cloned().unwrap_or_default();
            let item = json!({"id": sid, "rel": rel, "title": name, "use_when": uw, "status": if st == "active" { "active" } else { "draft" },
                "drafted": meta.get("drafted").cloned().unwrap_or_default(), "promoted": meta.get("promoted").cloned().unwrap_or_default(),
                "offered": u.offered, "adopted": u.adopted, "last_adopted": u.last_adopted, "path": rel});
            if st == "active" { skills_j.push(item); } else { drafts_j.push(item); }
        }
        json!({"on": on, "digest_max": digest_max, "cards": cards_j, "events": events, "skills_on": on && env_flag_on("LMEMORY_SKILLS", true), "drafts": drafts_j, "skills": skills_j})
    }

    fn recalled(&self) -> Value {
        let (on, ion, p) = (capture::prompt_routes_enabled(), capture::standing_index_enabled(), state_dir().join("recalled.jsonl"));
        if !p.is_file() { return json!({"on": on, "index_on": ion, "rows": [], "file": p.to_string_lossy()}); }
        let raw = fs::read_to_string(&p).unwrap_or_default();
        let lines: Vec<&str> = raw.lines().collect();
        let mut rows: Vec<(String, Value)> = lines[lines.len().saturating_sub(2000)..].iter().filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|d| {
                let pg = d["page"].as_str().filter(|s| !s.is_empty())?;
                let ts: String = d["ts"].as_str().unwrap_or("").chars().take(20).collect();
                let notes: Vec<Value> = d["notes"].as_array().into_iter().flatten().filter(|x| x.is_array()).cloned().collect();
                Some((ts.clone(), json!({"ts": ts, "agent": d["agent"].as_str().unwrap_or(""), "session": d["session"].as_str().unwrap_or("").chars().take(8).collect::<String>(),
                    "route": d["route"].as_str().unwrap_or(""), "word": redact(d["word"].as_str().unwrap_or("")), "sentence": redact(d["sentence"].as_str().unwrap_or("")),
                    "page": zones::real(&self.vault, pg), "notes": notes})))
            }).collect();
        let total = rows.len();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        json!({"on": on, "index_on": ion, "rows": rows.into_iter().take(50).map(|x| x.1).collect::<Vec<_>>(), "total": total, "file": p.to_string_lossy()})
    }

    fn parse_nightly_report(text: &str, tr_en: bool) -> Value {
        let (meta, body) = split_frontmatter(text);
        let (mut steps, mut notes) = (Vec::new(), Vec::new());
        for s in body.lines().map(str::trim) {
            if s.starts_with('|') && !["| 步骤", "|---", "| step", "| Step"].iter().any(|p| s.starts_with(p)) {
                let c: Vec<&str> = s.trim_matches('|').split('|').map(str::trim).collect();
                if c.len() >= 5 { steps.push(json!({"step": c[0], "state": c[1], "calls": if tr_en { translate_nightly_line(c[2]) } else { c[2].into() }, "seconds": c[3], "reason": if tr_en { translate_nightly_line(c[4]) } else { c[4].into() }})); }
            } else if !s.is_empty() && !s.starts_with('#') && !s.starts_with('|') && !s.starts_with("---") && !s.starts_with("机器生成") && !s.starts_with("结果：") {
                notes.push(if tr_en { translate_nightly_line(s) } else { s.into() });
            }
        }
        json!({"at": meta.get("nightly_at").cloned().unwrap_or_default(), "state": meta.get("nightly").cloned().unwrap_or_default(), "lane": meta.get("lane").cloned().unwrap_or_default(), "steps": steps, "notes": notes})
    }

    fn git_stdout(&self, args: &[&str]) -> String {
        Command::new("git").arg("-C").arg(&self.vault).args(args).stdin(Stdio::null()).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    }

    fn nightly(&self, lang: &str) -> Value {
        let tr_en = lang == "en";
        let (rep_def, has_git) = ("90 系统文件/自动化/夜间维护.md", self.vault.join(".git").exists());
        let rep_p = zones::path(&self.vault, rep_def);
        let (mut report_v, mut history, mut off_list) = (Value::Null, Vec::new(), Vec::new());
        if rep_p.is_file() {
            let rep = Self::parse_nightly_report(&fs::read_to_string(&rep_p).unwrap_or_default(), tr_en);
            for s in rep["steps"].as_array().into_iter().flatten() {
                let st = s["state"].as_str().unwrap_or("");
                if matches!(st, "off" | "skipped" | "failed" | "partial" | "missing") { off_list.push(json!({"step": s["step"].as_str().unwrap_or(""), "state": st, "reason": s["reason"].as_str().unwrap_or("")})); }
            }
            let cur_at = rep["at"].as_str().unwrap_or("").to_string();
            report_v = rep;
            if has_git {
                let real_r = zones::real(&self.vault, rep_def);
                let mut seen = HashSet::new(); if !cur_at.is_empty() { seen.insert(cur_at); }
                for sha in self.git_stdout(&["log", "-n18", "--format=%H", "--", &real_r]).split_whitespace() {
                    if history.len() >= 6 { break; }
                    let txt = self.git_stdout(&["show", &format!("{sha}:{real_r}")]);
                    if txt.is_empty() { continue; }
                    let or = Self::parse_nightly_report(&txt, tr_en);
                    if let Some(oat) = or["at"].as_str().filter(|s| !s.is_empty()) { if seen.insert(oat.into()) { history.push(or); } }
                }
            }
        }
        let mut runs = Vec::new();
        if let Ok(raw) = fs::read_to_string(zones::path(&self.vault, "90 系统文件/自动化/记忆变更记录.md")) {
            let mut cur: Option<(String, String, usize, usize, usize, Vec<String>)> = None;
            let push_r = |runs: &mut Vec<Value>, c: (String, String, usize, usize, usize, Vec<String>)| runs.push(json!({"at": c.0, "title": c.1, "added": c.2, "superseded": c.3, "removed": c.4, "lines": c.5}));
            for line in raw.lines() {
                if let Some(c) = LEDGER_HEAD_RE.captures(line) {
                    if let Some(prev) = cur.take() { push_r(&mut runs, prev); }
                    cur = Some((c[1].into(), c[2].into(), 0, 0, 0, Vec::new()));
                } else if let Some((_, _, ref mut a, ref mut s, ref mut r, ref mut ls)) = cur {
                    if !line.trim().is_empty() {
                        let red = redact(line.trim_end()); let st = red.trim_start();
                        if st.starts_with("- 新增") { *a += 1; } else if st.starts_with("- 取代") { *s += 1; } else if st.starts_with("- 删除") { *r += 1; }
                        ls.push(if tr_en { translate_nightly_line(&red) } else { red });
                    }
                }
            }
            if let Some(c) = cur { push_r(&mut runs, c); }
        }
        runs.reverse(); runs.truncate(10);
        let mut corrs: Vec<String> = fs::read_to_string(zones::path(&self.vault, "90 系统文件/Agent记忆/纠错与取代记录.md")).unwrap_or_default().lines().filter(|l| CORR_DATE_LINE_RE.is_match(l)).map(|l| redact(l.trim())).collect();
        corrs.reverse(); corrs.truncate(10);
        let valid_l: Vec<String> = fs::read_to_string(zones::path(&self.vault, "90 系统文件/自动化/下意识触发词-自学习.psv")).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#') && s.contains('|')).map(String::from).collect();
        let lcnt = valid_l.len();
        let lrec: Vec<Value> = valid_l.iter().rev().take(10).filter_map(|l| l.split_once('|').map(|(p, q)| json!({"page": p.trim(), "query": redact(q.trim())}))).collect();
        let mut pend = 0usize;
        for e in fs::read_dir(zones::path(&self.vault, "05 时间日志/会话摘录")).ok().into_iter().flatten().flatten() {
            if CANDIDATE_FILE_RE.is_match(&e.file_name().to_string_lossy()) {
                pend += fs::read_to_string(e.path()).unwrap_or_default().lines().filter(|l| l.starts_with("- ") && (l.contains("待下次蒸馏判定") || l.contains("pending the next distill"))).count();
            }
        }
        json!({"report": report_v, "history": history, "runs": runs, "corrections": corrs, "learned": {"count": lcnt, "recent": lrec}, "off": off_list, "pending_candidates": pend, "git": has_git})
    }
}

fn translate_nightly_line(line: &str) -> String {
    let s = line.replace("<会同步到别处的文件夹>", "<a folder that syncs elsewhere>");
    if let Some(r) = s.strip_prefix("会话导入没开（").and_then(|r| r.strip_suffix(" 开启）")) { return format!("session import is off (switch it on with {r})"); }
    if let Some(r) = s.strip_prefix("备份没开（").and_then(|r| r.strip_suffix(" 开启）")) { return format!("backup is off (switch it on with {r})"); }
    if s.starts_with("claude-mem 导入没开") { if let Some((_, i)) = s.split_once('（') { return format!("claude-mem import is off, or claude-mem is not on this machine ({})", i.trim_end_matches(" 开启）").trim_end_matches('）')); } }
    if s.ends_with(" 字") && s.contains(" 次 / ") { return s.replace(" 次 / ", " calls / ").replace(" 字", " chars"); }
    if s.ends_with(" tokens") && s.contains(" 次 / ") { return s.replace(" 次 / ", " calls / ").replace(" 字 / ", " chars / "); }
    if let Some(r) = s.strip_prefix("- 新增 ") { return format!("- Added {}", r.replace("（会话 ", " (session ").trim_end_matches('）').to_string() + ")"); }
    if let Some(r) = s.strip_prefix("- 取代 ") { if let Some((p, _)) = r.split_once('（') { return format!("- Replaced {p} (everything decided on that page was later changed)"); } }
    if let Some(r) = s.strip_prefix("- 删除 ") { if let Some((t, _)) = r.split_once('（') { return format!("- Deleted {t} (marked not to keep, a headless call, or fully contained in another session)"); } }
    s
}

fn parse_query_map(qs: &str) -> HashMap<String, String> {
    let dec = |inp: &str| -> String {
        let (b, mut out, mut i) = (inp.as_bytes(), Vec::with_capacity(inp.len()), 0);
        while i < b.len() {
            if b[i] == b'+' { out.push(b' '); i += 1; }
            else if b[i] == b'%' && i + 2 < b.len() { if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) { out.push(v); i += 3; continue; } out.push(b[i]); i += 1; }
            else { out.push(b[i]); i += 1; }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    qs.split('&').take(20).filter(|p| !p.is_empty()).map(|p| { let (k, v) = p.split_once('=').unwrap_or((p, "")); (dec(k), dec(v).chars().take(MAX_QUERY_PARAM_CHARS).collect()) }).collect()
}

fn build_response(status: u16, body: Vec<u8>, ctype: &str, extra: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut r = Response::from_data(body).with_status_code(StatusCode(status));
    for &(k, v) in [("Content-Type", ctype), ("Cache-Control", "no-store"), ("Content-Security-Policy", CSP_VALUE), ("X-Content-Type-Options", "nosniff"), ("Referrer-Policy", "no-referrer"), ("Cross-Origin-Resource-Policy", "same-origin")].iter().chain(extra) {
        if let Ok(h) = Header::from_bytes(k, v) { r = r.with_header(h); }
    }
    r
}
fn json_response(status: u16, val: &Value, extra: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    build_response(status, serde_json::to_vec(val).unwrap_or_else(|_| b"{}".into()), "application/json; charset=utf-8", extra)
}

pub fn cli_view(vault_opt: Option<&Path>, port: u16, open_browser: bool, demo: bool, _verbose: bool, lang_opt: Option<&str>) -> i32 {
    let resolved: Option<PathBuf> = if demo {
        let root = std::env::temp_dir().join(format!("lmemory-demo-{}", std::process::id()));
        Some(demo::build_viewer_sample_vault(&root, lang_opt.unwrap_or("en")))
    } else {
        let c = vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None));
        if let Some(ref p) = c { if p.is_dir() { Some(p.clone()) } else { eprintln!("Vault directory does not exist: {}", p.display()); return 1; } } else { None }
    };
    let resolved = match resolved {
        Some(v) => v,
        None => {
            if !io::IsTerminal::is_terminal(&io::stdin()) { eprintln!("No vault configured. Run `lmemory demo --view` or set LMEMORY_VAULT."); return 2; }
            print!("No vault found. Create a demo vault and inspect it? [Y/n] "); let _ = io::stdout().flush();
            let mut ans = String::new(); let _ = io::stdin().read_line(&mut ans);
            if !matches!(ans.trim().to_lowercase().as_str(), "" | "y" | "yes") { return 0; }
            let root = std::env::temp_dir().join(format!("lmemory-demo-{}", std::process::id()));
            demo::build_viewer_sample_vault(&root, lang_opt.unwrap_or("en"))
        }
    };
    let store = Arc::new(ViewStore::new(resolved.clone()));
    if let Err(e) = store.refresh(true) { eprintln!("Initial index build failed: {e}"); return 1; }
    let server = match Server::http((BIND_HOST, port)) { Ok(s) => Arc::new(s), Err(e) => { eprintln!("Cannot bind to {BIND_HOST}:{port}: {e}"); return 1; } };
    let actual_port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(port);
    let url = format!("http://{BIND_HOST}:{actual_port}/");
    println!("Lmemory view -> {url}  (Ctrl+C to stop)");
    println!("vault: {}", resolved.display());
    if demo { println!("(sample vault: generated from synthetic notes; remove it anytime)"); }
    let _ = io::stdout().flush();
    if open_browser {
        #[cfg(target_os = "macos")] let _ = Command::new("open").arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        #[cfg(target_os = "windows")] let _ = Command::new("cmd").args(["/C", "start", "", &url]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        #[cfg(all(unix, not(target_os = "macos")))] let _ = Command::new("xdg-open").arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
    for req in server.incoming_requests() {
        let raw_url = req.url().to_string();
        let (path_p, qs) = raw_url.split_once('?').unwrap_or((&raw_url, ""));
        if !matches!(req.method(), Method::Get | Method::Head) { let _ = req.respond(json_response(405, &json!({"error": "method not allowed"}), &[("Allow", "GET, HEAD")])); continue; }
        if !matches!(path_p, "/" | "/index.html" | "/app.js" | "/app.css") && !path_p.starts_with("/api/") {
            let _ = req.respond(json_response(404, &json!({"error": "not found"}), &[])); continue;
        }
        let host_ok = req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case("Host")).is_none_or(|h| {
            let hv = h.value.as_str().trim();
            hv.eq_ignore_ascii_case("[::1]") || hv.starts_with("[::1]:") || matches!(hv.split(':').next().unwrap_or(""), "127.0.0.1" | "localhost")
        });
        if !host_ok { let _ = req.respond(json_response(403, &json!({"error": "forbidden host"}), &[])); continue; }
        if matches!(path_p, "/" | "/index.html") { let _ = req.respond(build_response(200, INDEX_HTML.into(), "text/html; charset=utf-8", &[])); continue; }
        if path_p == "/app.js" { let _ = req.respond(build_response(200, APP_JS.into(), "application/javascript; charset=utf-8", &[])); continue; }
        if path_p == "/app.css" { let _ = req.respond(build_response(200, APP_CSS.into(), "text/css; charset=utf-8", &[])); continue; }
        let qmap = parse_query_map(qs);
        let q_text = |k: &str| qmap.get(k).cloned().unwrap_or_default().trim().to_string();
        let q_int = |k: &str, d: usize, hi: usize| qmap.get(k).and_then(|s| s.parse::<usize>().ok()).unwrap_or(d).clamp(0, hi);
        let force_r = qmap.get("refresh").map(String::as_str) == Some("1");
        let (code, body) = match path_p {
            "/api/config" => (200, json!({"version": VERSION, "demo": demo, "lang": if !env_lang().is_empty() { env_lang().to_string() } else { store.lang.clone() }, "vault_lang": store.lang, "vault": store.vault.display().to_string()})),
            "/api/stats" => { let _ = store.refresh(force_r); match store.stats() { Ok(v) => (200, v), Err(e) => (500, json!({"error": e})) } }
            "/api/pages" => {
                let _ = store.refresh(force_r);
                match store.pages(&q_text("q"), &q_text("tier"), &q_text("status"), &q_text("sort"), q_int("offset", 0, 1_000_000), q_int("limit", 50, MAX_LIST)) {
                    Ok(v) => (200, v), Err(e) => (500, json!({"error": e})),
                }
            }
            "/api/page" => match store.page(&q_text("rel")) { Ok(Some(v)) => (200, v), Ok(None) => (404, json!({"error": "page not found"})), Err(e) => (500, json!({"error": e})) },
            "/api/graph" => match store.neighbors(&q_text("rel")) { Ok(Some(v)) => (200, v), Ok(None) => (404, json!({"error": "page not found"})), Err(e) => (500, json!({"error": e})) },
            "/api/experience" => (200, store.experience()),
            "/api/recalled" => (200, store.recalled()),
            "/api/nightly" => (200, store.nightly(&q_text("lang"))),
            "/api/why" => {
                let (q, ql) = (q_text("q"), q_text("lang"));
                let _ = store.refresh(force_r);
                let eff_lang = if ql.is_empty() { lang_opt } else { Some(ql.as_str()) };
                let exp = why::explain_json(&store.vault, &q, eff_lang);
                (200, json!({"text": why::render_why_text(&exp), "blocks": why::why_blocks(&exp), "pages": why::pages_in_why(&exp), "explanation": exp}))
            }
            _ => (404, json!({"error": "unknown endpoint"})),
        };
        let _ = req.respond(json_response(code, &body, &[]));
    }
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*LEDGER_HEAD_RE, &*CORR_DATE_LINE_RE, &*CANDIDATE_FILE_RE, &*CARD_BULLET_RE, &*WHEN_SPLIT_RE, &*SKILL_WHEN_LINE_RE] { let _ = re.as_str(); }
}
