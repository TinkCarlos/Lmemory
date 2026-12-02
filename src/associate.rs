use crate::tokenize::{compact_norm, GENERIC_WORKFLOW_TERMS, LEXICON_GENERIC_ZH};
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use unicode_normalization::UnicodeNormalization;

pub const COCITE_SAT: f64 = 5.0;

static QUOTED_WORDING_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"["“「『]([^"”」』\n]{2,80})["”」』]"#).unwrap());
static WORDING_CHANGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"["“「『]([^"”」』\n]{2,80})["”」』]\s*(?:统一)?\s*(?:改成|改为|改回|换成|换为|替换为)\s*["“「『]([^"”」』\n]{2,80})["”」』]"#)
        .unwrap()
});
static REJECT_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)不要(?:再)?用|不能(?:再)?用|不(?:得|宜|应|该|建议|采用|支持|使用|显示)|弃用|禁止|禁用|\b(?:not|never|obsolete|invalid|deprecated)\b")
        .unwrap()
});
static PAST_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)旧(?:称|文案|用语|说法)|原(?:称|文案|用语|说法)|曾(?:用|称)|此前|之前|历史|\b(?:previously|formerly|old wording|old label)\b")
        .unwrap()
});
static PENDING_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)待(?:核对|确认|检查)|是否|有没有|\b(?:verify whether|check whether)\b")
        .unwrap()
});
static HEADING_LEVEL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(#{1,6})\s+(.*)$").unwrap());
static CHANGE_SENTENCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:[。！？；!?;]\s*|\.\s+)").unwrap());

#[derive(Debug, Clone, Serialize)]
pub struct ViaStep {
    pub kind: String, // link | supersedes | session | day | cocite | words
    pub from: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AssocHit {
    pub rel: String,
    pub tier: String,
    pub status: String,
    pub how: String,
    pub score: f64,
    pub via: Vec<ViaStep>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConflictInfo {
    pub newer: String,
    pub newer_day: String,
    pub older: String,
    pub older_day: String,
    pub sure: bool,
    pub reorder: bool,
}

pub fn weight_of(kind: &str) -> f64 {
    match kind {
        "supersedes" => 0.85,
        "link" => 0.65,
        "cocite" => 0.55,
        "session" => 0.40,
        "day" => 0.22,
        "words" => 0.30,
        _ => 0.0,
    }
}

pub fn resolve_name(con: &Connection, key: &str) -> Option<String> {
    let nk = compact_norm(key);
    if nk.is_empty() {
        return None;
    }
    con.query_row(
        "SELECT rel FROM names WHERE key = ?1 ORDER BY length(rel) ASC, rel ASC LIMIT 1",
        params![nk],
        |r| r.get(0),
    )
    .ok()
}

/// Return `(replaces, replaced_by)` for `rel` by inspecting `supersedes` edges and frontmatter direction.
pub fn supersede_sides(con: &Connection, vault: &Path, rel: &str) -> (Vec<String>, Vec<String>) {
    let mut replaces = Vec::new();
    let mut replaced_by = Vec::new();

    // Outgoing edges declared on `rel`
    if let Ok(raw) = fs::read_to_string(vault.join(rel)) {
        let (meta, _) = crate::markdown::split_frontmatter(&raw);
        for k in ["supersedes", "replaces"] {
            if let Some(v) = meta.get(k) {
                for item in crate::markdown::extract_wikilinks(v)
                    .into_iter()
                    .chain(v.split(';').map(|s| {
                        s.trim()
                            .trim_start_matches("[[")
                            .trim_end_matches("]]")
                            .to_string()
                    }))
                {
                    if let Some(target) = resolve_name(con, &item) {
                        if target != rel && !replaces.contains(&target) {
                            replaces.push(target);
                        }
                    }
                }
            }
        }
        for k in ["superseded_by", "replaced_by"] {
            if let Some(v) = meta.get(k) {
                for item in crate::markdown::extract_wikilinks(v)
                    .into_iter()
                    .chain(v.split(';').map(|s| {
                        s.trim()
                            .trim_start_matches("[[")
                            .trim_end_matches("]]")
                            .to_string()
                    }))
                {
                    if let Some(target) = resolve_name(con, &item) {
                        if target != rel && !replaced_by.contains(&target) {
                            replaced_by.push(target);
                        }
                    }
                }
            }
        }
    }

    // Incoming edges from other pages pointing to `rel`'s name keys
    if let Ok(mut stmt) = con.prepare("SELECT key FROM names WHERE rel = ?1") {
        let my_keys: Vec<String> = stmt
            .query_map(params![rel], |r| r.get(0))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect();
        for mk in my_keys {
            if let Ok(mut estmt) = con
                .prepare("SELECT DISTINCT rel FROM edges WHERE kind = 'supersedes' AND key = ?1 AND rel <> ?2")
            {
                let others: Vec<String> = estmt
                    .query_map(params![mk, rel], |r| r.get(0))
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .collect();
                for other in others {
                    if let Ok(raw) = fs::read_to_string(vault.join(&other)) {
                        let (ometa, _) = crate::markdown::split_frontmatter(&raw);
                        let other_replaces_me = ["supersedes", "replaces"].iter().any(|k| {
                            ometa
                                .get(*k)
                                .map_or(false, |v| compact_norm(v).contains(&mk))
                        });
                        if other_replaces_me && !replaced_by.contains(&other) {
                            replaced_by.push(other);
                        } else if !other_replaces_me && !replaces.contains(&other) {
                            replaces.push(other);
                        }
                    }
                }
            }
        }
    }

    (replaces, replaced_by)
}

/// Associative spread around top direct hits.
pub fn spread(
    con: &Connection,
    seeds: &[(String, f64)], // (rel, norm_weight)
    exclude: &HashSet<String>,
    scope_prefix: &str,
    limit: usize,
) -> Vec<AssocHit> {
    if seeds.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut accum: HashMap<String, (f64, Vec<ViaStep>)> = HashMap::new();
    let max_seed = seeds
        .iter()
        .map(|(_, s)| *s)
        .fold(0.0_f64, f64::max)
        .max(1.0);

    let mut add_cand = |cand: String, delta: f64, step: ViaStep| {
        if exclude.contains(&cand) {
            return;
        }
        if !scope_prefix.is_empty()
            && cand != scope_prefix
            && !cand.starts_with(&format!("{scope_prefix}/"))
        {
            return;
        }
        let entry = accum.entry(cand).or_insert_with(|| (0.0, Vec::new()));
        entry.0 += delta;
        if !entry
            .1
            .iter()
            .any(|v| v.kind == step.kind && v.from == step.from)
        {
            entry.1.push(step);
        }
    };

    for (src_rel, raw_sc) in seeds.iter().take(3) {
        let seed_w = (*raw_sc / max_seed).clamp(0.15, 1.0);

        // 1. Outgoing wikilinks & supersedes
        if let Ok(mut stmt) =
            con.prepare("SELECT kind, key FROM edges WHERE rel = ?1 AND kind IN ('link', 'supersedes')")
        {
            let rows: Vec<(String, String)> = stmt
                .query_map(params![src_rel], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for (kind, key) in rows {
                if let Some(target) = resolve_name(con, &key) {
                    if &target != src_rel {
                        add_cand(
                            target,
                            seed_w * weight_of(&kind),
                            ViaStep {
                                kind,
                                from: src_rel.clone(),
                                words: Vec::new(),
                            },
                        );
                    }
                }
            }
        }

        // 2. Same session
        if let Ok(mut stmt) =
            con.prepare("SELECT key FROM edges WHERE rel = ?1 AND kind = 'session'")
        {
            let keys: Vec<String> = stmt
                .query_map(params![src_rel], |r| r.get(0))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for skey in keys {
                if let Ok(mut pstmt) = con.prepare(
                    "SELECT rel FROM edges WHERE kind = 'session' AND key = ?1 AND rel <> ?2 LIMIT 12",
                ) {
                    let peers: Vec<String> = pstmt
                        .query_map(params![skey, src_rel], |r| r.get(0))
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .collect();
                    let hub = (peers.len().max(1) as f64).sqrt();
                    for p in peers {
                        add_cand(
                            p,
                            seed_w * weight_of("session") / hub,
                            ViaStep {
                                kind: "session".to_string(),
                                from: src_rel.clone(),
                                words: Vec::new(),
                            },
                        );
                    }
                }
            }
        }

        // 3. Co-citations
        if let Ok(mut stmt) = con.prepare(
            "SELECT b, w FROM cocite WHERE a = ?1 UNION ALL SELECT a, w FROM cocite WHERE b = ?1",
        ) {
            let pairs: Vec<(String, f64)> = stmt
                .query_map(params![src_rel], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .collect();
            for (other, w) in pairs {
                let strength = seed_w * weight_of("cocite") * (w / COCITE_SAT).min(1.0);
                add_cand(
                    other,
                    strength,
                    ViaStep {
                        kind: "cocite".to_string(),
                        from: src_rel.clone(),
                        words: Vec::new(),
                    },
                );
            }
        }

        // 4. Shared rare words (df <= 8)
        if let Ok(src_rid) =
            con.query_row("SELECT rid FROM files WHERE rel = ?1", params![src_rel], |r| {
                r.get::<_, i64>(0)
            })
        {
            if let Ok(mut stmt) = con.prepare(
                "SELECT dt2.rid, dm.rel, dt1.term
                 FROM doc_terms dt1
                 JOIN term_stats ts ON ts.term = dt1.term
                 JOIN doc_terms dt2 ON dt2.term = dt1.term AND dt2.rid <> dt1.rid
                 JOIN docs_meta dm ON dm.rid = dt2.rid
                 WHERE dt1.rid = ?1 AND ts.df <= 6 AND dm.tier <> 'dead' AND dm.kb_kind = ''
                 LIMIT 60",
            ) {
                let mut by_other: HashMap<String, Vec<String>> = HashMap::new();
                if let Ok(rows) = stmt.query_map(params![src_rid], |r| {
                    Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                }) {
                    for row in rows.flatten() {
                        let (orel, term) = row;
                        if GENERIC_WORKFLOW_TERMS.contains(term.as_str())
                            || LEXICON_GENERIC_ZH.contains(&term)
                        {
                            continue;
                        }
                        let list = by_other.entry(orel).or_default();
                        if list.len() < 4 && !list.contains(&term) {
                            list.push(term);
                        }
                    }
                }
                for (orel, shared) in by_other {
                    if shared.len() >= 2 {
                        let delta = seed_w * weight_of("words") * (shared.len() as f64 * 0.25).min(1.0);
                        add_cand(
                            orel,
                            delta,
                            ViaStep {
                                kind: "words".to_string(),
                                from: src_rel.clone(),
                                words: shared,
                            },
                        );
                    }
                }
            }
        }
    }

    let mut results = Vec::new();
    for (rel, (score, via)) in accum {
        if score < 0.08 {
            continue;
        }
        if let Ok((tier, status, how, kb_kind)) = con.query_row(
            "SELECT tier, status, how, kb_kind FROM docs_meta WHERE rel = ?1",
            params![rel],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        ) {
            if tier == "dead" || !kb_kind.is_empty() {
                continue;
            }
            results.push(AssocHit {
                rel,
                tier,
                status,
                how,
                score: (score * 10000.0).round() / 10000.0,
                via,
            });
        }
    }
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.rel.cmp(&b.rel))
    });
    results.truncate(limit);
    results
}

/// Current text only, leaving explicitly pending sections out of wording comparisons.
pub fn settled_clauses(body: &str) -> Vec<String> {
    let mut clauses = Vec::new();
    let mut pending_level = 0usize;
    let norm: String = body.nfkc().collect::<String>().to_lowercase();
    for line in norm.lines() {
        if let Some(caps) = HEADING_LEVEL_RE.captures(line) {
            let level = caps[1].len();
            if pending_level > 0 && level <= pending_level {
                pending_level = 0;
            }
            if pending_level == 0 && PENDING_WORDING_RE.is_match(&caps[2]) {
                pending_level = level;
            }
        }
        if pending_level == 0 {
            for part in CHANGE_SENTENCE_RE.split(line) {
                let s = part.trim();
                if !s.is_empty() {
                    clauses.push(s.to_string());
                }
            }
        }
    }
    clauses
}

/// A quoted rename yields no disagreement if the peer already uses the new wording.
pub fn agrees_with_wording_change(old_raw: &str, new_raw: &str, peer_clauses: &[String]) -> bool {
    let old: String = old_raw.nfkc().collect::<String>().to_lowercase();
    let new: String = new_raw.nfkc().collect::<String>().to_lowercase();
    if old.is_empty() || new.is_empty() || old.contains(&new) || new.contains(&old) {
        return false;
    }
    let mut agrees = false;
    for clause in peer_clauses {
        if !clause.contains(&old) && !clause.contains(&new) {
            continue;
        }
        let context = QUOTED_WORDING_RE.replace_all(clause, "");
        if PENDING_WORDING_RE.is_match(&context) || context.trim_end().ends_with('?') || context.trim_end().ends_with('？') {
            continue;
        }
        let rejects = REJECT_WORDING_RE.is_match(&context);
        if clause.contains(&new) && rejects {
            return false;
        }
        if let Some(caps) = WORDING_CHANGE_RE.captures(clause) {
            if caps[1] == old && caps[2] == new {
                agrees = true;
                continue;
            }
        }
        if clause.contains(&old) && !(PAST_WORDING_RE.is_match(&context) || rejects) {
            return false;
        }
        if clause.contains(&new) {
            agrees = true;
        }
    }
    agrees
}

fn wording_change_agreed(newer_body: &str, older_body: &str) -> bool {
    let mut renames: Vec<(String, String)> = Vec::new();
    for line in newer_body.lines() {
        for caps in WORDING_CHANGE_RE.captures_iter(line) {
            renames.push((caps[1].to_string(), caps[2].to_string()));
        }
    }
    if renames.is_empty() {
        return false;
    }
    let peer = settled_clauses(older_body);
    renames
        .iter()
        .all(|(old, new)| agrees_with_wording_change(old, new, &peer))
}

/// Detect date-based conflict between top two live rule/project/correction pages on the same topic
/// and promote the newer page to #1 if `LMEMORY_CONFLICT` is enabled.
pub fn resolve_top_conflict(
    vault: &Path,
    hits: &mut [(String, String, String, String, f64)], // (rel, tier, status, date, score)
) -> Option<ConflictInfo> {
    if !crate::config::env_flag_on("LMEMORY_CONFLICT", true) || hits.len() < 2 {
        return None;
    }
    let (rel0, tier0, status0, day0, sc0) = hits[0].clone();
    let (rel1, tier1, status1, day1, sc1) = hits[1].clone();
    if day0.len() != 10 || day1.len() != 10 || sc1 * 2.2 < sc0 {
        return None;
    }
    if tier0 == "dead"
        || tier1 == "dead"
        || crate::markdown::DEAD_STATUSES.contains(&status0.as_str())
        || crate::markdown::DEAD_STATUSES.contains(&status1.as_str())
        || (tier0 == "log" && tier1 == "log")
    {
        return None;
    }
    if day0 == day1 {
        return None;
    }
    let (newer_rel, older_rel) = if day1 > day0 { (&rel1, &rel0) } else { (&rel0, &rel1) };
    if let (Ok(new_txt), Ok(old_txt)) = (
        fs::read_to_string(vault.join(newer_rel)),
        fs::read_to_string(vault.join(older_rel)),
    ) {
        let (_, new_body) = crate::markdown::split_frontmatter(&new_txt);
        let (_, old_body) = crate::markdown::split_frontmatter(&old_txt);
        if wording_change_agreed(new_body, old_body) {
            return None;
        }
    }
    if day1 > day0 {
        hits.swap(0, 1);
        Some(ConflictInfo {
            newer: rel1,
            newer_day: day1,
            older: rel0,
            older_day: day0,
            sure: true,
            reorder: true,
        })
    } else {
        Some(ConflictInfo {
            newer: rel0,
            newer_day: day0,
            older: rel1,
            older_day: day1,
            sure: true,
            reorder: false,
        })
    }
}

pub fn reinforce_cocite(vault: &Path, pages: &[String], delta: f64) {
    if pages.len() < 2 {
        return;
    }
    let dir = crate::config::state_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!(
        "cocite-{}.jsonl",
        crate::index::legacy_vault_sha12(vault)
    ));
    let mut weights: BTreeMap<(String, String), f64> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(&path) {
        for line in raw.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if let (Some(a), Some(b), Some(w)) = (
                    v.get("a").and_then(|x| x.as_str()),
                    v.get("b").and_then(|x| x.as_str()),
                    v.get("w").and_then(|x| x.as_f64()),
                ) {
                    let key = if a <= b {
                        (a.to_string(), b.to_string())
                    } else {
                        (b.to_string(), a.to_string())
                    };
                    weights.insert(key, w);
                }
            }
        }
    }
    let top = &pages[..pages.len().min(3)];
    for i in 0..top.len() {
        for j in (i + 1)..top.len() {
            if top[i] == top[j] {
                continue;
            }
            let key = if top[i] <= top[j] {
                (top[i].clone(), top[j].clone())
            } else {
                (top[j].clone(), top[i].clone())
            };
            *weights.entry(key).or_insert(0.0) += delta;
        }
    }
    let mut out = String::new();
    for ((a, b), w) in weights {
        out.push_str(&format!(
            "{}\n",
            serde_json::json!({"a": a, "b": b, "w": (w * 100.0).round() / 100.0})
        ));
    }
    let _ = crate::config::atomic_write(&path, out.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wording_change_agreement_suppresses_false_conflict() {
        let peer_ok = settled_clauses(
            "统一使用 \"Lmemory\" 作为项目名称。\n## 待核对\n是否还需要提 \"KRouter\"？",
        );
        assert!(agrees_with_wording_change("KRouter", "Lmemory", &peer_ok));

        let peer_old = settled_clauses("继续使用 \"KRouter\" 处理请求。");
        assert!(!agrees_with_wording_change("KRouter", "Lmemory", &peer_old));

        let peer_reject = settled_clauses("不要再用 \"Lmemory\" 这个称呼。");
        assert!(!agrees_with_wording_change("KRouter", "Lmemory", &peer_reject));
    }
}
