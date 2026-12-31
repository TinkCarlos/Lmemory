use crate::config::{cache_dir, state_dir};
use crate::embed;
use crate::kb::{classify_page, kb_auto_on, read_kb_config};
use crate::markdown::{
    extract_facts_from_page, extract_how, extract_wikilinks, first_heading, parse_page_passages,
    parse_page_turns, split_frontmatter, tier_of, ExtractedFact, ParsedPassage, ParsedTurn,
};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{compact_norm, fts_token_stream, subword_tokens, tokens};
use crate::zones::{self, ZoneTable};
use chrono::Utc;
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const SCHEMA_VERSION: &str = "recall-rust-v6";

#[derive(Debug, Clone, Serialize, Default)]
pub struct RefreshStats {
    pub cache: String,
    pub built_at: String,
    pub tiers: BTreeMap<String, usize>,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub docs: usize,
}

pub fn vault_hash12(vault: &Path) -> String {
    let canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let mut h = Sha1::new();
    h.update(format!("{SCHEMA_VERSION}:{}", canon.display()).as_bytes());
    hex::encode(h.finalize())[..12].to_string()
}

pub fn legacy_vault_sha12(vault: &Path) -> String {
    let canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let mut h = Sha1::new();
    h.update(canon.to_string_lossy().as_bytes());
    hex::encode(h.finalize())[..12].to_string()
}

pub fn cache_path(vault: &Path) -> PathBuf {
    cache_dir().join(format!("recall-{}.sqlite", vault_hash12(vault)))
}

fn sha1_hex16(s: &str) -> String {
    let mut h = Sha1::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(e, msg) => {
            matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                || msg.as_deref().is_some_and(|m| {
                    let l = m.to_lowercase();
                    l.contains("locked") || l.contains("busy")
                })
        }
        other => {
            let l = other.to_string().to_lowercase();
            l.contains("locked") || l.contains("busy")
        }
    }
}

pub(crate) const VECTOR_ROWS: &str = "SELECT e.unit_id,e.rid,e.vec,p.unit_kind,p.turn_idx,e.model,e.dim
    FROM embeddings e JOIN passages p ON p.passage_id=e.unit_id AND p.rid=e.rid
    WHERE e.unit_kind='passage'
    UNION ALL SELECT e.unit_id,e.rid,e.vec,e.unit_kind,t.turn_idx,e.model,e.dim
    FROM embeddings e JOIN turns t ON t.turn_id=e.unit_id AND t.rid=e.rid
    WHERE e.unit_kind IN ('lead','question')";

// TEMP is private to one MCP connection. data_version covers other writers;
// total_changes covers commits made by this connection during refresh.
pub(crate) fn warm_vectors(con: &Connection, stamp: &mut Option<(i64, u64)>) -> rusqlite::Result<()> {
    let version = con.query_row("PRAGMA main.data_version", [], |r| r.get::<_, i64>(0))?;
    if *stamp == Some((version, con.total_changes())) { return Ok(()); }
    *stamp = None;
    con.execute_batch("DROP TABLE IF EXISTS temp.hot_vectors")?;
    if !embed::embed_enabled() { return Ok(()); }
    let bytes: i64 = con.query_row("SELECT coalesce(sum(length(vec)+64),0) FROM embeddings WHERE unit_kind<>'ask'", [], |r| r.get(0))?;
    if bytes > 0 && bytes <= 64 * 1024 * 1024 {
        con.execute_batch(&format!("CREATE TEMP TABLE hot_vectors AS {VECTOR_ROWS}"))?;
    }
    *stamp = Some((version, con.total_changes()));
    Ok(())
}

fn connect_once(db_path: &Path) -> rusqlite::Result<Connection> {
    let con = Connection::open(db_path)?;
    con.busy_timeout(std::time::Duration::from_millis(15_000))?;
    let cur_mode: String = con.query_row("PRAGMA journal_mode;", [], |r| r.get(0)).unwrap_or_default();
    if !cur_mode.eq_ignore_ascii_case("wal") {
        con.execute_batch("PRAGMA journal_mode = WAL;")?;
    }
    con.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY;")?;
    ensure_schema(&con)?;
    Ok(con)
}

pub fn connect(db_path: &Path) -> rusqlite::Result<Connection> {
    if let Some(p) = db_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut attempt = 0u64;
    loop {
        match connect_once(db_path) {
            Ok(con) => return Ok(con),
            Err(err) if is_sqlite_busy(&err) && attempt < 4 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100 * attempt));
            }
            Err(err) => return Err(err),
        }
    }
}

pub(crate) fn preview_snapshot(vault: &Path) -> rusqlite::Result<Connection> {
    let mut con = Connection::open_in_memory()?;
    con.execute_batch("PRAGMA temp_store = MEMORY;")?;
    ensure_schema(&con)?;
    refresh_with_embed(vault, &mut con, false, false)?;
    Ok(con)
}

fn schema_version_matches(con: &Connection) -> rusqlite::Result<bool> {
    let has_meta: Option<String> = con
        .query_row("SELECT name FROM sqlite_master WHERE type='table' AND name='meta'", [], |r| r.get(0))
        .optional()?;
    if has_meta.is_some() {
        let v: Option<String> = con.query_row("SELECT v FROM meta WHERE k='schema'", [], |r| r.get(0)).optional()?;
        return Ok(v.as_deref() == Some(SCHEMA_VERSION));
    }
    Ok(false)
}

/// Zero-FK SQLite schema (`recall-rust-v6`) with passages, subwords FTS5, and quantized embeddings.
fn ensure_schema(con: &Connection) -> rusqlite::Result<()> {
    const INPUTS: &str = "CREATE TABLE IF NOT EXISTS doc_inputs (
        rel TEXT PRIMARY KEY, signature INTEGER NOT NULL, valid_from TEXT NOT NULL, invalid_at TEXT NOT NULL)";
    if schema_version_matches(con)? {
        // Upgrade a pre-index v6 cache once. Normal opens remain read-only here.
        if !con.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_names_rel')", [], |r| r.get::<_, bool>(0))? {
            con.execute_batch("CREATE INDEX IF NOT EXISTS idx_names_rel ON names(rel)")?;
        }
        con.execute_batch(INPUTS)?;
        return Ok(());
    }
    con.execute_batch("BEGIN IMMEDIATE;")?;
    let init_res: rusqlite::Result<()> = (|| {
        if schema_version_matches(con)? {
            return Ok(());
        }
        for tbl in [
            "meta", "files", "doc_inputs", "docs_meta", "docs_fts", "turns", "turns_fts", "passages", "passages_fts",
            "embeddings", "term_stats", "doc_terms", "memory_facts", "edges", "names", "cocite", "origin",
        ] {
            con.execute_batch(&format!("DROP TABLE IF EXISTS {tbl};"))?;
        }
        con.execute_batch(
            "CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE files (rel TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL, rid INTEGER NOT NULL);
             CREATE TABLE docs_meta (
                rid INTEGER PRIMARY KEY, rel TEXT NOT NULL UNIQUE, canon_rel TEXT NOT NULL,
                tier TEXT NOT NULL, status TEXT NOT NULL, doc_type TEXT NOT NULL, scope TEXT NOT NULL,
                date TEXT NOT NULL, project TEXT NOT NULL, project_root TEXT NOT NULL, session_id TEXT NOT NULL,
                title_raw TEXT NOT NULL, how TEXT NOT NULL, name_norm TEXT NOT NULL,
                kb_kind TEXT NOT NULL, kb_signals TEXT NOT NULL, source_url TEXT NOT NULL, is_undistilled INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE docs_fts USING fts5 (title, triggers, body, tokenize = 'unicode61');
             CREATE TABLE turns (
                turn_id INTEGER PRIMARY KEY, rid INTEGER NOT NULL, turn_idx INTEGER NOT NULL,
                day TEXT NOT NULL, hm TEXT NOT NULL, project TEXT NOT NULL,
                ask_raw TEXT NOT NULL, ans_raw TEXT NOT NULL, ask_norm TEXT NOT NULL,
                ask_line INTEGER NOT NULL, ans_line INTEGER NOT NULL, is_refusal INTEGER NOT NULL, is_digest INTEGER NOT NULL
             );
             CREATE INDEX idx_turns_rid ON turns(rid);
             CREATE INDEX idx_turns_ask_norm ON turns(ask_norm);
             CREATE VIRTUAL TABLE turns_fts USING fts5 (ask_toks, ans_toks, tokenize = 'unicode61');
             CREATE TABLE passages (
                passage_id INTEGER PRIMARY KEY, rid INTEGER NOT NULL, unit_kind TEXT NOT NULL,
                turn_idx INTEGER NOT NULL, line_start INTEGER NOT NULL, line_end INTEGER NOT NULL,
                heading TEXT NOT NULL, text_raw TEXT NOT NULL, text_norm TEXT NOT NULL,
                is_refusal INTEGER NOT NULL, day TEXT NOT NULL, project TEXT NOT NULL
             );
             CREATE INDEX idx_passages_rid ON passages(rid);
             CREATE VIRTUAL TABLE passages_fts USING fts5 (heading, body, subwords, tokenize = 'unicode61');
             CREATE TABLE embeddings (
                unit_kind TEXT NOT NULL, unit_id INTEGER NOT NULL, rid INTEGER NOT NULL,
                model TEXT NOT NULL, content_hash TEXT NOT NULL, dim INTEGER NOT NULL, vec BLOB NOT NULL,
                PRIMARY KEY (unit_kind, unit_id)
             );
             CREATE INDEX idx_emb_rid ON embeddings(rid);
             CREATE TABLE doc_terms (rid INTEGER NOT NULL, term TEXT NOT NULL, in_title INTEGER NOT NULL, PRIMARY KEY (rid, term)) WITHOUT ROWID;
             CREATE INDEX idx_doc_terms_term ON doc_terms(term);
             CREATE TABLE term_stats (term TEXT PRIMARY KEY, df INTEGER NOT NULL);
             CREATE TABLE memory_facts (
                fact_id INTEGER PRIMARY KEY AUTOINCREMENT, project_root TEXT NOT NULL, entity TEXT NOT NULL,
                slot TEXT NOT NULL, value TEXT NOT NULL, old_value TEXT NOT NULL,
                supersedes_id INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, confidence TEXT NOT NULL,
                day TEXT NOT NULL, hm TEXT NOT NULL, rel TEXT NOT NULL, line_no INTEGER NOT NULL,
                scope TEXT NOT NULL DEFAULT 'project', fact_kind TEXT NOT NULL DEFAULT 'fact',
                occurrences INTEGER NOT NULL DEFAULT 1, aliases TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX idx_facts_proj ON memory_facts(project_root, status, day DESC);
             CREATE INDEX idx_facts_guardrail ON memory_facts(fact_kind, scope, project_root, status);
             CREATE TABLE edges (rel TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL);
             CREATE INDEX idx_edges_rel ON edges(rel);
             CREATE INDEX idx_edges_kind_key ON edges(kind, key);
             CREATE TABLE names (key TEXT NOT NULL, rel TEXT NOT NULL);
             CREATE INDEX idx_names_key ON names(key);
             CREATE INDEX idx_names_rel ON names(rel);
             CREATE TABLE cocite (a TEXT NOT NULL, b TEXT NOT NULL, w REAL NOT NULL, PRIMARY KEY (a, b));
             CREATE TABLE origin (rel TEXT PRIMARY KEY, dir TEXT NOT NULL, score REAL NOT NULL, why TEXT NOT NULL, hard TEXT NOT NULL);",
        )?;
        con.execute_batch(INPUTS)?;
        con.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('schema', ?1)", params![SCHEMA_VERSION])?;
        Ok(())
    })();
    match init_res {
        Ok(()) => con.execute_batch("COMMIT;"),
        Err(e) => { let _ = con.execute_batch("ROLLBACK;"); Err(e) }
    }
}

struct ScannedFile {
    rel: String,
    path: PathBuf,
    mtime_ns: i64,
    size: i64,
}

struct ParsedDoc {
    rel: String, canon_rel: String, mtime_ns: i64, size: i64,
    tier: String, status: String, doc_type: String, scope: String,
    date: String, project: String, project_root: String, session_id: String,
    title_raw: String, how: String, name_norm: String,
    kb_kind: String, kb_signals: String, source_url: String, is_undistilled: bool,
    fts_title: String, fts_triggers: String, fts_body: String,
    unique_terms: Vec<(String, bool)>,
    turns: Vec<(ParsedTurn, String, String)>,
    passages: Vec<(ParsedPassage, String, String, String)>, // (passage, fts_head, fts_body, fts_subwords)
    edges: Vec<(&'static str, String)>,
    name_keys: Vec<String>,
    facts: Vec<ExtractedFact>,
    folder: String,
    origin_score: f64,
}

#[derive(Debug, Clone, Hash)]
pub struct AnswerCard {
    pub sha: String,
    pub q: String,
    pub alts: Vec<String>,
    pub a: String,
}

pub fn page_card_hashes(bytes: &[u8]) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut h1 = Sha1::new();
    h1.update(bytes);
    let hash = hex::encode(h1.finalize());
    out.insert(hash[..12].to_string());
    out.insert(hash[..16].to_string());
    if let Ok(text) = std::str::from_utf8(bytes) {
        let (_, body) = split_frontmatter(text);
        out.insert(sha1_hex16(body.trim()));
    }
    out
}

pub fn load_answer_cards_map(vault: &Path) -> HashMap<String, Vec<AnswerCard>> {
    let mut map: HashMap<String, Vec<AnswerCard>> = HashMap::new();
    if !crate::config::env_flag_on("LMEMORY_CARDS", true) { return map; }
    let zones = ZoneTable::load(vault);
    let sys_dir = vault.join(zones.real("90 系统文件"));
    if !sys_dir.is_dir() { return map; }
    for e in WalkDir::new(sys_dir).max_depth(2).into_iter().flatten() {
        let name = e.file_name().to_string_lossy();
        if !e.file_type().is_file() || !name.starts_with("下意识问答") || !name.ends_with(".jsonl") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(e.path()) {
            for line in raw.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue; };
                if v.get("empty").and_then(|x| x.as_bool()) == Some(true) { continue; }
                if let (Some(rel), Some(sha), Some(q), Some(a)) = (
                    v.get("rel").and_then(|x| x.as_str()), v.get("sha").and_then(|x| x.as_str()),
                    v.get("q").and_then(|x| x.as_str()), v.get("a").and_then(|x| x.as_str()),
                ) {
                    let alts = v.get("alts").and_then(|x| x.as_array()).map(|arr| {
                        arr.iter().filter_map(|i| i.as_str().map(str::trim)).filter(|s| !s.is_empty()).map(String::from).collect()
                    }).unwrap_or_default();
                    map.entry(zones.real(rel)).or_default().push(AnswerCard {
                        sha: sha.to_string(), q: q.to_string(), alts, a: a.to_string(),
                    });
                }
            }
        }
    }
    map
}

fn load_trigger_overlays(vault: &Path) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for row in crate::canonical::load_rows(vault) {
        map.entry(row.rel).or_default().extend(row.aliases);
    }
    let zones = ZoneTable::load(vault);
    let sys_dir = vault.join(zones.real("90 系统文件"));
    if sys_dir.is_dir() {
        for e in WalkDir::new(sys_dir).into_iter().flatten() {
            let fname = e.file_name().to_string_lossy();
            if !e.file_type().is_file() || !fname.starts_with("下意识触发词") || !fname.ends_with(".psv") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(e.path()) {
                for line in raw.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')) {
                    if let Some((r, words)) = line.split_once('|') {
                        let entry = map.entry(zones.real(r.trim())).or_default();
                        entry.extend(words.split(';').map(str::trim).filter(|w| !w.is_empty()).map(String::from));
                    }
                }
            }
        }
    }
    map
}

fn scan_vault_files(vault: &Path) -> Vec<ScannedFile> {
    let mut files = Vec::new();
    for entry in WalkDir::new(vault).follow_links(true).into_iter().filter_entry(|e| {
        if e.depth() == 0 { return true; }
        let name = e.file_name().to_string_lossy();
        !name.starts_with('.') && !matches!(name.as_ref(), "迁移备份" | "node_modules" | "target" | "__pycache__")
    }).flatten() {
        if !entry.file_type().is_file() || entry.path().extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(vault) else { continue; };
        let Ok(md) = entry.metadata() else { continue; };
        let mtime_ns = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i64).unwrap_or(0);
        files.push(ScannedFile {
            rel: rel_path.to_string_lossy().replace('\\', "/"),
            path: entry.path().to_path_buf(), mtime_ns, size: md.len() as i64,
        });
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    files
}

// An opt-out can change without touching any of the session's daily excerpts.
fn opt_out_revision() -> std::io::Result<String> {
    let state = state_dir();
    let mut names = Vec::new();
    for dir in [state.join("recalled"), state] {
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".last.nocapture") || name.starts_with("nocapture-") {
                names.push(name.into_owned());
            }
        }
    }
    names.sort();
    let mut revision=names.join("\n");
    match fs::read(state_dir().join("import.json")){
        Ok(policy)=>revision.push_str(&crate::config::sha256_hex(&policy)),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e),
    }
    Ok(crate::config::sha256_hex(revision.as_bytes()))
}

struct PageInputs {
    rel: String, signature: i64, valid_from: String, invalid_at: String, opted_out: bool,
}

fn parse_one_file(
    sf: &ScannedFile, vault: &Path, ztable: &ZoneTable, kb_cfg: &crate::kb::KbConfig,
    auto_kb: bool, trig_overlays: &HashMap<String, Vec<String>>, cards_map: &HashMap<String, Vec<AnswerCard>>,
    signature: i64, check_opt_out_only: bool, legacy: Option<&(String, String, String, String, String)>,
) -> std::io::Result<(PageInputs, Option<ParsedDoc>)> {
    let raw_bytes = fs::read(&sf.path)?;
    let raw_text = String::from_utf8_lossy(&raw_bytes).into_owned();
    let (meta, body) = split_frontmatter(&raw_text);
    let canon_rel = ztable.canon(&sf.rel);
    let status = meta.get("status").cloned().unwrap_or_default();
    let tier = tier_of(&canon_rel, &status).to_string();
    let doc_type = meta.get("type").cloned().unwrap_or_default();
    let date = meta.get("date").cloned().unwrap_or_default();
    let project = meta.get("project").cloned().unwrap_or_default();
    let project_root = meta.get("project_root").cloned().unwrap_or_default();
    let scope = crate::markdown::page_scope(&canon_rel, &meta);
    let session_id = meta.get("session").cloned().unwrap_or_default();
    let opted_out = crate::import::privacy::hidden_page(vault,&meta,&raw_text);
    let inputs = PageInputs {
        rel: sf.rel.clone(), signature, opted_out,
        valid_from: meta.get("valid_from").cloned().unwrap_or_default(),
        invalid_at: meta.get("invalid_at").cloned().unwrap_or_default(),
    };
    if opted_out || check_opt_out_only { return Ok((inputs, None)); }
    let stem = Path::new(&sf.rel).file_stem().and_then(|s| s.to_str()).unwrap_or(&sf.rel);
    let title_raw = meta.get("title").filter(|s| !s.trim().is_empty()).cloned()
        .unwrap_or_else(|| { let h = first_heading(body); if h.is_empty() { stem.to_string() } else { h } });
    let how = extract_how(&canon_rel, &meta, body, &ztable.lang);
    let name_norm = compact_norm(&format!("{stem} {title_raw}"));
    let (kb_kind, kb_signals, origin_score, source_url) = classify_page(vault, kb_cfg, auto_kb, &sf.rel, &canon_rel, &meta, body);
    let secret = is_secret_page(&canon_rel, &meta);
    let is_undistilled = doc_type == "session-excerpt"
        && (how.contains("还没提炼") || how.contains("not distilled yet") || status == "还没提炼"
            || (!meta.contains_key("digest_turns") && !raw_text.contains("## 定了什么")));

    let mut trigger_parts = Vec::new();
    for k in ["topic_terms", "aliases"] {
        if let Some(v) = meta.get(k) { trigger_parts.push(v.clone()); }
    }
    if !project.is_empty() { trigger_parts.push(project.clone()); }
    if let Some(ov) = trig_overlays.get(&sf.rel) { trigger_parts.extend(ov.iter().cloned()); }
    if !secret {
        if let Some(cards) = cards_map.get(&sf.rel) {
            let hashes = page_card_hashes(&raw_bytes);
            for c in cards {
                // Version-one questions are still useful search terms. An answer is
                // never indexed, and must independently match the source at display.
                if hashes.contains(&c.sha) && !c.q.trim().is_empty() {
                    trigger_parts.push(c.q.clone());
                    trigger_parts.extend(c.alts.iter().cloned());
                }
            }
        }
    }
    let fts_title = fts_token_stream(&format!("{stem} {title_raw}"));
    let fts_triggers = fts_token_stream(&trigger_parts.join(" "));
    // A v6 cache has no side-input stamps. Keep unchanged rows and vectors on first open.
    if legacy.is_some_and(|(canon, old_kb, old_scope, triggers, old_how)|
        *canon == canon_rel && *old_kb == kb_kind && *old_scope == scope
        && *triggers == fts_triggers && *old_how == how)
    { return Ok((inputs, None)); }
    let restricted=crate::markdown::restricted_excerpt(&meta);
    let fts_body = if secret || restricted { String::new() } else { fts_token_stream(&redact(body)) };

    let mut all_terms: HashMap<String, bool> = HashMap::new();
    for t in tokens(&format!("{stem} {title_raw} {}", trigger_parts.join(" "))) {
        all_terms.insert(t, true);
    }
    if !secret && !restricted {
        for t in tokens(body) { all_terms.entry(t).or_insert(false); }
    }
    let unique_terms: Vec<(String, bool)> = all_terms.into_iter().collect();

    let raw_turns = if secret { Vec::new() } else { parse_page_turns(&meta, &raw_text) };
    let passages = if secret { Vec::new() } else {
        parse_page_passages(&meta, &raw_text, &raw_turns).into_iter().map(|pp| {
            let fh = fts_token_stream(&format!("{} {}", project, pp.heading));
            let fb = fts_token_stream(&pp.text_raw);
            let fsub = subword_tokens(&format!("{} {}", pp.heading, pp.text_raw)).join(" ");
            (pp, fh, fb, fsub)
        }).collect()
    };
    let turns = raw_turns.into_iter().map(|pt| {
        let ask_t = fts_token_stream(&format!("{} {}", project, pt.ask_raw));
        let ans_t = fts_token_stream(&pt.ans_raw);
        (pt, ask_t, ans_t)
    }).collect();

    let mut edges = Vec::new();
    if !session_id.is_empty() { edges.push(("session", session_id.clone())); }
    if date.len() == 10 { edges.push(("day", date.clone())); }
    for key_name in ["supersedes", "replaces", "superseded_by", "replaced_by"] {
        if let Some(val) = meta.get(key_name) {
            for target in extract_wikilinks(val) { edges.push(("supersedes", compact_norm(&target))); }
            for raw_item in val.split(';') {
                let clean = raw_item.trim().trim_start_matches("[[").trim_end_matches("]]").trim();
                if !clean.is_empty() { edges.push(("supersedes", compact_norm(clean))); }
            }
        }
    }
    if !secret {
        for wl in extract_wikilinks(body) { edges.push(("link", compact_norm(&wl))); }
    }
    edges.sort(); edges.dedup();

    let mut name_keys = vec![
        compact_norm(&sf.rel), compact_norm(sf.rel.trim_end_matches(".md")),
        compact_norm(stem), compact_norm(&title_raw),
    ];
    name_keys.retain(|k| !k.is_empty()); name_keys.sort(); name_keys.dedup();

    let facts = if secret || !kb_kind.is_empty() { Vec::new() } else {
        extract_facts_from_page(&sf.rel, &canon_rel, &meta, &raw_text, &tier, &status)
    };
    let folder = sf.rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();

    Ok((inputs, Some(ParsedDoc {
        rel: sf.rel.clone(), canon_rel, mtime_ns: sf.mtime_ns, size: sf.size,
        tier, status, doc_type, scope, date, project, project_root, session_id,
        title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undistilled,
        fts_title, fts_triggers, fts_body, unique_terms, turns, passages, edges, name_keys, facts, folder, origin_score,
    })))
}

fn delete_doc_by_rid(con: &Connection, rid: i64, rel: &str) -> rusqlite::Result<()> {
    con.execute("DELETE FROM doc_inputs WHERE rel=?1", [rel])?;
    con.execute("DELETE FROM files WHERE rel = ?1", params![rel])?;
    con.execute("DELETE FROM docs_meta WHERE rid = ?1", params![rid])?;
    con.execute("DELETE FROM docs_fts WHERE rowid = ?1", params![rid])?;
    con.execute("DELETE FROM turns_fts WHERE rowid IN (SELECT turn_id FROM turns WHERE rid = ?1)", params![rid])?;
    con.execute("DELETE FROM turns WHERE rid = ?1", params![rid])?;
    con.execute("DELETE FROM passages_fts WHERE rowid IN (SELECT passage_id FROM passages WHERE rid = ?1)", params![rid])?;
    con.execute("DELETE FROM passages WHERE rid = ?1", params![rid])?;
    con.execute("DELETE FROM embeddings WHERE rid = ?1", params![rid])?;
    con.execute("DELETE FROM doc_terms WHERE rid = ?1", params![rid])?;
    con.execute("DELETE FROM memory_facts WHERE rel = ?1", params![rel])?;
    con.execute("DELETE FROM edges WHERE rel = ?1", params![rel])?;
    con.execute("DELETE FROM names WHERE rel = ?1", params![rel])?;
    con.execute("DELETE FROM origin WHERE rel = ?1", params![rel])?;
    Ok(())
}

fn sync_cocite_jsonl(vault: &Path, con: &Connection) -> rusqlite::Result<()> {
    let p = state_dir().join(format!("cocite-{}.jsonl", legacy_vault_sha12(vault)));
    let Ok(md) = fs::metadata(&p) else { return Ok(()); };
    let sig = format!("{}:{}", md.len(), md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0));
    let prev: Option<String> = con.query_row("SELECT v FROM meta WHERE k='cocite_sig'", [], |r| r.get(0)).optional()?;
    if prev.as_deref() == Some(sig.as_str()) { return Ok(()); }
    con.execute("DELETE FROM cocite", [])?;
    if let Ok(raw) = fs::read_to_string(&p) {
        let mut stmt = con.prepare("INSERT OR REPLACE INTO cocite(a, b, w) VALUES (?1, ?2, ?3)")?;
        for line in raw.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if let (Some(a), Some(b), Some(w)) = (v.get("a").and_then(|x| x.as_str()), v.get("b").and_then(|x| x.as_str()), v.get("w").and_then(|x| x.as_f64())) {
                    let (x, y) = if a <= b { (a, b) } else { (b, a) };
                    let _ = stmt.execute(params![x, y, w]);
                }
            }
        }
    }
    con.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('cocite_sig', ?1)", params![sig])?;
    Ok(())
}

fn recompute_causal_fact_supersedes(con: &Connection) -> rusqlite::Result<()> {
    con.execute("UPDATE memory_facts SET status = 'active', supersedes_id = 0", [])?;
    let mut stmt = con.prepare(
        "SELECT fact_id, project_root, entity, slot, value, old_value, day, hm, scope, fact_kind
         FROM memory_facts ORDER BY day ASC, hm ASC, line_no ASC, fact_id ASC",
    )?;
    let rows: Vec<(i64, String, String, String, String, String, String, String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)))?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);

    let mut superseded = Vec::new();
    // A prompt, or a prefix synthesized from prose, is not a fact identity.
    // Only a structured slot or a complete previous value can replace another decision.
    let mut by_value = HashMap::new();
    let mut by_slot = HashMap::new();
    for (id,root,entity,slot,value,old,day,hm,scope,kind) in &rows {
        if kind == "guardrail" { continue; }
        let key = (root,entity,scope,kind);
        let current = value.strip_prefix(&format!("原来 {old} → 改成 ")).unwrap_or(value);
        let current = crate::markdown::evidence_key(current);
        let previous = crate::markdown::evidence_key(old);
        if !previous.is_empty() {
            if let Some(prior) = by_value.remove(&(key,previous)) { superseded.push((prior,*id)); }
        }
        if let Some(prior) = by_value.insert((key,current),*id) { superseded.push((prior,*id)); }
        if !slot.is_empty() && ![value,old].iter().any(|text| compact_norm(text).chars().take(24).eq(slot.chars())) {
            if let Some((prior,d,t)) = by_slot.insert((key,slot),(*id,day,hm)) {
                if (day,hm) > (d,t) { superseded.push((prior,*id)); }
            }
        }
    }
    for (old_id, new_id) in superseded {
        con.execute("UPDATE memory_facts SET status = 'superseded', supersedes_id = ?2 WHERE fact_id = ?1", params![old_id, new_id])?;
    }
    Ok(())
}

// Keep the parent turn for exact recall. Only cache extra windows for answers clipped by E5.
fn index_answer_windows(tx: &rusqlite::Transaction<'_>, first_turn: i64) -> rusqlite::Result<()> {
    let mut written = false;
    {
        let mut src = tx.prepare(
            "SELECT t.rid,t.turn_idx,t.ans_line,t.ask_raw,t.ans_raw,t.project,t.day
             FROM turns t JOIN docs_meta d ON d.rid=t.rid
             WHERE t.turn_id>=?1 AND d.doc_type='session-excerpt' AND d.tier<>'dead' AND t.is_digest=0 AND t.is_refusal=0
               AND length(t.ans_raw)>0 AND length(d.title_raw)+length(t.ask_raw)+length(t.ans_raw)+3>480
               AND NOT EXISTS(SELECT 1 FROM passages p WHERE p.rid=t.rid AND p.turn_idx=t.turn_idx AND p.unit_kind='answer')")?;
        let mut insert = tx.prepare(
            "INSERT INTO passages(rid,unit_kind,turn_idx,line_start,line_end,heading,text_raw,text_norm,is_refusal,day,project)
             VALUES (?1,'answer',?2,?3,?4,?5,?6,?7,0,?8,?9)")?;
        let mut fts = tx.prepare("INSERT INTO passages_fts(rowid,heading,body,subwords) VALUES (?1,?2,?3,?4)")?;
        let mut rows = src.query([first_turn])?;
        while let Some(row) = rows.next()? {
            let (rid, turn, mut line) = (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?);
            let ask: String = row.get(3)?;
            let answer: String = row.get(4)?;
            let project: String = row.get(5)?;
            let day: String = row.get(6)?;
            let human = crate::redact::strip_transport(&ask);
            if crate::redact::is_automated_prompt(human.trim()) { continue; }
            let heading: String = human.trim().chars().take(64).collect();
            let fh = fts_token_stream(&format!("{project} {heading}"));
            let mut rest = answer.as_str();
            while !rest.is_empty() {
                let end = rest.char_indices().nth(408).map_or(rest.len(), |(i, _)| i);
                let window = &rest[..end];
                let last = line + window.trim_end_matches('\n').matches('\n').count() as i64;
                insert.execute(params![rid,turn,line,last,heading,window,compact_norm(window),day,project])?;
                fts.execute(params![tx.last_insert_rowid(),fh,fts_token_stream(window),subword_tokens(window).join(" ")])?;
                written = true;
                if end == rest.len() { break; }
                // Keep 48 characters of overlap, including on a single unbroken line.
                let step = window.char_indices().rev().nth(47).unwrap().0;
                line += rest[..step].matches('\n').count() as i64;
                rest = &rest[step..];
            }
        }
    }
    tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES ('answer_windows_v1','1')", [])?;
    if written { tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES ('embed_dirty','1')", [])?; }
    Ok(())
}

fn clear_embed_dirty_if_complete(con: &Connection, model: &str) {
    let _ = con.execute(
        "DELETE FROM meta
         WHERE k = 'embed_dirty'
           AND NOT EXISTS (
               SELECT 1
               FROM passages p
               JOIN docs_meta dm ON dm.rid = p.rid
               LEFT JOIN embeddings e ON e.unit_kind = 'passage' AND e.unit_id = p.passage_id
               WHERE p.is_refusal = 0 AND dm.tier <> 'dead' AND (p.unit_kind <> 'answer' OR ?2)
                 AND (e.unit_id IS NULL OR e.model <> ?1)
               LIMIT 1
           )",
        params![model, !embed::remote_embedding_configured()],
    );
}

// A local index may contain private or superseded plaintext. Recreate the permitted
// input from the current source, never authorize a cached passage by its ID alone.
fn remote_passages(vault: &Path, rel: &str) -> HashSet<String> {
    let Ok(root) = vault.canonicalize() else { return HashSet::new(); };
    let path = root.join(rel);
    if path.canonicalize().ok().as_ref() != Some(&path) { return HashSet::new(); }
    let Ok(raw) = fs::read_to_string(&path) else { return HashSet::new(); };
    let (meta, _) = split_frontmatter(&raw);
    if !crate::markdown::model_source_allowed(&zones::canon(vault,rel), &meta, crate::import::model_consent(vault))
        || !crate::markdown::in_force(&meta, &crate::ops::effective_today().to_string())
        || crate::kb::is_kb_rel(vault,rel)
    { return HashSet::new(); }
    let turns = parse_page_turns(&meta,&raw);
    parse_page_passages(&meta,&raw,&turns).into_iter().filter(|p| !p.is_refusal)
        .map(|p| if p.heading.is_empty() { p.text_raw } else { format!("{}: {}",p.heading,p.text_raw) })
        .collect()
}

/// Incrementally embed any passage rows missing an up-to-date vector for the active embedding model.
fn sync_missing_embeddings(vault: &Path, con: &mut Connection, rebuild: bool, files_mutated: bool, maintenance: bool) {
    let model = embed::model_tag();
    if model.is_empty() { return; }
    let embed_dirty = con
        .query_row("SELECT v FROM meta WHERE k = 'embed_dirty'", [], |r| r.get::<_, String>(0))
        .ok()
        .as_deref()
        == Some("1");
    let explicit_budget = env::var("LMEMORY_EMBED_BUDGET").ok().and_then(|s| s.trim().parse::<usize>().ok());
    let align = embed::align_questions();
    let asks = !align && model == embed::DEFAULT_MODEL_ID && !embed::remote_embedding_configured();
    let backfill = rebuild || maintenance || explicit_budget.is_some();
    let mut profile = if align { format!("{model}+{}", embed::QUESTION_MODEL) }
        else if asks { ask_profile() } else { model.clone() };
    if !rebuild && !files_mutated && !embed_dirty && explicit_budget.is_none() {
        let complete = con.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k='vector_profile'
            AND (v=?1 OR (?2 AND v=?3)))", params![profile, asks && !backfill, model],
            |r| r.get::<_,bool>(0)).unwrap_or(false);
        if complete { return; }
    }
    let version = |db: &Connection| db.query_row("PRAGMA main.data_version", [], |r| r.get::<_, i64>(0));
    let scanned = match version(con) {
        Ok(v) => v,
        Err(e) => { eprintln!("lmemory: cannot check embedding snapshot: {e}"); return; }
    };
    let Ok(mut stmt) = con.prepare(
        "SELECT p.passage_id, p.rid, p.heading, p.text_raw, e.content_hash, e.model, dm.rel
         FROM passages p
         JOIN docs_meta dm ON dm.rid = p.rid
         LEFT JOIN embeddings e ON e.unit_kind = 'passage' AND e.unit_id = p.passage_id
         WHERE p.is_refusal = 0 AND dm.tier <> 'dead' AND ((p.unit_kind <> 'answer' AND dm.kb_kind='') OR ?1)
         ORDER BY (p.unit_kind='answer'), CASE dm.tier WHEN 'rule' THEN 0 WHEN 'topic' THEN 1 WHEN 'project' THEN 2 WHEN 'inbox' THEN 3 WHEN 'log' THEN 4 ELSE 5 END ASC,
                  dm.date DESC, p.passage_id DESC",
    ) else { return; };

    let mut pending = Vec::new();
    let mut heads = Vec::new();
    // A short answer-only channel keeps long prompts and logs out of the semantic representation.
    if model == "multilingual-e5-small-int8" && !embed::remote_embedding_configured() {
        let leads = (|| -> rusqlite::Result<()> {
            let mut q = con.prepare("SELECT t.turn_id,t.rid,substr(t.ans_raw,1,144),t.ask_raw
                FROM turns t JOIN docs_meta dm ON dm.rid=t.rid
                LEFT JOIN embeddings e ON e.unit_kind='lead' AND e.unit_id=t.turn_id AND e.rid=t.rid AND e.model=?1
                WHERE dm.doc_type='session-excerpt' AND dm.tier<>'dead' AND t.is_refusal=0
                  AND t.is_digest=0 AND length(t.ans_raw)>=12 AND e.unit_id IS NULL ORDER BY t.turn_id")?;
            let mut rows = q.query([&model])?;
            while let Some(r) = rows.next()? {
                let ask: String = r.get(3)?;
                if crate::redact::is_automated_prompt(crate::redact::strip_transport(&ask).trim()) { continue; }
                let lead: String = r.get(2)?;
                heads.push(("lead",r.get::<_,i64>(0)?, r.get::<_,i64>(1)?, sha1_hex16(&lead), lead));
            }
            Ok(())
        })();
        if let Err(e) = leads { eprintln!("lmemory: answer leads: {e}"); return; }
    }
    let mut questions = Vec::new();
    if align || asks {
        let (kind, tag) = if align { ("question", embed::QUESTION_MODEL) } else { ("ask", model.as_str()) };
        let missing = (|| -> rusqlite::Result<()> {
            let mut q = con.prepare("SELECT t.turn_id,t.rid,t.ask_raw
                FROM turns t JOIN docs_meta dm ON dm.rid=t.rid
                LEFT JOIN embeddings e ON e.unit_kind=?2 AND e.unit_id=t.turn_id AND e.rid=t.rid AND e.model=?1
                WHERE dm.doc_type='session-excerpt' AND dm.tier<>'dead' AND dm.kb_kind=''
                  AND t.is_digest=0 AND t.is_refusal=0 AND length(t.ask_raw)>=4 AND e.unit_id IS NULL
                  AND (?2='question' OR (dm.project_root<>'' AND dm.status='imported' AND dm.tier='log'
                       AND length(t.ask_raw)<=256 AND t.ans_raw<>'')) ORDER BY t.turn_id")?;
            let mut rows = q.query([tag,kind])?;
            while let Some(r) = rows.next()? {
                let ask: String = r.get(2)?;
                let human = crate::redact::strip_transport(&ask);
                if human.trim().chars().count() < 4 || crate::redact::is_automated_prompt(human.trim()) { continue; }
                if asks && (human != ask || crate::redact::contains_raw_secret(&ask)) { continue; }
                // Leave bulk upgrades to maintenance. Interactive requests still update small deltas.
                if asks && !backfill && questions.len() == 32 {
                    questions.clear();
                    profile.clone_from(&model);
                    break;
                }
                questions.push((kind,r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,sha1_hex16(&ask),ask));
            }
            Ok(())
        })();
        if let Err(e) = missing { eprintln!("lmemory: question indexing: {e}"); return; }
    }
    let remote = embed::remote_embedding_configured();
    let mut sources = HashMap::new();
    if let Ok(rows) = stmt.query_map([!remote], |r| {
        Ok((
            r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_,String>(6)?,
        ))
    }) {
        for (pid, rid, heading, text_raw, prev_h, prev_m, rel) in rows.flatten() {
            let full = if heading.is_empty() { text_raw } else { format!("{heading}: {text_raw}") };
            let chash = sha1_hex16(&full);
            if prev_h.as_deref() != Some(chash.as_str()) || prev_m.as_deref() != Some(model.as_str()) {
                if remote { sources.insert(rid,rel); }
                pending.push(("passage",pid, rid, chash, full));
            }
        }
    }
    drop(stmt);
    // Original passages, particularly rules and recent decisions, own the incremental budget first.
    let passage_count = pending.len();
    pending.extend(heads);
    let question_start = pending.len();
    pending.extend(questions);
    let publish = |con: &mut Connection| -> rusqlite::Result<()> {
        // Another importer can add questions while local inference is running.
        // Only publish completeness for the source snapshot we actually scanned.
        let tx = con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if version(&tx)? != scanned { return Ok(()); }
        clear_embed_dirty_if_complete(&tx, &model);
        tx.execute(
            "INSERT OR REPLACE INTO meta(k,v) SELECT 'vector_profile',?1
             WHERE NOT EXISTS(SELECT 1 FROM meta WHERE k='embed_dirty')
               AND NOT EXISTS(SELECT 1 FROM passages p JOIN docs_meta dm USING(rid)
                 LEFT JOIN embeddings e ON e.unit_id=p.passage_id AND e.unit_kind='passage'
                 WHERE dm.tier<>'dead' AND p.is_refusal=0 AND (p.unit_kind<>'answer' OR ?2)
                 AND (e.unit_id IS NULL OR e.model<>?3 OR e.rid<>p.rid))",
            params![profile,!embed::remote_embedding_configured(),model])?;
        tx.commit()
    };
    let mark_complete = |con: &mut Connection| {
        if let Err(e) = publish(con) { eprintln!("lmemory: cannot record vector profile: {e}"); }
    };
    if pending.is_empty() {
        mark_complete(con);
        return;
    }

    let budget = explicit_budget.unwrap_or_else(|| {
        if rebuild || pending.len() <= 256 || (maintenance && asks && question_start <= 256) { 0 }
        else if question_start <= 256 { question_start.max(128) } else { 128 }
    });
    let truncated = !remote && budget > 0 && pending.len() > budget;
    if truncated {
        pending.truncate(budget);
    }

    // Dynamic quantization depends on batch composition. A supplementary channel must
    // never change the vectors generated for the original passages (or vice versa).
    let split = question_start.min(pending.len());
    let (original, queries) = pending.split_at_mut(split);
    let (passages, leads) = original.split_at_mut(passage_count.min(split));
    queries.sort_by_cached_key(|x| x.4.chars().take(192).count());
    if !embed::remote_embedding_configured() {
        for group in [&mut *passages, &mut *leads] {
            group.sort_by_cached_key(|(_, _, _, _, s)| s.chars().take(480).map(char::len_utf8).sum::<usize>());
        }
    }
    if let Err(e) = con.execute("INSERT OR REPLACE INTO meta(k,v) VALUES ('embed_dirty','1')", []) {
        eprintln!("lmemory: cannot record pending embeddings: {e}");
        return;
    }
    let count = passages.len() + leads.len() + queries.len();
    if env::var("LMEMORY_PROGRESS").ok().as_deref() == Some("1") && count > 64 {
        eprintln!("[progress] embedding {count} passages ({model})...");
    }
    let mut completed_all = true;
    let mut sent = 0;
    for candidates in passages.chunks(64).chain(leads.chunks(64)).chain(queries.chunks(64)) {
        if remote && budget != 0 && sent >= budget { completed_all = false; break; }
        let allowed;
        let chunk = if remote {
            let mut checked = HashMap::new();
            allowed = candidates.iter().filter(|(_,_,rid,_,text)| {
                sources.get(rid).is_some_and(|rel| checked.entry(*rid)
                    .or_insert_with(|| remote_passages(vault,rel)).contains(text))
            }).take(if budget == 0 { usize::MAX } else { budget - sent }).cloned().collect::<Vec<_>>();
            sent += allowed.len();
            if allowed.is_empty() { continue; }
            allowed.as_slice()
        } else { candidates };
        let texts: Vec<String> = chunk.iter().map(|x| x.4.clone()).collect();
        let (tag, vectors) = if chunk[0].0 == "question" {
            (embed::QUESTION_MODEL, embed::question_vectors(&texts)
                .map(|batch| batch.iter().map(|v| embed::quantize_i8(v)).collect()))
        } else if chunk[0].0 == "ask" {
            (model.as_str(), embed::embed_local_asks(&texts))
        } else { (model.as_str(), embed::embed_passages(&texts)) };
        let Some(vecs) = vectors else {
            completed_all = false;
            break;
        };
        if vecs.len() != chunk.len() {
            completed_all = false;
            break;
        }
        match con.transaction() {
            Ok(tx) => {
                // Another process may have completed a different model during inference.
                if let Err(e) = tx.execute_batch("DELETE FROM meta WHERE k='vector_profile';
                    INSERT OR REPLACE INTO meta(k,v) VALUES ('embed_dirty','1');") {
                    eprintln!("embedding invalidation failed: {e}");
                    return;
                }
                let mut ok = true;
                match tx.prepare_cached(
                    "INSERT OR REPLACE INTO embeddings(unit_kind, unit_id, rid, model, content_hash, dim, vec)
                     SELECT ?8, ?1, ?2, ?3, ?4, ?5, ?6 WHERE
                     (?8='passage' AND EXISTS(SELECT 1 FROM passages WHERE passage_id=?1 AND rid=?2 AND is_refusal=0 AND
                        CASE WHEN heading='' THEN text_raw ELSE heading || ': ' || text_raw END=?7))
                     OR (?8='lead' AND EXISTS(SELECT 1 FROM turns WHERE turn_id=?1 AND rid=?2 AND is_refusal=0
                         AND is_digest=0 AND substr(ans_raw,1,144)=?7))
                     OR (?8 IN ('question','ask') AND EXISTS(SELECT 1 FROM turns WHERE turn_id=?1 AND rid=?2 AND is_refusal=0
                         AND is_digest=0 AND ask_raw=?7))",
                ) {
                    Ok(mut ins) => {
                        for ((kind, pid, rid, chash, text), vec_bytes) in chunk.iter().zip(vecs) {
                            let dim = vec_bytes.len() as i64;
                            if let Err(e) = ins.execute(params![pid, rid, tag, chash, dim, vec_bytes, text, kind]) {
                                eprintln!("embedding insert failed: {e}");
                                ok = false;
                                break;
                            }
                        }
                    }
                    Err(e) => { eprintln!("embedding prepare failed: {e}"); ok = false; }
                }
                if !ok {
                    completed_all = false;
                    break;
                }
                if let Err(e) = tx.commit() {
                    eprintln!("embedding commit failed: {e}");
                    completed_all = false;
                    break;
                }
            }
            Err(e) => {
                eprintln!("embedding transaction failed: {e}");
                completed_all = false;
                break;
            }
        }
    }
    if completed_all && !truncated { mark_complete(con); }
}

pub fn refresh(vault: &Path, con: &mut Connection, force_rebuild: bool) -> rusqlite::Result<RefreshStats> {
    refresh_with_embed(vault, con, force_rebuild, true)
}

pub fn refresh_with_embed(vault: &Path, con: &mut Connection, force_rebuild: bool, sync_embed: bool) -> rusqlite::Result<RefreshStats> {
    refresh_inner(vault, con, force_rebuild, sync_embed, false)
}

pub(crate) fn ask_profile() -> String {
    format!("{}+ask", embed::DEFAULT_MODEL_ID)
}

pub(crate) fn refresh_maintenance(vault: &Path, con: &mut Connection, rebuild: bool) -> rusqlite::Result<RefreshStats> {
    refresh_inner(vault, con, rebuild, true, true)
}

fn refresh_inner(vault: &Path, con: &mut Connection, force_rebuild: bool, sync_embed: bool, maintenance: bool) -> rusqlite::Result<RefreshStats> {
    let opt_outs = opt_out_revision().map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    if force_rebuild {
        con.execute_batch("DELETE FROM meta WHERE k='schema';")?;
        ensure_schema(con)?;
    }

    let opt_outs_changed = !con.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE k='session_opt_outs' AND v=?1)", [&opt_outs], |r| r.get::<_,bool>(0))?;
    let session_pages = if opt_outs_changed {
        con.prepare("SELECT rel FROM docs_meta WHERE session_id <> '' OR doc_type='guardrail'")?
            .query_map([], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?
    } else { HashSet::new() };
    let scanned = scan_vault_files(vault);
    let mut existing: HashMap<String, (i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = con.prepare("SELECT rel, mtime_ns, size, rid FROM files")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)))? {
            if let Ok((rel, mt, sz, rid)) = row { existing.insert(rel, (mt, sz, rid)); }
        }
    }

    let seen_rels: HashSet<&str> = scanned.iter().map(|f| f.rel.as_str()).collect();
    let removed_list: Vec<(String, i64)> = existing.iter()
        .filter(|(rel, _)| !seen_rels.contains(rel.as_str()))
        .map(|(rel, &(_, _, rid))| (rel.clone(), rid)).collect();

    let (mut added, mut changed, mut removed) = (0usize, 0usize, 0usize);
    let ztable = ZoneTable::load(vault);
    let kb_cfg = read_kb_config(vault).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let auto_kb = kb_auto_on(vault);
    let trig_overlays = load_trigger_overlays(vault);
    let cards_map = load_answer_cards_map(vault);
    let stamps = con.prepare("SELECT rel,signature FROM doc_inputs")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?,r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_,_>>>()?;
    let mut legacy = HashMap::new();
    if existing.len() > stamps.len() {
        let mut st = con.prepare("SELECT d.rel,d.canon_rel,d.kb_kind,d.scope,f.triggers,d.how
            FROM docs_meta d JOIN docs_fts f ON f.rowid=d.rid LEFT JOIN doc_inputs i ON i.rel=d.rel
            WHERE i.rel IS NULL")?;
        for row in st.query_map([], |r| Ok((r.get::<_,String>(0)?,(r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))))? {
            let (rel, data) = row?;
            legacy.insert(rel,data);
        }
    }
    let mut shared = DefaultHasher::new();
    (&ztable.lang,&ztable.pairs,auto_kb,crate::redact::redact_enabled()).hash(&mut shared);
    let to_parse: Vec<_> = scanned.iter().filter_map(|sf| {
        let rel = &sf.rel;
        let mut hasher = shared.clone();
        if cards_map.contains_key(rel) { "questions-v2".hash(&mut hasher); }
        (crate::kb::is_declared(&kb_cfg,rel),crate::kb::is_marked_mine(&kb_cfg,rel),
            trig_overlays.get(rel),cards_map.get(rel)).hash(&mut hasher);
        let signature = hasher.finish() as i64;
        let changed = existing.get(rel).is_none_or(|&(mt, sz, _)| mt != sf.mtime_ns || sz != sf.size);
        let stale = changed || stamps.get(rel) != Some(&signature);
        (stale || session_pages.contains(rel)).then_some((sf,signature,changed,!stale))
    }).collect();

    let migrate = !con.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k='answer_windows_v1')", [], |r| r.get::<_, bool>(0))?;
    if migrate || opt_outs_changed || !removed_list.is_empty() || !to_parse.is_empty() {
        let parsed_docs = to_parse.par_iter()
            .map(|&(sf, signature, changed, check_only)| parse_one_file(sf, vault, &ztable, &kb_cfg, auto_kb, &trig_overlays,
                &cards_map, signature, check_only, if changed { None } else { legacy.get(&sf.rel) }))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

        let tx = con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut next_rid = tx.query_row("SELECT COALESCE(MAX(rid), 0) FROM files", [], |r| r.get::<_, i64>(0))? + 1;
        let mut next_turn_id = tx.query_row("SELECT COALESCE(MAX(turn_id), 0) FROM turns", [], |r| r.get::<_, i64>(0))? + 1;
        let first_turn = if migrate { 0 } else { next_turn_id };
        let mut next_pass_id = tx.query_row("SELECT COALESCE(MAX(passage_id), 0) FROM passages", [], |r| r.get::<_, i64>(0))? + 1;
        let exp_dir = zones::experience_rel(vault);
        let sk_dir = zones::skills_rel(vault);

        // Compare against both the locked index and the current file, not the pre-parse snapshot.
        let indexed = |rel: &str| -> rusqlite::Result<Option<(i64,i64,i64)>> {
            tx.query_row("SELECT mtime_ns,size,rid FROM files WHERE rel=?1", [rel],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()
        };
        for (rel, rid) in &removed_list {
            if indexed(rel)?.as_ref() == existing.get(rel) && matches!(vault.join(rel).try_exists(), Ok(false)) {
                delete_doc_by_rid(&tx, *rid, rel)?;
                removed += 1;
            }
        }

        let mut reuse = false;
        for (inputs, doc) in &parsed_docs {
            let current = indexed(&inputs.rel)?;
            let signature = tx.query_row("SELECT signature FROM doc_inputs WHERE rel=?1", [&inputs.rel],
                |r| r.get::<_,i64>(0)).optional()?;
            if current.as_ref() != existing.get(&inputs.rel) || signature.as_ref() != stamps.get(&inputs.rel) {
                if inputs.opted_out { return Err(rusqlite::Error::InvalidQuery); }
                continue;
            }
            if inputs.opted_out {
                if let Some((_, _, rid)) = current {
                    delete_doc_by_rid(&tx, rid, &inputs.rel)?;
                    removed += 1;
                }
                continue;
            }
            if doc.is_none() && signature == Some(inputs.signature) { continue; }
            let record_inputs = || tx.execute(
                "INSERT OR REPLACE INTO doc_inputs(rel,signature,valid_from,invalid_at) VALUES (?1,?2,?3,?4)",
                params![inputs.rel,inputs.signature,inputs.valid_from,inputs.invalid_at]);
            let Some(pd) = doc else { record_inputs()?; continue; };
            let Ok(md) = fs::metadata(vault.join(&pd.rel)) else { continue };
            let mt = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i64);
            if mt != pd.mtime_ns || md.len() as i64 != pd.size { continue; }
            let rid = if let Some((_, _, old_rid)) = current {
                // An edit renumbers a page's passages. Retain vectors only for byte-identical inputs.
                if !reuse {
                    tx.execute_batch("CREATE TEMP TABLE saved_vectors AS
                        SELECT p.rid,p.heading,p.text_raw,e.model,e.content_hash,e.dim,e.vec,e.unit_kind
                        FROM passages p JOIN embeddings e ON e.unit_id=p.passage_id WHERE 0;
                        CREATE INDEX temp.saved_by_page ON saved_vectors(rid,heading);")?;
                    reuse = true;
                }
                tx.execute("INSERT INTO saved_vectors SELECT p.rid,p.heading,p.text_raw,e.model,e.content_hash,e.dim,e.vec,e.unit_kind
                    FROM passages p JOIN embeddings e ON e.unit_id=p.passage_id AND e.rid=p.rid
                    WHERE p.rid=?1 AND e.unit_kind='passage'
                    UNION ALL SELECT t.rid,t.ask_raw,substr(t.ans_raw,1,144),e.model,e.content_hash,e.dim,e.vec,e.unit_kind
                    FROM turns t JOIN embeddings e ON e.unit_id=t.turn_id AND e.rid=t.rid
                    WHERE t.rid=?1 AND e.unit_kind IN ('lead','question','ask')", [old_rid])?;
                delete_doc_by_rid(&tx, old_rid, &pd.rel)?;
                changed += 1;
                old_rid
            } else {
                added += 1;
                let id = next_rid; next_rid += 1; id
            };

            record_inputs()?;
            tx.execute("INSERT INTO files(rel, mtime_ns, size, rid) VALUES (?1, ?2, ?3, ?4)", params![pd.rel, pd.mtime_ns, pd.size, rid])?;
            tx.execute(
                "INSERT INTO docs_meta(rid, rel, canon_rel, tier, status, doc_type, scope, date, project, project_root, session_id, title_raw, how, name_norm, kb_kind, kb_signals, source_url, is_undistilled)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![rid, pd.rel, pd.canon_rel, pd.tier, pd.status, pd.doc_type, pd.scope, pd.date, pd.project, pd.project_root,
                        pd.session_id, pd.title_raw, pd.how, pd.name_norm, pd.kb_kind, pd.kb_signals, pd.source_url, i64::from(pd.is_undistilled)],
            )?;
            tx.execute("INSERT INTO docs_fts(rowid, title, triggers, body) VALUES (?1, ?2, ?3, ?4)", params![rid, pd.fts_title, pd.fts_triggers, pd.fts_body])?;

            if pd.tier != "dead" && pd.kb_kind.is_empty() && !pd.rel.starts_with(&format!("{exp_dir}/")) && !pd.rel.starts_with(&format!("{sk_dir}/")) {
                let mut dt = tx.prepare_cached("INSERT OR REPLACE INTO doc_terms(rid, term, in_title) VALUES (?1, ?2, ?3)")?;
                for (term, in_t) in &pd.unique_terms { dt.execute(params![rid, term, i64::from(*in_t)])?; }
            }

            {
                let mut ts = tx.prepare_cached(
                    "INSERT INTO turns(turn_id, rid, turn_idx, day, hm, project, ask_raw, ans_raw, ask_norm, ask_line, ans_line, is_refusal, is_digest)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                )?;
                let mut tfts = tx.prepare_cached("INSERT INTO turns_fts(rowid, ask_toks, ans_toks) VALUES (?1, ?2, ?3)")?;
                for (pt, at, anst) in &pd.turns {
                    let tid = next_turn_id; next_turn_id += 1;
                    ts.execute(params![tid, rid, pt.turn_idx as i64, pd.date, pt.hm, pd.project, pt.ask_raw, pt.ans_raw, pt.ask_norm,
                                       pt.ask_line as i64, pt.ans_line as i64, i64::from(pt.is_refusal), i64::from(pt.is_digest_bullet)])?;
                    tfts.execute(params![tid, at, anst])?;
                }
            }

            {
                let mut ps = tx.prepare_cached(
                    "INSERT INTO passages(passage_id, rid, unit_kind, turn_idx, line_start, line_end, heading, text_raw, text_norm, is_refusal, day, project)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                let mut pfts = tx.prepare_cached("INSERT INTO passages_fts(rowid, heading, body, subwords) VALUES (?1, ?2, ?3, ?4)")?;
                for (pp, fh, fb, fsub) in &pd.passages {
                    let pid = next_pass_id; next_pass_id += 1;
                    ps.execute(params![pid, rid, pp.unit_kind, pp.turn_idx as i64, pp.line_start as i64, pp.line_end as i64,
                                       pp.heading, pp.text_raw, compact_norm(&pp.text_raw), i64::from(pp.is_refusal), pd.date, pd.project])?;
                    pfts.execute(params![pid, fh, fb, fsub])?;
                }
            }

            let mut es = tx.prepare_cached("INSERT INTO edges(rel, kind, key) VALUES (?1, ?2, ?3)")?;
            for (k, v) in &pd.edges { es.execute(params![pd.rel, k, v])?; }
            let mut ns = tx.prepare_cached("INSERT INTO names(key, rel) VALUES (?1, ?2)")?;
            for k in &pd.name_keys { ns.execute(params![k, pd.rel])?; }

            let mut fs_stmt = tx.prepare_cached(
                "INSERT INTO memory_facts(project_root, entity, slot, value, old_value, status, confidence, day, hm, rel, line_no, scope, fact_kind, occurrences, aliases)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            )?;
            for f in &pd.facts {
                fs_stmt.execute(params![f.project_root, f.entity, f.slot, f.value, f.old_value, f.status, f.confidence,
                                        f.day, f.hm, f.rel, f.line_no as i64, f.scope, f.fact_kind, f.occurrences as i64, f.aliases])?;
            }
            tx.execute("INSERT OR REPLACE INTO origin(rel, dir, score, why, hard) VALUES (?1, ?2, ?3, ?4, ?5)",
                       params![pd.rel, pd.folder, pd.origin_score, pd.kb_signals, pd.kb_kind])?;
        }

        index_answer_windows(&tx, first_turn)?;
        if reuse {
            tx.execute_batch("INSERT OR IGNORE INTO embeddings(unit_kind,unit_id,rid,model,content_hash,dim,vec)
                SELECT 'passage',p.passage_id,p.rid,e.model,e.content_hash,e.dim,e.vec
                FROM passages p JOIN saved_vectors e USING(rid,heading,text_raw)
                JOIN docs_meta dm ON dm.rid=p.rid WHERE e.unit_kind='passage' AND p.is_refusal=0 AND dm.tier<>'dead'
                UNION ALL SELECT e.unit_kind,t.turn_id,t.rid,e.model,e.content_hash,e.dim,e.vec
                FROM turns t JOIN saved_vectors e ON t.rid=e.rid AND t.ask_raw=e.heading
                    AND (e.unit_kind IN ('question','ask') OR substr(t.ans_raw,1,144)=e.text_raw)
                JOIN docs_meta dm ON dm.rid=t.rid WHERE dm.doc_type='session-excerpt' AND e.unit_kind IN ('lead','question','ask')
                  AND t.is_refusal=0 AND t.is_digest=0 AND dm.tier<>'dead' AND dm.kb_kind='';
                DROP TABLE temp.saved_vectors;")?;
        }
        if !legacy.is_empty() || added + changed + removed > 0 || migrate {
            tx.execute("DELETE FROM term_stats", [])?;
            tx.execute("INSERT INTO term_stats(term, df) SELECT term, COUNT(*) FROM doc_terms GROUP BY term", [])?;
            recompute_causal_fact_supersedes(&tx)?;
            tx.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('built_at', ?1)", params![Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()])?;
        }
        // A cancelled or lexical-only refresh must leave an explicit catch-up signal.
        if added + changed + removed > 0 || migrate {
            tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES ('embed_dirty','1')", [])?;
        }
        if opt_outs_changed {
            tx.execute("INSERT OR REPLACE INTO meta(k,v) VALUES ('session_opt_outs',?1)", [&opt_outs])?;
        }
        tx.commit()?;
    }

    let files_mutated = added + changed + removed > 0;
    if sync_embed {
        sync_missing_embeddings(vault, con, force_rebuild, files_mutated, maintenance);
    }
    let _ = sync_cocite_jsonl(vault, con);

    let mut tiers = BTreeMap::new();
    if let Ok(mut stmt) = con.prepare("SELECT tier, COUNT(*) FROM docs_meta GROUP BY tier") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?))) {
            for (t, c) in rows.flatten() { tiers.insert(t, c); }
        }
    }
    let docs = con.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap_or(0);
    let built_at = con.query_row("SELECT v FROM meta WHERE k='built_at'", [], |r| r.get(0)).unwrap_or_default();

    Ok(RefreshStats {
        cache: cache_path(vault).to_string_lossy().to_string(),
        built_at, tiers, added, changed, removed, docs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn concurrent_connect_and_query_during_refresh_zero_busy_errors() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-idx-conc-{nanos}"));
        let (vault, db_path) = (root.join("vault"), root.join("recall.sqlite"));
        fs::create_dir_all(vault.join("02 经验与方法")).unwrap();
        for i in 0..16 {
            fs::write(vault.join(format!("02 经验与方法/doc-{i}.md")),
                      format!("---\ntitle: Concurrent Doc {i}\nstatus: active\n---\n\n# Concurrent Doc {i}\n\nSQLite WAL concurrent connect test item {i}.\n")).unwrap();
        }
        let mut init_con = connect(&db_path).expect("initial connect");
        assert_eq!(refresh(&vault, &mut init_con, false).unwrap().docs, 16);
        drop(init_con);

        let done = Arc::new(AtomicBool::new(false));
        let (done_w, vault_w, db_w) = (Arc::clone(&done), vault.clone(), db_path.clone());
        let writer = thread::spawn(move || {
            let mut wcon = connect(&db_w).expect("writer connect");
            for round in 0..15 {
                fs::write(vault_w.join("02 经验与方法/doc-0.md"),
                          format!("---\ntitle: Concurrent Doc 0\nstatus: active\n---\n\n# Concurrent Doc 0\n\nSQLite WAL concurrent connect round {round} payload {}.\n", "x".repeat(round * 3 + 1))).unwrap();
                refresh(&vault_w, &mut wcon, false).expect("writer refresh");
            }
            done_w.store(true, Ordering::Release);
        });
        let mut readers = Vec::new();
        for r_idx in 0..6 {
            let (db_r, vault_r, done_r) = (db_path.clone(), vault.clone(), Arc::clone(&done));
            readers.push(thread::spawn(move || {
                let mut count = 0usize;
                while count < 25 || !done_r.load(Ordering::Acquire) {
                    let mut rcon = connect(&db_r).unwrap_or_else(|e| panic!("reader {r_idx} Failed to open recall index: {e}"));
                    let docs: i64 = rcon.query_row("SELECT COUNT(*) FROM docs_meta", [], |r| r.get(0)).unwrap();
                    assert!(docs >= 16);
                    let res = crate::recall::recall(&vault_r, &mut rcon, "SQLite WAL concurrent connect", "", 3, 1, false, true);
                    assert!(!res.hits.is_empty());
                    count += 1;
                    if count >= 80 { break; }
                }
            }));
        }
        writer.join().unwrap();
        for r in readers { r.join().unwrap(); }
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn scan_and_recall_follows_symlink_views_scoped_to_underscore() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-sym-view-{nanos}"));
        let ns_a = root.join("alice");
        let ns_b = root.join("bob");
        let solo = root.join("solo");
        let corpus = root.join("corpus");
        let view_a = root.join("view_a");
        let view_b = root.join("view_b");
        let view_solo = root.join("view_solo");
        for d in [&ns_a, &ns_b, &solo, &view_a, &view_b, &view_solo] { fs::create_dir_all(d).unwrap(); }
        fs::create_dir_all(corpus.join("02 经验与方法")).unwrap();
        fs::write(ns_a.join("diet.md"), "---\nkey: \"diet\"\nstatus: active\n---\n\nAlice is vegetarian and never eats fish.\n").unwrap();
        fs::write(ns_a.join("pet.md"), "---\nkey: \"pet\"\nstatus: active\n---\n\nAlice has a dog called Biscuit who is afraid of thunder.\n").unwrap();
        fs::write(ns_b.join("diet.md"), "---\nkey: \"diet\"\nstatus: active\n---\n\nBob is allergic to peanuts and loves spicy ramen.\n").unwrap();
        fs::write(ns_b.join("car.md"), "---\nkey: \"car\"\nstatus: active\n---\n\nBob drives an old red Volvo estate.\n").unwrap();
        fs::write(solo.join("Weekend plans.md"), "Alice goes climbing in Fontainebleau most weekends.\n").unwrap();
        fs::write(corpus.join("02 经验与方法/note.md"), "---\ntitle: note\nstatus: active\n---\n\nAlice also visits fish markets.\n").unwrap();

        for (target, v) in [(&ns_a, &view_a), (&ns_b, &view_b), (&solo, &view_solo)] {
            std::os::unix::fs::symlink(target, v.join("_")).unwrap();
            std::os::unix::fs::symlink(&corpus, v.join("__corpus0")).unwrap();
        }

        let mut con_a = connect(&root.join("idx_a.sqlite")).unwrap();
        assert_eq!(refresh(&view_a, &mut con_a, false).unwrap().docs, 3);
        let res_fish = crate::recall::recall(&view_a, &mut con_a, "does eat fish", "_", 10, 1, false, true);
        assert_eq!(res_fish.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), vec!["_/diet.md"]);
        let res_dog = crate::recall::recall(&view_a, &mut con_a, "what is the dog called", "_", 10, 1, false, true);
        assert_eq!(res_dog.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), vec!["_/pet.md"]);
        let res_peanuts_a = crate::recall::recall(&view_a, &mut con_a, "is allergic to peanuts", "_", 10, 1, false, true);
        assert!(res_peanuts_a.hits.is_empty(), "alice unexpectedly hit {:?}", res_peanuts_a.hits);

        let mut con_b = connect(&root.join("idx_b.sqlite")).unwrap();
        assert_eq!(refresh(&view_b, &mut con_b, false).unwrap().docs, 3);
        let res_peanuts_b = crate::recall::recall(&view_b, &mut con_b, "is allergic to peanuts", "_", 10, 1, false, true);
        assert_eq!(res_peanuts_b.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), vec!["_/diet.md"]);

        let mut con_s = connect(&root.join("idx_s.sqlite")).unwrap();
        assert_eq!(refresh(&view_solo, &mut con_s, false).unwrap().docs, 2);
        let res_climb = crate::recall::recall(&view_solo, &mut con_s, "where does go climbing", "_", 10, 1, false, true);
        assert_eq!(res_climb.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), vec!["_/Weekend plans.md"]);

        // Multi-subdir prefix ("users",) must NOT include zero-strong subword noise from alice/pet ("called" ~= "alle" in "allergic")
        let ns_users = root.join("users");
        let view_users = root.join("view_users");
        for sub in ["alice/memories", "bob/memories"] { fs::create_dir_all(ns_users.join(sub)).unwrap(); }
        fs::create_dir_all(&view_users).unwrap();
        fs::write(ns_users.join("alice/memories/diet.md"), "---\nkey: \"diet\"\nstatus: active\n---\n\nAlice is vegetarian and never eats fish.\n").unwrap();
        fs::write(ns_users.join("alice/memories/pet.md"), "---\nkey: \"pet\"\nstatus: active\n---\n\nAlice has a dog called Biscuit who is afraid of thunder.\n").unwrap();
        fs::write(ns_users.join("bob/memories/diet.md"), "---\nkey: \"diet\"\nstatus: active\n---\n\nBob is allergic to peanuts and loves spicy ramen.\n").unwrap();
        fs::write(ns_users.join("bob/memories/car.md"), "---\nkey: \"car\"\nstatus: active\n---\n\nBob drives an old red Volvo estate.\n").unwrap();
        std::os::unix::fs::symlink(&ns_users, view_users.join("_")).unwrap();
        std::os::unix::fs::symlink(&corpus, view_users.join("__corpus0")).unwrap();
        let mut con_u = connect(&root.join("idx_u.sqlite")).unwrap();
        assert_eq!(refresh(&view_users, &mut con_u, false).unwrap().docs, 5);
        let res_u = crate::recall::recall(&view_users, &mut con_u, "is allergic to peanuts", "_", 30, 1, false, true);
        assert_eq!(res_u.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), vec!["_/bob/memories/diet.md"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_with_embed_false_marks_embed_dirty_until_all_passages_embedded() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-embed-dirty-{nanos}"));
        let vault = root.join("vault");
        fs::create_dir_all(vault.join("02 经验与方法")).unwrap();
        fs::write(
            vault.join("02 经验与方法").join("note.md"),
            "---\ntitle: Dirty Test\nstatus: active\n---\n\n# Dirty Test\n\nDeferred embedding state check.\n",
        )
        .unwrap();

        let mut con = connect(&root.join("idx.sqlite")).unwrap();
        let st = refresh_with_embed(&vault, &mut con, false, false).unwrap();
        assert_eq!(st.docs, 1);
        let dirty: Option<String> = con
            .query_row("SELECT v FROM meta WHERE k = 'embed_dirty'", [], |r| r.get(0))
            .ok();
        assert_eq!(dirty.as_deref(), Some("1"));

        // Simulating a concurrent import-bg leaving an unembedded passage must NOT clear embed_dirty.
        clear_embed_dirty_if_complete(&con, "multilingual-e5-small");
        let still_dirty: Option<String> = con
            .query_row("SELECT v FROM meta WHERE k = 'embed_dirty'", [], |r| r.get(0))
            .ok();
        assert_eq!(still_dirty.as_deref(), Some("1"));

        // Once all active non-refusal passages have embeddings for this model, embed_dirty is cleared.
        con.execute(
            "INSERT INTO embeddings(unit_kind, unit_id, rid, model, content_hash, dim, vec)
             SELECT 'passage', p.passage_id, p.rid, 'multilingual-e5-small', 'h', 4, X'01020304'
             FROM passages p",
            [],
        )
        .unwrap();
        clear_embed_dirty_if_complete(&con, "multilingual-e5-small");
        let cleared: Option<String> = con
            .query_row("SELECT v FROM meta WHERE k = 'embed_dirty'", [], |r| r.get(0))
            .ok();
        assert!(cleared.is_none());

        let _ = fs::remove_dir_all(&root);
    }
}
