use crate::config::expand_tilde;
use crate::kb;
use crate::markdown::{in_force, is_question_text, split_frontmatter};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{compact_norm, literal_upper_identifiers};
use crate::zones::{self, DEFAULT_CANONICAL_PSV};
use chrono::Local;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const LOCK_BAND: i32 = 500;

#[derive(Debug, Clone)]
pub struct AliasRow {
    pub id: String,
    pub aliases: Vec<String>,
    pub rel: String,
    pub anchor: String,
}

#[derive(Debug, Clone)]
pub struct LockHit {
    pub id: String,
    pub alias: String,
    pub kind: &'static str,
    pub rel: String,
    pub anchor: String,
    pub correction_first: bool,
}

#[derive(Debug, Clone)]
pub struct ConflictTie {
    pub left_id: String,
    pub left_alias: String,
    pub left_rel: String,
    pub right_id: String,
    pub right_alias: String,
    pub right_rel: String,
}

#[derive(Debug, Clone)]
pub struct Suggestion {
    pub id: String,
    pub alias: String,
    pub rel: String,
    pub score: i32,
}

pub fn map_path_for(vault: &Path) -> (PathBuf, bool) {
    if let Some(m) = env::var("LMEMORY_MAP").ok().filter(|s| !s.trim().is_empty()) {
        return (expand_tilde(&m), true);
    }
    let p = zones::path(vault, "90 系统文件/canonical_sources.psv");
    let exists = p.is_file();
    (p, exists)
}

pub fn load_rows(vault: &Path) -> Vec<AliasRow> {
    let (mp, exists) = map_path_for(vault);
    let raw = if exists { fs::read_to_string(&mp).unwrap_or_default() } else { DEFAULT_CANONICAL_PSV.to_string() };
    parse_rows(&raw, vault)
}

pub fn parse_rows(raw: &str, vault: &Path) -> Vec<AliasRow> {
    raw.lines().filter_map(|line| {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') { return None; }
        let parts: Vec<&str> = s.splitn(4, '|').collect();
        if parts.len() < 4 { return None; }
        let id = parts[0].trim().to_string();
        let aliases: Vec<String> = parts[1].split(';').map(str::trim).filter(|a| !a.is_empty()).map(String::from).collect();
        let rel = zones::real(vault, parts[2].trim());
        let anchor = parts[3].trim().to_string();
        (!id.is_empty() && !aliases.is_empty() && !rel.is_empty()).then_some(AliasRow { id, aliases, rel, anchor })
    }).collect()
}

fn anchor_grounded_in_body(body: &str, anchor: &str) -> bool {
    let norm_a = compact_norm(anchor);
    if norm_a.is_empty() { return false; }
    let lines: Vec<&str> = body.lines().collect();
    for (idx, &line) in lines.iter().enumerate() {
        let s = line.trim();
        if s.is_empty() || s.contains("⚠ 已改") || s.contains("⚠ changed") || is_question_text(s) { continue; }
        if lines.get(idx + 1).is_some_and(|nl| nl.contains("⚠ 已改") || nl.contains("⚠ changed")) { continue; }
        let norm_l = compact_norm(s);
        if norm_l == norm_a || (norm_a.chars().count() >= 4 && norm_l.contains(&norm_a)) { return true; }
    }
    false
}

pub fn alias_score(query: &str, alias: &str) -> i32 {
    let (nq, na) = (compact_norm(query), compact_norm(alias));
    if nq.is_empty() || na.is_empty() { return 0; }
    if nq == na { return 1000; }
    let (ql, al) = (nq.chars().count(), na.chars().count());
    if al >= 3 && nq.contains(&na) {
        return if al * 2 >= ql { 700 } else { 300 + ((al * 200) / ql.max(1)) as i32 };
    }
    if ql >= 3 && na.contains(&nq) {
        return if ql * 2 >= al { 520 } else { 120 + ((ql * 200) / al.max(1)) as i32 };
    }
    let common = nq.chars().zip(na.chars()).take_while(|(a, b)| a == b).count();
    if common >= 2 { (common * 30).min(180) as i32 } else { 0 }
}

fn page_eligible_for_lock(vault: &Path, row: &AliasRow, query: &str, today: &str) -> Option<bool> {
    let p = zones::normalize_inside_vault(vault, &row.rel).ok().filter(|p| p.is_file())?;
    if kb::is_kb_rel(vault, &row.rel) { return None; }
    let text = fs::read_to_string(&p).ok()?;
    let (meta, body) = split_frontmatter(&text);
    if is_secret_page(&zones::canon(vault, &row.rel), &meta) || meta.get("type").map(String::as_str) == Some("session-excerpt") || !in_force(&meta, today) {
        return None;
    }
    if literal_upper_identifiers(query).iter().any(|id| !text.contains(id)) || !anchor_grounded_in_body(body, &row.anchor) {
        return None;
    }
    Some(meta.get("type").map(String::as_str) == Some("correction") || meta.contains_key("supersedes") || body.contains('→'))
}

pub fn try_lock(vault: &Path, query: &str, rows: &[AliasRow]) -> Result<Option<LockHit>, ConflictTie> {
    let today = env::var("LMEMORY_TODAY").ok().filter(|s| s.len() == 10).unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
    let nq = compact_norm(query);
    let mut scored = Vec::new();
    for row in rows {
        if let Some(alias) = row.aliases.iter().find(|a| compact_norm(a) == nq) {
            if let Some(corr) = page_eligible_for_lock(vault, row, query, &today) {
                scored.push((1000i32, row, alias.clone(), corr));
            }
        }
    }
    if scored.is_empty() { return Ok(None); }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    if scored.len() >= 2 && scored[0].0 == scored[1].0 && scored[0].1.rel != scored[1].1.rel {
        return Err(ConflictTie {
            left_id: scored[0].1.id.clone(), left_alias: scored[0].2.clone(), left_rel: scored[0].1.rel.clone(),
            right_id: scored[1].1.id.clone(), right_alias: scored[1].2.clone(), right_rel: scored[1].1.rel.clone(),
        });
    }
    let (_, row, alias, corr) = &scored[0];
    Ok(Some(LockHit { id: row.id.clone(), alias: alias.clone(), kind: "exact", rel: row.rel.clone(), anchor: redact(&row.anchor), correction_first: *corr }))
}

pub fn suggestions(vault: &Path, query: &str, rows: &[AliasRow], limit: usize) -> Vec<Suggestion> {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let mut out = Vec::new();
    for row in rows {
        let p = vault.join(&row.rel);
        if !p.is_file() { continue; }
        if fs::read_to_string(&p).ok().is_some_and(|t| !in_force(&split_frontmatter(&t).0, &today)) { continue; }
        let mut best = (0, String::new());
        for a in &row.aliases {
            let sc = alias_score(query, a);
            if sc > best.0 { best = (sc, a.clone()); }
        }
        if best.0 >= 25 { out.push(Suggestion { id: row.id.clone(), alias: best.1, rel: row.rel.clone(), score: best.0 }); }
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(limit);
    out
}

pub fn cli_lookup(args: &[String]) -> i32 {
    let (mut vault, mut map_ov, mut query, mut suggest, mut explain, mut limit) = (None, None, String::new(), false, false, 5usize);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--map" if i + 1 < args.len() => { map_ov = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--query" if i + 1 < args.len() => { query = args[i + 1].clone(); i += 2; }
            "--route" if i + 1 < args.len() => i += 2,
            "--limit" if i + 1 < args.len() => { limit = args[i + 1].parse().unwrap_or(5); i += 2; }
            "--suggest" => { suggest = true; i += 1; }
            "--explain" => { explain = true; i += 1; }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { eprintln!("vault is required"); return 2; };
    let rows = map_ov.map_or_else(|| load_rows(&v), |mp| parse_rows(&fs::read_to_string(mp).unwrap_or_default(), &v));
    if explain {
        match try_lock(&v, &query, &rows) {
            Err(tie) => println!("conflict: yes\nconflict_kind: alias_tie\nconflict_left: {} -> {}\nconflict_right: {} -> {}\nhost_prompt: Two pages claim '{}': {} and {}. Ask the user which one holds.",
                tie.left_alias, tie.left_rel, tie.right_alias, tie.right_rel, query, tie.left_rel, tie.right_rel),
            Ok(_) => println!("conflict: no"),
        }
        return 0;
    }
    if suggest {
        for s in suggestions(&v, &query, &rows, limit) { println!("{}|{}|{}|{}", s.id, s.alias, s.rel, s.score); }
        return 0;
    }
    if query.trim().is_empty() { return 2; }
    match try_lock(&v, &query, &rows) {
        Ok(Some(h)) => { println!("{}|{}|{}", h.id, h.rel, h.anchor); 0 }
        _ => 1,
    }
}
