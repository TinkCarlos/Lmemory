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
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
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

static LEDGER_HEAD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^## (\d{4}-\d{2}-\d{2} \d{2}:\d{2}) · (.*)$").unwrap());
static CORR_DATE_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^- \d{4}-\d{2}-\d{2} ").unwrap());
static CANDIDATE_FILE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}｜(?:纠正候选|Correction candidates)\.md$").unwrap());
static CARD_BULLET_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*[-*]\s*(处境|做法|结果|通用说法|适用于|出处|Situation|Action|Result|Lesson|When|Source)\s*[:：]\s*(.+)$")
        .unwrap()
});
static WHEN_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[;；,，、/|]").unwrap());
static SKILL_WHEN_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^\*\*(?:什么时候用|When to use)\*\*\s*[:：]\s*(.+)$").unwrap());

struct ViewStore {
    vault: PathBuf,
    lang: &'static str,
    refresh_lock: Mutex<Option<Instant>>,
}

impl ViewStore {
    fn new(vault: PathBuf) -> Self {
        let lang = zones::lang(&vault);
        Self {
            vault,
            lang,
            refresh_lock: Mutex::new(None),
        }
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        index::connect(&index::cache_path(&self.vault))
    }

    fn refresh(&self, force: bool) -> Result<index::RefreshStats, String> {
        let mut guard = self.refresh_lock.lock().unwrap();
        if !force {
            if let Some(last) = *guard {
                if last.elapsed() < Duration::from_secs(REFRESH_EVERY_SECS) {
                    return Ok(index::RefreshStats::default());
                }
            }
        }
        let mut con = self.connect().map_err(|e| e.to_string())?;
        let st = index::refresh(&self.vault, &mut con, false).map_err(|e| e.to_string())?;
        *guard = Some(Instant::now());
        Ok(st)
    }

    fn format_mtime(mtime_ns: i64) -> String {
        if mtime_ns <= 0 {
            return String::new();
        }
        let secs = mtime_ns / 1_000_000_000;
        let nsecs = (mtime_ns % 1_000_000_000).max(0) as u32;
        if let Some(dt_utc) = DateTime::<Utc>::from_timestamp(secs, nsecs) {
            let dt_loc: DateTime<Local> = DateTime::from(dt_utc);
            return dt_loc.format("%Y-%m-%d %H:%M").to_string();
        }
        if let chrono::LocalResult::Single(dt_loc) = Local.timestamp_opt(secs, nsecs) {
            return dt_loc.format("%Y-%m-%d %H:%M").to_string();
        }
        String::new()
    }

    fn read_head(&self, rel: &str, max_bytes: usize) -> (BTreeMap<String, String>, String) {
        let p = self.vault.join(rel);
        let Ok(bytes) = fs::read(&p) else {
            return (BTreeMap::new(), String::new());
        };
        let slice = &bytes[..bytes.len().min(max_bytes)];
        let txt = String::from_utf8_lossy(slice);
        let (meta, body) = split_frontmatter(&txt);
        (meta, body.to_string())
    }

    fn kb_reason(&self, con: &Connection, rel: &str) -> String {
        con.query_row(
            "SELECT kb_kind FROM docs_meta WHERE rel = ?1",
            params![rel],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_default()
    }

    fn decorate(&self, con: &Connection, rel: &str, tier: &str, status: &str, mtime_ns: i64, size: i64) -> Value {
        let (meta, body) = self.read_head(rel, 3000);
        let title = meta
            .get("title")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| {
                let h = first_heading(&body);
                if !h.is_empty() {
                    h
                } else {
                    Path::new(rel)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(rel)
                        .to_string()
                }
            });
        json!({
            "rel": rel,
            "title": title,
            "tier": tier,
            "status": status,
            "date": meta.get("date").cloned().unwrap_or_default(),
            "modified": Self::format_mtime(mtime_ns),
            "size": size,
            "kb": self.kb_reason(con, rel)
        })
    }

    fn known_row(&self, con: &Connection, rel: &str) -> Option<(i64, String, String, i64, i64)> {
        con.query_row(
            "SELECT f.rid, d.tier, d.status, f.mtime_ns, f.size
             FROM files f JOIN docs_meta d ON d.rid = f.rid
             WHERE f.rel = ?1",
            params![rel],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()
    }

    fn decorate_known(&self, con: &Connection, rel: &str) -> Value {
        if let Some((_, tier, status, mt, sz)) = self.known_row(con, rel) {
            self.decorate(con, rel, &tier, &status, mt, sz)
        } else {
            let stem = Path::new(rel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(rel);
            json!({
                "rel": rel,
                "title": stem,
                "tier": "",
                "status": ""
            })
        }
    }

    fn stats(&self) -> Result<Value, String> {
        let con = self.connect().map_err(|e| e.to_string())?;
        let total: i64 = con
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))
            .unwrap_or(0);
        let mut tiers = serde_json::Map::new();
        if let Ok(mut stmt) = con.prepare("SELECT tier, COUNT(*) FROM docs_meta GROUP BY tier") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                for (t, c) in rows.flatten() {
                    tiers.insert(t, json!(c));
                }
            }
        }
        let mut statuses = serde_json::Map::new();
        if let Ok(mut stmt) = con.prepare("SELECT status, COUNT(*) FROM docs_meta GROUP BY status") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                for (s, c) in rows.flatten() {
                    statuses.insert(s, json!(c));
                }
            }
        }
        let built: String = con
            .query_row("SELECT v FROM meta WHERE k = 'built_at'", [], |r| r.get(0))
            .unwrap_or_default();
        let edges: i64 = con
            .query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))
            .unwrap_or(0);

        Ok(json!({
            "vault": self.vault.to_string_lossy(),
            "lang": self.lang,
            "pages": total,
            "tiers": tiers,
            "statuses": statuses,
            "edges": edges,
            "indexed_at": built,
            "kb_folders": kb::declared(&self.vault)
        }))
    }

    fn pages(
        &self,
        q_raw: &str,
        tier: &str,
        status: &str,
        sort: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let limit = limit.clamp(1, MAX_LIST);
        let q = q_raw.trim();
        let con = self.connect().map_err(|e| e.to_string())?;

        if !q.is_empty() {
            return Ok(self.search_pages(&con, q, tier, status, offset, limit));
        }

        let want_status = if status == "-" { "" } else { status };
        let order_sql = if sort == "recent" {
            "f.mtime_ns DESC, f.rel ASC"
        } else {
            "f.rel ASC"
        };

        let (total, rows): (usize, Vec<(String, String, String, i64, i64)>) =
            match (!tier.is_empty(), !status.is_empty()) {
                (false, false) => {
                    let t: i64 = con
                        .query_row(
                            "SELECT COUNT(*) FROM files f JOIN docs_meta d ON d.rid = f.rid",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let sql = format!(
                        "SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size
                         FROM files f JOIN docs_meta d ON d.rid = f.rid
                         ORDER BY {order_sql} LIMIT ?1 OFFSET ?2"
                    );
                    let mut st = con.prepare(&sql).map_err(|e| e.to_string())?;
                    let list = st
                        .query_map(params![limit as i64, offset as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })
                        .map_err(|e| e.to_string())?
                        .flatten()
                        .collect();
                    (t as usize, list)
                }
                (true, false) => {
                    let t: i64 = con
                        .query_row(
                            "SELECT COUNT(*) FROM files f JOIN docs_meta d ON d.rid = f.rid WHERE d.tier = ?1",
                            params![tier],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let sql = format!(
                        "SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size
                         FROM files f JOIN docs_meta d ON d.rid = f.rid
                         WHERE d.tier = ?1
                         ORDER BY {order_sql} LIMIT ?2 OFFSET ?3"
                    );
                    let mut st = con.prepare(&sql).map_err(|e| e.to_string())?;
                    let list = st
                        .query_map(params![tier, limit as i64, offset as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })
                        .map_err(|e| e.to_string())?
                        .flatten()
                        .collect();
                    (t as usize, list)
                }
                (false, true) => {
                    let t: i64 = con
                        .query_row(
                            "SELECT COUNT(*) FROM files f JOIN docs_meta d ON d.rid = f.rid WHERE d.status = ?1",
                            params![want_status],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let sql = format!(
                        "SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size
                         FROM files f JOIN docs_meta d ON d.rid = f.rid
                         WHERE d.status = ?1
                         ORDER BY {order_sql} LIMIT ?2 OFFSET ?3"
                    );
                    let mut st = con.prepare(&sql).map_err(|e| e.to_string())?;
                    let list = st
                        .query_map(params![want_status, limit as i64, offset as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })
                        .map_err(|e| e.to_string())?
                        .flatten()
                        .collect();
                    (t as usize, list)
                }
                (true, true) => {
                    let t: i64 = con
                        .query_row(
                            "SELECT COUNT(*) FROM files f JOIN docs_meta d ON d.rid = f.rid WHERE d.tier = ?1 AND d.status = ?2",
                            params![tier, want_status],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let sql = format!(
                        "SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size
                         FROM files f JOIN docs_meta d ON d.rid = f.rid
                         WHERE d.tier = ?1 AND d.status = ?2
                         ORDER BY {order_sql} LIMIT ?3 OFFSET ?4"
                    );
                    let mut st = con.prepare(&sql).map_err(|e| e.to_string())?;
                    let list = st
                        .query_map(
                            params![tier, want_status, limit as i64, offset as i64],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        )
                        .map_err(|e| e.to_string())?
                        .flatten()
                        .collect();
                    (t as usize, list)
                }
            };

        let items: Vec<Value> = rows
            .into_iter()
            .map(|(rel, tr, st, mt, sz)| self.decorate(&con, &rel, &tr, &st, mt, sz))
            .collect();

        Ok(json!({
            "total": total,
            "offset": offset,
            "limit": limit,
            "capped": false,
            "items": items
        }))
    }

    fn search_pages(
        &self,
        con: &Connection,
        q: &str,
        tier: &str,
        status: &str,
        offset: usize,
        limit: usize,
    ) -> Value {
        let mut ordered: Vec<(String, String, String, i64, i64)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let escaped = q
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let like_pat = format!("%{escaped}%");
        if let Ok(mut st) = con.prepare(
            "SELECT f.rel, d.tier, d.status, f.mtime_ns, f.size
             FROM files f JOIN docs_meta d ON d.rid = f.rid
             WHERE LOWER(f.rel) LIKE ?1 ESCAPE '\\' OR LOWER(d.title_raw) LIKE ?1 ESCAPE '\\'
             ORDER BY length(f.rel) ASC, f.rel ASC
             LIMIT ?2",
        ) {
            if let Ok(rows) = st.query_map(params![like_pat, SEARCH_CAP as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            }) {
                for row in rows.flatten() {
                    if seen.insert(row.0.clone()) {
                        ordered.push(row);
                    }
                }
            }
        }

        let all_toks = tokens(q);
        let non_single_cjk: Vec<String> = all_toks
            .iter()
            .filter(|t| !(t.chars().count() == 1 && t.chars().all(is_cjk)))
            .cloned()
            .collect();
        let use_toks = if non_single_cjk.is_empty() {
            all_toks
        } else {
            non_single_cjk
        };
        let fts_parts: Vec<String> = use_toks
            .iter()
            .map(|t| t.replace('"', ""))
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{t}\""))
            .collect();

        if !fts_parts.is_empty() {
            let match_expr = format!("{{title triggers body}} : ({})", fts_parts.join(" OR "));
            if let Ok(mut st) = con.prepare(
                "SELECT d.rel, d.tier, d.status, f.mtime_ns, f.size
                 FROM docs_fts
                 JOIN docs_meta d ON d.rid = docs_fts.rowid
                 JOIN files f ON f.rid = docs_fts.rowid
                 WHERE docs_fts MATCH ?1
                 ORDER BY bm25(docs_fts, 4.0, 4.0, 1.0)
                 LIMIT ?2",
            ) {
                if let Ok(rows) = st.query_map(params![match_expr, SEARCH_CAP as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                }) {
                    for row in rows.flatten() {
                        if seen.insert(row.0.clone()) {
                            ordered.push(row);
                        }
                    }
                }
            }
        }

        let want_status = if status == "-" { "" } else { status };
        let filtered: Vec<(String, String, String, i64, i64)> = ordered
            .into_iter()
            .filter(|(_, tr, st, _, _)| {
                (tier.is_empty() || tr == tier) && (status.is_empty() || st == want_status)
            })
            .collect();

        let total = filtered.len();
        let capped = total >= SEARCH_CAP;
        let items: Vec<Value> = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(rel, tr, st, mt, sz)| self.decorate(con, &rel, &tr, &st, mt, sz))
            .collect();

        json!({
            "total": total,
            "offset": offset,
            "limit": limit,
            "capped": capped,
            "items": items
        })
    }

    fn page(&self, rel: &str) -> Result<Option<Value>, String> {
        if rel.is_empty() {
            return Ok(None);
        }
        let con = self.connect().map_err(|e| e.to_string())?;
        let Some((_rid, tier, status, mtime_ns, size)) = self.known_row(&con, rel) else {
            return Ok(None);
        };

        let full_path = self.vault.join(rel);
        let mut meta = BTreeMap::new();
        let mut body_text = String::new();
        let mut secret = false;

        if let Ok(raw_bytes) = fs::read(&full_path) {
            let slice = &raw_bytes[..raw_bytes.len().min(BODY_MAX)];
            let text = String::from_utf8_lossy(slice);
            let (parsed_meta, _) = split_frontmatter(&text);
            let canon_rel = zones::canon(&self.vault, rel);
            secret = is_secret_page(&canon_rel, &parsed_meta);
            if !secret {
                body_text = redact(&text);
                meta = parsed_meta;
            }
        }

        let mut links_map = serde_json::Map::new();
        if !body_text.is_empty() {
            for target in extract_wikilinks(&body_text) {
                let resolved = associate::resolve_name(&con, &target).unwrap_or_default();
                links_map.insert(target, Value::String(resolved));
            }
        }

        let (origin_why, origin_score): (String, Option<f64>) = con
            .query_row(
                "SELECT why, score FROM origin WHERE rel = ?1",
                params![rel],
                |r| Ok((r.get(0)?, Some(r.get(1)?))),
            )
            .unwrap_or_else(|_| (String::new(), None));
        let kb_cfg = kb::load_kb_config(&self.vault);
        let marked_mine = kb::is_marked_mine(&kb_cfg, rel);

        let (replaces, replaced_by) = associate::supersede_sides(&con, &self.vault, rel);
        let replaces_json: Vec<Value> = replaces
            .iter()
            .map(|r| self.decorate_known(&con, r))
            .collect();
        let replaced_by_json: Vec<Value> = replaced_by
            .iter()
            .map(|r| self.decorate_known(&con, r))
            .collect();

        let title = meta
            .get("title")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| {
                let h = first_heading(&body_text);
                if !h.is_empty() {
                    h
                } else {
                    Path::new(rel)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(rel)
                        .to_string()
                }
            });

        let mut redacted_meta = serde_json::Map::new();
        if !secret {
            for (k, v) in &meta {
                redacted_meta.insert(k.clone(), Value::String(redact(v)));
            }
        }

        Ok(Some(json!({
            "rel": rel,
            "title": title,
            "tier": tier,
            "status": status,
            "date": meta.get("date").cloned().unwrap_or_default(),
            "modified": Self::format_mtime(mtime_ns),
            "size": size,
            "secret": secret,
            "truncated": (size as usize) > BODY_MAX,
            "kb": self.kb_reason(&con, rel),
            "origin": {
                "signals": origin_why,
                "score": origin_score,
                "marked_mine": marked_mine
            },
            "meta": redacted_meta,
            "body": body_text,
            "links": links_map,
            "replaces": replaces_json,
            "replaced_by": replaced_by_json
        })))
    }

    fn neighbors(&self, rel: &str) -> Result<Option<Value>, String> {
        if rel.is_empty() {
            return Ok(None);
        }
        let con = self.connect().map_err(|e| e.to_string())?;
        if self.known_row(&con, rel).is_none() {
            return Ok(None);
        }

        let mut found: HashMap<String, Vec<Value>> = HashMap::new();
        let mut seen_edge: HashSet<(String, String, String)> = HashSet::new();

        let mut add = |other: String, kind: &str, strength: f64, detail: String, direction: &str| {
            if other == rel || other.is_empty() {
                return;
            }
            if !seen_edge.insert((other.clone(), kind.to_string(), direction.to_string())) {
                return;
            }
            let rounded = (strength * 1000.0).round() / 1000.0;
            found.entry(other).or_default().push(json!({
                "kind": kind,
                "strength": rounded,
                "detail": detail,
                "direction": direction
            }));
        };

        // 1. Supersedes
        let (replaces, replaced_by) = associate::supersede_sides(&con, &self.vault, rel);
        for r in replaces {
            add(
                r,
                "supersedes",
                associate::weight_of("supersedes"),
                String::new(),
                "replaces",
            );
        }
        for r in replaced_by {
            add(
                r,
                "supersedes",
                associate::weight_of("supersedes"),
                String::new(),
                "replaced_by",
            );
        }

        // 2. Outgoing wikilinks
        if let Ok(mut st) = con.prepare("SELECT key FROM edges WHERE rel = ?1 AND kind = 'link'") {
            let keys: Vec<String> = st
                .query_map(params![rel], |r| r.get(0))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for k in keys {
                if let Some(target) = associate::resolve_name(&con, &k) {
                    add(
                        target,
                        "link",
                        associate::weight_of("link"),
                        String::new(),
                        "out",
                    );
                }
            }
        }

        // 3. Incoming wikilinks
        if let Ok(mut nst) = con.prepare("SELECT key FROM names WHERE rel = ?1") {
            let my_keys: Vec<String> = nst
                .query_map(params![rel], |r| r.get(0))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for mk in my_keys {
                if let Ok(mut est) = con.prepare(
                    "SELECT DISTINCT rel FROM edges WHERE kind = 'link' AND key = ?1 AND rel <> ?2",
                ) {
                    let srcs: Vec<String> = est
                        .query_map(params![mk, rel], |r| r.get(0))
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .collect();
                    for s in srcs {
                        add(
                            s,
                            "link",
                            associate::weight_of("link"),
                            String::new(),
                            "in",
                        );
                    }
                }
            }
        }

        // 4. Session & day peers
        if let Ok(mut st) =
            con.prepare("SELECT kind, key FROM edges WHERE rel = ?1 AND kind IN ('session', 'day')")
        {
            let sks: Vec<(String, String)> = st
                .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for (kind, key) in sks {
                if let Ok(mut pst) = con.prepare(
                    "SELECT rel FROM edges WHERE kind = ?1 AND key = ?2 AND rel <> ?3 ORDER BY rel",
                ) {
                    let peers: Vec<String> = pst
                        .query_map(params![kind, key, rel], |r| r.get(0))
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .collect();
                    let strength =
                        associate::weight_of(&kind) / (peers.len().max(1) as f64).sqrt();
                    let det = if kind == "day" {
                        key
                    } else {
                        format!("{} pages", peers.len())
                    };
                    for p in peers.into_iter().take(PEER_CAP) {
                        add(p, &kind, strength, det.clone(), "");
                    }
                }
            }
        }

        // 5. Co-citations
        if let Ok(mut st) = con.prepare(
            "SELECT b, w FROM cocite WHERE a = ?1 UNION ALL SELECT a, w FROM cocite WHERE b = ?1",
        ) {
            let pairs: Vec<(String, f64)> = st
                .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for (other, w) in pairs {
                let strength =
                    associate::weight_of("cocite") * (w / associate::COCITE_SAT).min(1.0);
                let det = if (w - w.round()).abs() < 1e-6 {
                    format!("{}×", w.round() as i64)
                } else {
                    format!("{w:.1}×")
                };
                add(other, "cocite", strength, det, "");
            }
        }

        // 6. Shared rare words
        let mut excl = HashSet::new();
        excl.insert(rel.to_string());
        for p in associate::spread(&con, &[(rel.to_string(), 1.0)], &excl, "", NEIGHBOR_CAP) {
            for step in p.via {
                if step.kind == "words" {
                    add(p.rel, "words", p.score, step.words.join(", "), "");
                    break;
                }
            }
        }

        let mut ordered: Vec<(String, Vec<Value>, f64)> = found
            .into_iter()
            .map(|(other_rel, edges)| {
                let max_s = edges
                    .iter()
                    .filter_map(|e| e.get("strength").and_then(|v| v.as_f64()))
                    .fold(0.0_f64, f64::max);
                (other_rel, edges, max_s)
            })
            .collect();

        ordered.sort_by(|a, b| {
            b.2.partial_cmp(&a.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.len().cmp(&a.1.len()))
                .then_with(|| a.0.cmp(&b.0))
        });

        let total = ordered.len();
        let mut nodes = Vec::new();
        for (other_rel, edges, max_s) in ordered.into_iter().take(NEIGHBOR_CAP) {
            let mut info = self.decorate_known(&con, &other_rel);
            if let Some(obj) = info.as_object_mut() {
                obj.insert("edges".to_string(), json!(edges));
                obj.insert("strength".to_string(), json!(max_s));
            }
            nodes.push(info);
        }

        let center = self.decorate_known(&con, rel);
        Ok(Some(json!({
            "center": center,
            "neighbors": nodes,
            "total": total,
            "capped": total > NEIGHBOR_CAP,
            "unused_kinds": []
        })))
    }

    fn experience(&self) -> Value {
        let on = crate::ops::experience_digest_on();
        let digest_max = 30usize;

        #[derive(Default, Clone)]
        struct UsageCounts {
            offered: usize,
            adopted: usize,
            again: usize,
            last_offered: String,
            last_adopted: String,
            last_again: String,
        }

        let mut usage_map: HashMap<String, UsageCounts> = HashMap::new();
        let mut events_raw: Vec<Value> = Vec::new();
        let uses_path = zones::path(&self.vault, "90 系统文件/自动化/经验卡使用记录.jsonl");
        if uses_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&uses_path) {
                let lines: Vec<&str> = raw.lines().collect();
                for line in &lines {
                    let Ok(d) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    let cid = d.get("card").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let kind = d.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let at: String = d
                        .get("at")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(19)
                        .collect();
                    if !cid.is_empty() {
                        let u = usage_map.entry(cid.clone()).or_default();
                        match kind.as_str() {
                            "offered" => {
                                u.offered += 1;
                                if at > u.last_offered {
                                    u.last_offered = at.clone();
                                }
                            }
                            "adopted" => {
                                u.adopted += 1;
                                if at > u.last_adopted {
                                    u.last_adopted = at.clone();
                                }
                            }
                            "again" => {
                                u.again += 1;
                                if at > u.last_again {
                                    u.last_again = at.clone();
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let tail_start = lines.len().saturating_sub(400);
                for line in &lines[tail_start..] {
                    if let Ok(d) = serde_json::from_str::<Value>(line) {
                        let at: String = d
                            .get("at")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .chars()
                            .take(19)
                            .collect();
                        let session: String = d
                            .get("session")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .chars()
                            .take(40)
                            .collect();
                        events_raw.push(json!({
                            "at": at,
                            "card": d.get("card").and_then(|v| v.as_str()).unwrap_or(""),
                            "kind": d.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
                            "why": redact(d.get("why").and_then(|v| v.as_str()).unwrap_or("")),
                            "session": session
                        }));
                    }
                }
                events_raw.sort_by(|a, b| {
                    let ta = a.get("at").and_then(|v| v.as_str()).unwrap_or("");
                    let tb = b.get("at").and_then(|v| v.as_str()).unwrap_or("");
                    tb.cmp(ta)
                });
                events_raw.truncate(30);
            }
        }

        // Load experience cards
        struct ParsedCard {
            id: String,
            rel: String,
            title: String,
            lesson: String,
            when: Vec<String>,
            status: String,
            date: String,
            adopted_at: String,
            source: String,
        }

        let mut raw_cards: Vec<ParsedCard> = Vec::new();
        let card_dir = zones::path(&self.vault, "02 经验与方法/经验卡");
        if card_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&card_dir) {
                let mut files: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
                    .collect();
                files.sort();
                for p in files {
                    let Ok(raw) = fs::read_to_string(&p) else {
                        continue;
                    };
                    let (meta, body) = split_frontmatter(&raw);
                    if meta.get("type").map(String::as_str) != Some("experience-card") {
                        continue;
                    }
                    let status = meta
                        .get("status")
                        .map(|s| s.to_lowercase())
                        .unwrap_or_default();
                    if DEAD_STATUSES.contains(&status.as_str()) {
                        continue;
                    }
                    let mut fields: HashMap<&str, String> = HashMap::new();
                    for ln in body.lines() {
                        if let Some(caps) = CARD_BULLET_RE.captures(ln) {
                            let k = match caps[1].to_lowercase().as_str() {
                                "lesson" | "通用说法" => "lesson",
                                "when" | "适用于" => "when",
                                "source" | "出处" => "source",
                                _ => "",
                            };
                            if !k.is_empty() {
                                fields
                                    .entry(k)
                                    .or_insert_with(|| caps[2].trim().to_string());
                            }
                        }
                    }
                    let fname = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let id = meta.get("card_id").cloned().unwrap_or_else(|| {
                        let mut h = Sha1::new();
                        h.update(fname.as_bytes());
                        format!("E{}", &hex::encode(h.finalize())[..4])
                    });
                    let rel = p
                        .strip_prefix(&self.vault)
                        .map(|rp| rp.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    let title = meta
                        .get("title")
                        .cloned()
                        .unwrap_or_else(|| fname.trim_end_matches(".md").to_string())
                        .trim_start_matches("经验｜")
                        .trim_start_matches("Lesson: ")
                        .to_string();
                    let when_str = meta
                        .get("when")
                        .cloned()
                        .or_else(|| fields.get("when").cloned())
                        .unwrap_or_default();
                    let when: Vec<String> = WHEN_SPLIT_RE
                        .split(&when_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect();
                    let source = meta
                        .get("source_ref")
                        .cloned()
                        .or_else(|| fields.get("source").cloned())
                        .unwrap_or_default();
                    raw_cards.push(ParsedCard {
                        id,
                        rel,
                        title,
                        lesson: fields.get("lesson").cloned().unwrap_or_default(),
                        when,
                        status,
                        date: meta.get("date").cloned().unwrap_or_default(),
                        adopted_at: meta.get("adopted_at").cloned().unwrap_or_default(),
                        source: redact(&source),
                    });
                }
            }
        }

        let settings = vault_settings(&self.vault);
        let hot_days: i64 = settings
            .get("hot_days")
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);
        let cold_cutoff = (Local::now().date_naive() - chrono::Duration::days(hot_days))
            .format("%Y-%m-%d")
            .to_string();

        let card_rank_key = |c: &ParsedCard| {
            let u = usage_map.get(&c.id).cloned().unwrap_or_default();
            let adopted_ts = [&u.last_adopted, &u.last_again, &c.adopted_at]
                .into_iter()
                .max()
                .cloned()
                .unwrap_or_default();
            let last_touch_day: String = [&adopted_ts, &c.date, &u.last_offered]
                .into_iter()
                .map(|s| s.chars().take(10).collect::<String>())
                .max()
                .unwrap_or_default();
            let warm = last_touch_day.is_empty() || last_touch_day >= cold_cutoff;
            let has_adopted = !adopted_ts.is_empty();
            let not_ignored = has_adopted || u.offered < 3;
            let is_active = c.status == "active";
            let fresh: String = [&c.date, &u.last_offered.chars().take(10).collect::<String>()]
                .into_iter()
                .max()
                .cloned()
                .unwrap_or_default();
            (
                warm,
                has_adopted,
                adopted_ts,
                not_ignored,
                u.offered,
                is_active,
                fresh,
                c.rel.clone(),
            )
        };

        raw_cards.sort_by(|a, b| card_rank_key(b).cmp(&card_rank_key(a)));

        let cards_json: Vec<Value> = raw_cards
            .into_iter()
            .enumerate()
            .map(|(idx, c)| {
                let u = usage_map.get(&c.id).cloned().unwrap_or_default();
                json!({
                    "id": c.id,
                    "rel": c.rel,
                    "title": c.title,
                    "lesson": c.lesson,
                    "when": c.when,
                    "status": c.status,
                    "date": c.date,
                    "source": c.source,
                    "offered": u.offered,
                    "adopted": u.adopted,
                    "again": u.again,
                    "last_offered": u.last_offered,
                    "last_adopted": u.last_adopted,
                    "last_again": u.last_again,
                    "rank": idx + 1,
                    "in_digest": idx < digest_max
                })
            })
            .collect();

        // Load skills & drafts
        let skills_on = on && env_flag_on("LMEMORY_SKILLS", true);
        let mut drafts_json = Vec::new();
        let mut skills_json = Vec::new();
        let sk_dir = self.vault.join(zones::skills_rel(&self.vault));
        if sk_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&sk_dir) {
                let mut sfiles: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
                    .collect();
                sfiles.sort();
                for p in sfiles {
                    let Ok(raw) = fs::read_to_string(&p) else {
                        continue;
                    };
                    let (meta, body) = split_frontmatter(&raw);
                    if meta.get("type").map(String::as_str) != Some("lmemory-skill") {
                        continue;
                    }
                    let status = meta
                        .get("status")
                        .map(|s| s.to_lowercase())
                        .unwrap_or_else(|| "draft".to_string());
                    if DEAD_STATUSES.contains(&status.as_str()) {
                        continue;
                    }
                    let fname = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let sid = meta.get("skill_id").cloned().unwrap_or_else(|| {
                        let mut h = Sha1::new();
                        h.update(fname.as_bytes());
                        format!("S{}", &hex::encode(h.finalize())[..4])
                    });
                    let rel = p
                        .strip_prefix(&self.vault)
                        .map(|rp| rp.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    let name = meta
                        .get("title")
                        .cloned()
                        .unwrap_or_else(|| fname.trim_end_matches(".md").to_string())
                        .trim_start_matches("技能｜")
                        .trim_start_matches("Skill: ")
                        .to_string();
                    let use_when = meta
                        .get("use_when")
                        .cloned()
                        .or_else(|| {
                            SKILL_WHEN_LINE_RE
                                .captures(body)
                                .map(|c| c[1].trim().to_string())
                        })
                        .unwrap_or_default();
                    let u = usage_map.get(&sid).cloned().unwrap_or_default();
                    let item = json!({
                        "id": sid,
                        "rel": rel,
                        "title": name,
                        "use_when": use_when,
                        "status": if status == "active" { "active" } else { "draft" },
                        "drafted": meta.get("drafted").cloned().unwrap_or_default(),
                        "promoted": meta.get("promoted").cloned().unwrap_or_default(),
                        "offered": u.offered,
                        "adopted": u.adopted,
                        "last_adopted": u.last_adopted,
                        "path": rel
                    });
                    if status == "active" {
                        skills_json.push(item);
                    } else {
                        drafts_json.push(item);
                    }
                }
            }
        }

        json!({
            "on": on,
            "digest_max": digest_max,
            "cards": cards_json,
            "events": events_raw,
            "skills_on": skills_on,
            "drafts": drafts_json,
            "skills": skills_json
        })
    }

    fn recalled(&self) -> Value {
        let on = capture::prompt_routes_enabled();
        let index_on = capture::standing_index_enabled();
        let path = state_dir().join("recalled.jsonl");
        if !path.is_file() {
            return json!({
                "on": on,
                "index_on": index_on,
                "rows": [],
                "file": path.to_string_lossy()
            });
        }
        let raw = fs::read_to_string(&path).unwrap_or_default();
        let all_lines: Vec<&str> = raw.lines().collect();
        let start = all_lines.len().saturating_sub(2000);
        let mut rows = Vec::new();
        for line in &all_lines[start..] {
            let Ok(d) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(pg) = d.get("page").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let ts: String = d
                .get("ts")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(20)
                .collect();
            let sid: String = d
                .get("session")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(8)
                .collect();
            let notes: Vec<Value> = d
                .get("notes")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter(|x| x.is_array())
                .cloned()
                .collect();
            rows.push((
                ts.clone(),
                json!({
                    "ts": ts,
                    "agent": d.get("agent").and_then(|v| v.as_str()).unwrap_or(""),
                    "session": sid,
                    "route": d.get("route").and_then(|v| v.as_str()).unwrap_or(""),
                    "word": redact(d.get("word").and_then(|v| v.as_str()).unwrap_or("")),
                    "sentence": redact(d.get("sentence").and_then(|v| v.as_str()).unwrap_or("")),
                    "page": zones::real(&self.vault, pg),
                    "notes": notes
                }),
            ));
        }
        let total = rows.len();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        let top50: Vec<Value> = rows.into_iter().take(50).map(|(_, v)| v).collect();
        json!({
            "on": on,
            "index_on": index_on,
            "rows": top50,
            "total": total,
            "file": path.to_string_lossy()
        })
    }

    fn parse_nightly_report(text: &str, translate_en: bool) -> Value {
        let (meta, body) = split_frontmatter(text);
        let mut steps = Vec::new();
        let mut notes = Vec::new();
        for line in body.lines() {
            let s = line.trim();
            if s.starts_with('|')
                && !s.starts_with("| 步骤")
                && !s.starts_with("|---")
                && !s.starts_with("| step")
                && !s.starts_with("| Step")
            {
                let cells: Vec<&str> = s.trim_matches('|').split('|').map(str::trim).collect();
                if cells.len() >= 5 {
                    let calls = if translate_en {
                        translate_nightly_line(cells[2])
                    } else {
                        cells[2].to_string()
                    };
                    let reason = if translate_en {
                        translate_nightly_line(cells[4])
                    } else {
                        cells[4].to_string()
                    };
                    steps.push(json!({
                        "step": cells[0],
                        "state": cells[1],
                        "calls": calls,
                        "seconds": cells[3],
                        "reason": reason
                    }));
                }
            } else if !s.is_empty()
                && !s.starts_with('#')
                && !s.starts_with('|')
                && !s.starts_with("---")
                && !s.starts_with("机器生成")
                && !s.starts_with("结果：")
            {
                notes.push(if translate_en {
                    translate_nightly_line(s)
                } else {
                    s.to_string()
                });
            }
        }
        json!({
            "at": meta.get("nightly_at").cloned().unwrap_or_default(),
            "state": meta.get("nightly").cloned().unwrap_or_default(),
            "lane": meta.get("lane").cloned().unwrap_or_default(),
            "steps": steps,
            "notes": notes
        })
    }

    fn git_stdout(&self, args: &[&str]) -> String {
        Command::new("git")
            .arg("-C")
            .arg(&self.vault)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default()
    }

    fn nightly(&self, lang: &str) -> Value {
        let tr_en = lang == "en";
        let report_rel_default = "90 系统文件/自动化/夜间维护.md";
        let report_path = zones::path(&self.vault, report_rel_default);
        let has_git = self.vault.join(".git").exists();

        let mut report_val = Value::Null;
        let mut history = Vec::new();
        let mut off_list = Vec::new();

        if report_path.is_file() {
            let cur_txt = fs::read_to_string(&report_path).unwrap_or_default();
            let rep = Self::parse_nightly_report(&cur_txt, tr_en);
            if let Some(steps) = rep.get("steps").and_then(|v| v.as_array()) {
                for s in steps {
                    let st = s.get("state").and_then(|v| v.as_str()).unwrap_or("");
                    if matches!(st, "off" | "skipped" | "failed" | "partial" | "missing") {
                        off_list.push(json!({
                            "step": s.get("step").and_then(|v| v.as_str()).unwrap_or(""),
                            "state": st,
                            "reason": s.get("reason").and_then(|v| v.as_str()).unwrap_or("")
                        }));
                    }
                }
            }
            let cur_at = rep
                .get("at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            report_val = rep;

            if has_git {
                let real_rel = zones::real(&self.vault, report_rel_default);
                let mut seen_at: HashSet<String> = HashSet::new();
                if !cur_at.is_empty() {
                    seen_at.insert(cur_at);
                }
                let commits = self.git_stdout(&["log", "-n18", "--format=%H", "--", &real_rel]);
                for sha in commits.split_whitespace() {
                    if history.len() >= 6 {
                        break;
                    }
                    let old_txt = self.git_stdout(&["show", &format!("{sha}:{real_rel}")]);
                    if old_txt.is_empty() {
                        continue;
                    }
                    let old_rep = Self::parse_nightly_report(&old_txt, tr_en);
                    let oat = old_rep
                        .get("at")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !oat.is_empty() && seen_at.insert(oat) {
                        history.push(old_rep);
                    }
                }
            }
        }

        // Change ledger runs
        let mut runs_vec: Vec<Value> = Vec::new();
        let ledger_path = zones::path(&self.vault, "90 系统文件/自动化/记忆变更记录.md");
        if ledger_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&ledger_path) {
                let mut cur_run: Option<(String, String, usize, usize, usize, Vec<String>)> = None;
                for line in raw.lines() {
                    if let Some(caps) = LEDGER_HEAD_RE.captures(line) {
                        if let Some((at, title, add_c, sup_c, rem_c, lns)) = cur_run.take() {
                            runs_vec.push(json!({
                                "at": at,
                                "title": title,
                                "added": add_c,
                                "superseded": sup_c,
                                "removed": rem_c,
                                "lines": lns
                            }));
                        }
                        cur_run = Some((
                            caps[1].to_string(),
                            caps[2].to_string(),
                            0,
                            0,
                            0,
                            Vec::new(),
                        ));
                    } else if let Some((_, _, ref mut add_c, ref mut sup_c, ref mut rem_c, ref mut lns)) =
                        cur_run
                    {
                        if !line.trim().is_empty() {
                            let red = redact(line.trim_end());
                            let s = red.trim_start();
                            if s.starts_with("- 新增") {
                                *add_c += 1;
                            } else if s.starts_with("- 取代") {
                                *sup_c += 1;
                            } else if s.starts_with("- 删除") {
                                *rem_c += 1;
                            }
                            lns.push(if tr_en {
                                translate_nightly_line(&red)
                            } else {
                                red
                            });
                        }
                    }
                }
                if let Some((at, title, add_c, sup_c, rem_c, lns)) = cur_run {
                    runs_vec.push(json!({
                        "at": at,
                        "title": title,
                        "added": add_c,
                        "superseded": sup_c,
                        "removed": rem_c,
                        "lines": lns
                    }));
                }
            }
        }
        runs_vec.reverse();
        runs_vec.truncate(10);

        // Corrections log
        let mut corrections = Vec::new();
        let corr_path = zones::path(&self.vault, "90 系统文件/Agent记忆/纠错与取代记录.md");
        if corr_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&corr_path) {
                let mut matched: Vec<String> = raw
                    .lines()
                    .filter(|l| CORR_DATE_LINE_RE.is_match(l))
                    .map(|l| redact(l.trim()))
                    .collect();
                matched.reverse();
                matched.truncate(10);
                corrections = matched;
            }
        }

        // Learned triggers
        let mut learned_count = 0usize;
        let mut learned_recent = Vec::new();
        let learned_path = zones::path(&self.vault, "90 系统文件/自动化/下意识触发词-自学习.psv");
        if learned_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&learned_path) {
                let valid: Vec<&str> = raw
                    .lines()
                    .filter(|l| {
                        let s = l.trim();
                        !s.is_empty() && !s.starts_with('#') && s.contains('|')
                    })
                    .collect();
                learned_count = valid.len();
                for &ln in valid.iter().rev().take(10) {
                    if let Some((pg, q)) = ln.split_once('|') {
                        learned_recent.push(json!({
                            "page": pg.trim(),
                            "query": redact(q.trim())
                        }));
                    }
                }
            }
        }

        // Pending correction candidates
        let mut pending_candidates = 0usize;
        let sess_dir = zones::path(&self.vault, "05 时间日志/会话摘录");
        if sess_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&sess_dir) {
                for entry in rd.flatten() {
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if CANDIDATE_FILE_RE.is_match(&fname) {
                        if let Ok(txt) = fs::read_to_string(entry.path()) {
                            pending_candidates += txt
                                .lines()
                                .filter(|l| {
                                    l.starts_with("- ")
                                        && (l.contains("待下次蒸馏判定")
                                            || l.contains("pending the next distill"))
                                })
                                .count();
                        }
                    }
                }
            }
        }

        json!({
            "report": report_val,
            "history": history,
            "runs": runs_vec,
            "corrections": corrections,
            "learned": {
                "count": learned_count,
                "recent": learned_recent
            },
            "off": off_list,
            "pending_candidates": pending_candidates,
            "git": has_git
        })
    }
}

fn translate_nightly_line(line: &str) -> String {
    let s = line.replace("<会同步到别处的文件夹>", "<a folder that syncs elsewhere>");
    if let Some(rest) = s.strip_prefix("会话导入没开（").and_then(|r| r.strip_suffix(" 开启）")) {
        return format!("session import is off (switch it on with {rest})");
    }
    if let Some(rest) = s
        .strip_prefix("备份没开（")
        .and_then(|r| r.strip_suffix(" 开启）"))
    {
        return format!("backup is off (switch it on with {rest})");
    }
    if s.starts_with("claude-mem 导入没开") {
        if let Some((_, inside)) = s.split_once('（') {
            let cmd = inside.trim_end_matches(" 开启）").trim_end_matches('）');
            return format!("claude-mem import is off, or claude-mem is not on this machine ({cmd})");
        }
    }
    if s.ends_with(" 字") && s.contains(" 次 / ") {
        return s.replace(" 次 / ", " calls / ").replace(" 字", " chars");
    }
    if s.ends_with(" tokens") && s.contains(" 次 / ") {
        return s.replace(" 次 / ", " calls / ").replace(" 字 / ", " chars / ");
    }
    if let Some(rest) = s.strip_prefix("- 新增 ") {
        return format!("- Added {}", rest.replace("（会话 ", " (session ").trim_end_matches('）').to_string() + ")");
    }
    if let Some(rest) = s.strip_prefix("- 取代 ") {
        if let Some((pair, _)) = rest.split_once('（') {
            return format!("- Replaced {pair} (everything decided on that page was later changed)");
        }
    }
    if let Some(rest) = s.strip_prefix("- 删除 ") {
        if let Some((target, _)) = rest.split_once('（') {
            return format!("- Deleted {target} (marked not to keep, a headless call, or fully contained in another session)");
        }
    }
    s
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_map(query_str: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query_str.split('&').take(20) {
        if pair.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_decode(k_raw);
        let v: String = percent_decode(v_raw)
            .chars()
            .take(MAX_QUERY_PARAM_CHARS)
            .collect();
        map.entry(k).or_insert(v);
    }
    map
}

fn build_response(status: u16, body: Vec<u8>, content_type: &str, extra_headers: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut resp = Response::from_data(body).with_status_code(StatusCode(status));
    let base_headers = [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
        ("Content-Security-Policy", CSP_VALUE),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
    ];
    for (k, v) in base_headers.iter().chain(extra_headers.iter()) {
        if let Ok(h) = Header::from_bytes(*k, *v) {
            resp = resp.with_header(h);
        }
    }
    resp
}

fn json_response(status: u16, val: &Value, extra_headers: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    build_response(status, bytes, "application/json; charset=utf-8", extra_headers)
}

fn open_in_default_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn cli_view(
    vault_opt: Option<&Path>,
    port: u16,
    open_browser: bool,
    demo: bool,
    verbose: bool,
    lang_arg: Option<&str>,
) -> i32 {
    let mut temp_demo_root: Option<PathBuf> = None;
    let resolved_vault = if demo {
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let tmp = env::temp_dir().join(format!("lmemory-view-demo-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        env::set_var("LMEMORY_NO_QUERY_LOG", "1");
        env::set_var("LMEMORY_CACHE_DIR", tmp.join("cache"));
        env::set_var("LMEMORY_STATE_DIR", tmp.join("state"));
        let demo_lang = match lang_arg {
            Some("zh") => "zh",
            Some("en") => "en",
            _ => env_lang(),
        };
        let v = demo::build_viewer_sample_vault(&tmp, demo_lang);
        temp_demo_root = Some(tmp);
        Some(v)
    } else {
        vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None))
    };

    let Some(vault) = resolved_vault else {
        eprintln!("set LMEMORY_VAULT to your memory folder (or pass --vault), or run `lmemory view --demo`");
        return 2;
    };
    if !vault.is_dir() {
        eprintln!("memory folder not found: {}", vault.display());
        if let Some(tmp) = temp_demo_root {
            let _ = fs::remove_dir_all(tmp);
        }
        return 1;
    }

    let store = Arc::new(ViewStore::new(vault.clone()));
    let t0 = Instant::now();
    eprintln!("indexing {} …", vault.display());
    match store.refresh(true) {
        Ok(st) => {
            eprintln!(
                "indexed {} pages in {:.1}s",
                st.docs,
                t0.elapsed().as_secs_f64()
            );
        }
        Err(e) => {
            eprintln!("index failed: {e}");
            if let Some(tmp) = temp_demo_root {
                let _ = fs::remove_dir_all(tmp);
            }
            return 1;
        }
    }

    let server = match Server::http((BIND_HOST, port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot listen on {BIND_HOST}:{port}: {e}");
            if let Some(tmp) = temp_demo_root {
                let _ = fs::remove_dir_all(tmp);
            }
            return 1;
        }
    };

    let bound_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    let url = format!("http://{BIND_HOST}:{bound_port}/");

    let stop_flag = Arc::new(AtomicBool::new(false));
    {
        let bg_store = Arc::clone(&store);
        let bg_stop = Arc::clone(&stop_flag);
        thread::spawn(move || {
            while !bg_stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(REFRESH_EVERY_SECS));
                if bg_stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = bg_store.refresh(true);
            }
        });
    }

    println!("Lmemory view: {url}");
    if demo {
        println!("read only, this machine only; Ctrl-C to stop (demo memory, deleted on exit)");
    } else {
        println!("read only, this machine only; Ctrl-C to stop");
    }
    let _ = io::stdout().flush();

    if open_browser {
        open_in_default_browser(&url);
    }

    let allowed_hosts = [
        format!("127.0.0.1:{bound_port}"),
        format!("localhost:{bound_port}"),
        format!("[::1]:{bound_port}"),
    ];

    for req in server.incoming_requests() {
        let method = req.method().clone();
        let raw_url = req.url().to_string();
        if verbose {
            eprintln!(
                "{} {} {}",
                req.remote_addr()
                    .map(|a| a.ip().to_string())
                    .unwrap_or_default(),
                method,
                raw_url
            );
        }

        if method != Method::Get && method != Method::Head {
            let resp = json_response(
                405,
                &json!({ "error": "this page is read only" }),
                &[("Allow", "GET, HEAD"), ("Connection", "close")],
            );
            let _ = req.respond(resp);
            continue;
        }

        let host_hdr = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Host"))
            .map(|h| h.value.as_str().trim().to_lowercase())
            .unwrap_or_default();
        if !allowed_hosts.iter().any(|ah| ah == &host_hdr) {
            let resp = json_response(403, &json!({ "error": "unexpected Host header" }), &[]);
            let _ = req.respond(resp);
            continue;
        }

        let (path_part, query_part) = raw_url.split_once('?').unwrap_or((&raw_url, ""));
        let path = if path_part.is_empty() { "/" } else { path_part };

        if path == "/" {
            let _ = req.respond(build_response(
                200,
                INDEX_HTML.to_vec(),
                "text/html; charset=utf-8",
                &[],
            ));
            continue;
        }
        if path == "/app.js" {
            let _ = req.respond(build_response(
                200,
                APP_JS.to_vec(),
                "text/javascript; charset=utf-8",
                &[],
            ));
            continue;
        }
        if path == "/app.css" {
            let _ = req.respond(build_response(
                200,
                APP_CSS.to_vec(),
                "text/css; charset=utf-8",
                &[],
            ));
            continue;
        }
        if path == "/favicon.ico" {
            let _ = req.respond(build_response(204, Vec::new(), "image/x-icon", &[]));
            continue;
        }
        if !path.starts_with("/api/") {
            let _ = req.respond(json_response(404, &json!({ "error": "not found" }), &[]));
            continue;
        }

        let qmap = parse_query_map(query_part);
        let q_text = |k: &str| -> String { qmap.get(k).cloned().unwrap_or_default() };
        let q_num = |k: &str, default_val: usize| -> usize {
            qmap.get(k)
                .and_then(|s| s.parse::<isize>().ok())
                .map(|n| n.max(0) as usize)
                .unwrap_or(default_val)
        };

        let (status_code, body_val) = match path {
            "/api/config" => (
                200,
                json!({
                    "version": VERSION,
                    "lang": store.lang,
                    "vault": if demo { "sample memory".to_string() } else { store.vault.to_string_lossy().to_string() },
                    "demo": demo,
                    "read_only": true,
                    "refresh_every": REFRESH_EVERY_SECS as f64
                }),
            ),
            "/api/stats" => match store.stats() {
                Ok(v) => (200, v),
                Err(e) => (500, json!({ "error": e })),
            },
            "/api/pages" => {
                let sort = if q_text("sort") == "recent" {
                    "recent"
                } else {
                    "path"
                };
                match store.pages(
                    &q_text("q"),
                    &q_text("tier"),
                    &q_text("status"),
                    sort,
                    q_num("offset", 0),
                    q_num("limit", 50).min(MAX_LIST),
                ) {
                    Ok(v) => (200, v),
                    Err(e) => (500, json!({ "error": e })),
                }
            }
            "/api/page" => match store.page(&q_text("rel")) {
                Ok(Some(v)) => (200, v),
                Ok(None) => (404, json!({ "error": "no such page in this memory" })),
                Err(e) => (500, json!({ "error": e })),
            },
            "/api/graph" => match store.neighbors(&q_text("rel")) {
                Ok(Some(v)) => (200, v),
                Ok(None) => (404, json!({ "error": "no such page in this memory" })),
                Err(e) => (500, json!({ "error": e })),
            },
            "/api/experience" => (200, store.experience()),
            "/api/recalled" => (200, store.recalled()),
            "/api/nightly" => {
                let l = if q_text("lang") == "en" { "en" } else { "" };
                (200, store.nightly(l))
            }
            "/api/why" => {
                let lang_param = match q_text("lang").as_str() {
                    "en" => Some("en"),
                    "zh" => Some("zh"),
                    _ => None,
                };
                let exp = why::explain_json(&store.vault, &q_text("q"), lang_param);
                let blocks = why::why_blocks(&exp);
                let text = why::render_why_text(&exp);
                let pages = why::pages_in_why(&exp);
                (
                    200,
                    json!({
                        "explanation": exp,
                        "blocks": blocks,
                        "text": text,
                        "pages": pages
                    }),
                )
            }
            _ => (404, json!({ "error": "not found" })),
        };

        let _ = req.respond(json_response(status_code, &body_val, &[]));
    }

    stop_flag.store(true, Ordering::Relaxed);
    if let Some(tmp) = temp_demo_root {
        let _ = fs::remove_dir_all(tmp);
    }
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*LEDGER_HEAD_RE,
        &*CORR_DATE_LINE_RE,
        &*CANDIDATE_FILE_RE,
        &*CARD_BULLET_RE,
        &*WHEN_SPLIT_RE,
        &*SKILL_WHEN_LINE_RE,
    ] {
        let _ = re.as_str();
    }
}
