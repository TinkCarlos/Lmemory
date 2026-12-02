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
    pub kind: &'static str, // exact | inside | part | token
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
    if let Ok(m) = env::var("LMEMORY_MAP") {
        if !m.trim().is_empty() {
            return (expand_tilde(&m), true);
        }
    }
    let p = zones::path(vault, "90 系统文件/canonical_sources.psv");
    if p.is_file() {
        (p, true)
    } else {
        (p, false)
    }
}

pub fn load_rows(vault: &Path) -> Vec<AliasRow> {
    let (mp, exists) = map_path_for(vault);
    let raw = if exists {
        fs::read_to_string(&mp).unwrap_or_default()
    } else {
        DEFAULT_CANONICAL_PSV.to_string()
    };
    parse_rows(&raw, vault)
}

pub fn parse_rows(raw: &str, vault: &Path) -> Vec<AliasRow> {
    let mut rows = Vec::new();
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = s.splitn(4, '|').collect();
        if parts.len() < 4 {
            continue;
        }
        let id = parts[0].trim().to_string();
        let aliases: Vec<String> = parts[1]
            .split(';')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(String::from)
            .collect();
        let raw_rel = parts[2].trim();
        let rel = zones::real(vault, raw_rel);
        let anchor = parts[3].trim().to_string();
        if !id.is_empty() && !aliases.is_empty() && !rel.is_empty() {
            rows.push(AliasRow {
                id,
                aliases,
                rel,
                anchor,
            });
        }
    }
    rows
}

fn anchor_grounded_in_body(body: &str, anchor: &str) -> bool {
    let norm_a = compact_norm(anchor);
    if norm_a.is_empty() {
        return false;
    }
    let lines: Vec<&str> = body.lines().collect();
    for (idx, &line) in lines.iter().enumerate() {
        let s = line.trim();
        if s.is_empty() || s.contains("⚠ 已改") || s.contains("⚠ changed") || is_question_text(s)
        {
            continue;
        }
        if let Some(next_l) = lines.get(idx + 1) {
            if next_l.contains("⚠ 已改") || next_l.contains("⚠ changed") {
                continue;
            }
        }
        let norm_l = compact_norm(s);
        if norm_l == norm_a || (norm_a.chars().count() >= 4 && norm_l.contains(&norm_a)) {
            return true;
        }
    }
    false
}

pub fn alias_score(query: &str, alias: &str) -> i32 {
    let nq = compact_norm(query);
    let na = compact_norm(alias);
    if nq.is_empty() || na.is_empty() {
        return 0;
    }
    if nq == na {
        return 1000;
    }
    let q_len = nq.chars().count();
    let a_len = na.chars().count();
    if a_len >= 3 && nq.contains(&na) {
        if a_len * 2 >= q_len {
            return 700;
        }
        return 300 + ((a_len * 200) / q_len.max(1)) as i32;
    }
    if q_len >= 3 && na.contains(&nq) {
        if q_len * 2 >= a_len {
            return 520;
        }
        return 120 + ((q_len * 200) / a_len.max(1)) as i32;
    }
    // Prefix or token overlap hint score (< LOCK_BAND, used for suggestions)
    let mut common = 0usize;
    for (ca, cb) in nq.chars().zip(na.chars()) {
        if ca == cb {
            common += 1;
        } else {
            break;
        }
    }
    if common >= 2 {
        return (common * 30).min(180) as i32;
    }
    0
}

fn page_eligible_for_lock(vault: &Path, row: &AliasRow, query: &str, today: &str) -> Option<bool> {
    let p = match zones::normalize_inside_vault(vault, &row.rel) {
        Ok(p) if p.is_file() => p,
        _ => return None,
    };
    if kb::is_kb_rel(vault, &row.rel) {
        return None;
    }
    let text = fs::read_to_string(&p).ok()?;
    let (meta, body) = split_frontmatter(&text);
    let canon_rel = zones::canon(vault, &row.rel);
    if is_secret_page(&canon_rel, &meta) {
        return None;
    }
    if meta.get("type").map(|s| s.as_str()) == Some("session-excerpt") {
        return None;
    }
    if !in_force(&meta, today) {
        return None;
    }
    for ident in literal_upper_identifiers(query) {
        if !text.contains(&ident) {
            return None;
        }
    }
    if !anchor_grounded_in_body(body, &row.anchor) {
        return None;
    }
    let corr = meta.get("type").map(|s| s.as_str()) == Some("correction")
        || meta.contains_key("supersedes")
        || body.contains("→");
    Some(corr)
}

pub fn try_lock(
    vault: &Path,
    query: &str,
    rows: &[AliasRow],
) -> Result<Option<LockHit>, ConflictTie> {
    let today = env::var("LMEMORY_TODAY")
        .ok()
        .filter(|s| s.len() == 10)
        .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
    let mut scored: Vec<(i32, &AliasRow, String, &'static str, bool)> = Vec::new();
    for row in rows {
        let mut best = 0;
        let mut best_alias = String::new();
        let mut kind = "part";
        // Strict lock requires exact normalized match on whole query (prevents accidental hijacking of specific questions)
        for a in &row.aliases {
            if compact_norm(query) == compact_norm(a) {
                best = 1000;
                best_alias = a.clone();
                kind = "exact";
                break;
            }
        }
        if best >= LOCK_BAND {
            if let Some(corr) = page_eligible_for_lock(vault, row, query, &today) {
                scored.push((best, row, best_alias, kind, corr));
            }
        }
    }
    if scored.is_empty() {
        return Ok(None);
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    if scored.len() >= 2 && scored[0].0 == scored[1].0 && scored[0].1.rel != scored[1].1.rel {
        return Err(ConflictTie {
            left_id: scored[0].1.id.clone(),
            left_alias: scored[0].2.clone(),
            left_rel: scored[0].1.rel.clone(),
            right_id: scored[1].1.id.clone(),
            right_alias: scored[1].2.clone(),
            right_rel: scored[1].1.rel.clone(),
        });
    }
    let (_, top_row, alias, kind, corr) = &scored[0];
    Ok(Some(LockHit {
        id: top_row.id.clone(),
        alias: alias.clone(),
        kind,
        rel: top_row.rel.clone(),
        anchor: redact(&top_row.anchor),
        correction_first: *corr,
    }))
}

pub fn suggestions(vault: &Path, query: &str, rows: &[AliasRow], limit: usize) -> Vec<Suggestion> {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let mut out = Vec::new();
    for row in rows {
        let p = vault.join(&row.rel);
        if !p.is_file() {
            continue;
        }
        if let Ok(txt) = fs::read_to_string(&p) {
            let (meta, _) = split_frontmatter(&txt);
            if !in_force(&meta, &today) {
                continue;
            }
        }
        let mut best = 0;
        let mut best_a = String::new();
        for a in &row.aliases {
            let sc = alias_score(query, a);
            if sc > best {
                best = sc;
                best_a = a.clone();
            }
        }
        if best >= 25 {
            out.push(Suggestion {
                id: row.id.clone(),
                alias: best_a,
                rel: row.rel.clone(),
                score: best,
            });
        }
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(limit);
    out
}

pub fn cli_lookup(args: &[String]) -> i32 {
    let mut vault: Option<PathBuf> = None;
    let mut map_override: Option<PathBuf> = None;
    let mut query = String::new();
    let mut suggest = false;
    let mut explain = false;
    let mut limit = 5usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--map" if i + 1 < args.len() => {
                map_override = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--query" if i + 1 < args.len() => {
                query = args[i + 1].clone();
                i += 2;
            }
            "--route" if i + 1 < args.len() => {
                i += 2;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse().unwrap_or(5);
                i += 2;
            }
            "--suggest" => {
                suggest = true;
                i += 1;
            }
            "--explain" => {
                explain = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("vault is required");
        return 2;
    };
    let rows = if let Some(mp) = map_override {
        let raw = fs::read_to_string(mp).unwrap_or_default();
        parse_rows(&raw, &v)
    } else {
        load_rows(&v)
    };
    if explain {
        match try_lock(&v, &query, &rows) {
            Err(tie) => {
                println!("conflict: yes");
                println!("conflict_kind: alias_tie");
                println!("conflict_left: {} -> {}", tie.left_alias, tie.left_rel);
                println!("conflict_right: {} -> {}", tie.right_alias, tie.right_rel);
                println!(
                    "host_prompt: Two pages claim '{}': {} and {}. Ask the user which one holds.",
                    query, tie.left_rel, tie.right_rel
                );
            }
            Ok(_) => println!("conflict: no"),
        }
        return 0;
    }
    if suggest {
        for s in suggestions(&v, &query, &rows, limit) {
            println!("{}|{}|{}|{}", s.id, s.alias, s.rel, s.score);
        }
        return 0;
    }
    if query.trim().is_empty() {
        return 2;
    }
    match try_lock(&v, &query, &rows) {
        Ok(Some(hit)) => {
            println!("{}|{}|{}", hit.id, hit.rel, hit.anchor);
            0
        }
        _ => 1,
    }
}
