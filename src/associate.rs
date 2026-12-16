use crate::tokenize::{compact_norm, tokens};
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
    Regex::new(r#"["“「『]([^"”」』\n]{2,80})["”」』]\s*(?:统一)?\s*(?:改成|改为|改回|换成|换为|替换为|renamed\s+to|changed\s+to)\s*["“「『]([^"”」』\n]{2,80})["”」』]"#).unwrap()
});
static REJECT_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)不要(?:再)?用|不能(?:再)?用|不(?:得|宜|应|该|建议|采用|支持|使用|显示)|弃用|禁止|禁用|\b(?:not|never|obsolete|invalid|deprecated)\b").unwrap()
});
static PAST_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)旧(?:称|文案|用语|说法)|原(?:称|文案|用语|说法)|曾(?:用|称)|此前|之前|历史|\b(?:previously|formerly|old wording|old label)\b").unwrap()
});
static PENDING_WORDING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)待(?:核对|确认|检查)|是否|有没有|\b(?:verify whether|check whether)\b").unwrap()
});
static HEADING_LEVEL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(#{1,6})\s+(.*)$").unwrap());
static CHANGE_SENTENCE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:[。！？；!?;]\s*|\.\s+)").unwrap());

#[derive(Debug, Clone, Serialize)]
pub struct ViaStep {
    pub kind: String,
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
        "words" => 0.30,
        "day" => 0.22,
        _ => 0.0,
    }
}

pub fn resolve_name(con: &Connection, key: &str) -> Option<String> {
    let nk = compact_norm(key);
    if nk.is_empty() { return None; }
    con.query_row("SELECT rel FROM names WHERE key = ?1 ORDER BY length(rel) ASC, rel ASC LIMIT 1", params![nk], |r| r.get(0)).ok()
}

pub fn supersede_sides(con: &Connection, vault: &Path, rel: &str) -> (Vec<String>, Vec<String>) {
    let (mut replaces, mut replaced_by) = (Vec::new(), Vec::new());
    let collect_targets = |meta: &BTreeMap<String, String>, keys: &[&str], dst: &mut Vec<String>| {
        for k in keys {
            if let Some(v) = meta.get(*k) {
                for item in crate::markdown::extract_wikilinks(v).into_iter().chain(
                    v.split(';').map(|s| s.trim().trim_start_matches("[[").trim_end_matches("]]").to_string()),
                ) {
                    if let Some(target) = resolve_name(con, &item) {
                        if target != rel && !dst.contains(&target) { dst.push(target); }
                    }
                }
            }
        }
    };
    if let Ok(raw) = fs::read_to_string(vault.join(rel)) {
        let (meta, _) = crate::markdown::split_frontmatter(&raw);
        collect_targets(&meta, &["supersedes", "replaces"], &mut replaces);
        collect_targets(&meta, &["superseded_by", "replaced_by"], &mut replaced_by);
    }
    if let Ok(mut stmt) = con.prepare("SELECT key FROM names WHERE rel = ?1") {
        let my_keys: Vec<String> = stmt.query_map(params![rel], |r| r.get(0)).ok().into_iter().flatten().filter_map(Result::ok).collect();
        for mk in my_keys {
            if let Ok(mut estmt) = con.prepare("SELECT DISTINCT rel FROM edges WHERE kind = 'supersedes' AND key = ?1 AND rel <> ?2") {
                let others: Vec<String> = estmt.query_map(params![mk, rel], |r| r.get(0)).ok().into_iter().flatten().filter_map(Result::ok).collect();
                for other in others {
                    if let Ok(raw) = fs::read_to_string(vault.join(&other)) {
                        let (ometa, _) = crate::markdown::split_frontmatter(&raw);
                        let other_replaces_me = ["supersedes", "replaces"].iter().any(|k| ometa.get(*k).is_some_and(|v| compact_norm(v).contains(&mk)));
                        if other_replaces_me && !replaced_by.contains(&other) { replaced_by.push(other); }
                        else if !other_replaces_me && !replaces.contains(&other) { replaces.push(other); }
                    }
                }
            }
        }
    }
    (replaces, replaced_by)
}

pub fn spread(con: &Connection, seeds: &[(String, f64)], exclude: &HashSet<String>, scope_prefix: &str, limit: usize) -> Vec<AssocHit> {
    spread_filtered(con,seeds,exclude,scope_prefix,limit, |_| true)
}

pub(crate) fn spread_filtered(con: &Connection, seeds: &[(String, f64)], exclude: &HashSet<String>,
    scope_prefix: &str, limit: usize, visible: impl Fn(&str)->bool) -> Vec<AssocHit> {
    if seeds.is_empty() || limit == 0 { return Vec::new(); }
    let mut accum: HashMap<String, (f64, Vec<ViaStep>)> = HashMap::new();
    let max_seed = seeds.iter().map(|(_, s)| *s).fold(0.0_f64, f64::max).max(1.0);
    let mut add_cand = |cand: String, delta: f64, step: ViaStep| {
        if exclude.contains(&cand) || (!scope_prefix.is_empty() && cand != scope_prefix && !cand.starts_with(&format!("{scope_prefix}/"))) {
            return;
        }
        let entry = accum.entry(cand).or_insert_with(|| (0.0, Vec::new()));
        entry.0 += delta;
        if !entry.1.iter().any(|v| v.kind == step.kind && v.from == step.from) { entry.1.push(step); }
    };

    for (src_rel, raw_sc) in seeds.iter().take(3) {
        let seed_w = (*raw_sc / max_seed).clamp(0.15, 1.0);
        if let Ok(mut stmt) = con.prepare("SELECT kind, key FROM edges WHERE rel = ?1 AND kind IN ('link', 'supersedes')") {
            for (kind, key) in stmt.query_map(params![src_rel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).ok().into_iter().flatten().filter_map(Result::ok) {
                if let Some(target) = resolve_name(con, &key).filter(|t| t != src_rel) {
                    add_cand(target, seed_w * weight_of(&kind), ViaStep { kind, from: src_rel.clone(), words: Vec::new() });
                }
            }
        }
        if let Ok(mut stmt) = con.prepare("SELECT key FROM edges WHERE rel = ?1 AND kind = 'session'") {
            for skey in stmt.query_map(params![src_rel], |r| r.get::<_, String>(0)).ok().into_iter().flatten().filter_map(Result::ok) {
                if let Ok(mut pstmt) = con.prepare("SELECT rel FROM edges WHERE kind = 'session' AND key = ?1 AND rel <> ?2 LIMIT 12") {
                    let peers: Vec<String> = pstmt.query_map(params![skey, src_rel], |r| r.get(0)).ok().into_iter().flatten().filter_map(Result::ok).collect();
                    let hub = (peers.len().max(1) as f64).sqrt();
                    for p in peers {
                        add_cand(p, seed_w * weight_of("session") / hub, ViaStep { kind: "session".into(), from: src_rel.clone(), words: Vec::new() });
                    }
                }
            }
        }
        if let Ok(mut stmt) = con.prepare("SELECT b, w FROM cocite WHERE a = ?1 UNION ALL SELECT a, w FROM cocite WHERE b = ?1") {
            for (other, w) in stmt.query_map(params![src_rel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))).ok().into_iter().flatten().filter_map(Result::ok) {
                add_cand(other, seed_w * weight_of("cocite") * (w / COCITE_SAT).min(1.0), ViaStep { kind: "cocite".into(), from: src_rel.clone(), words: Vec::new() });
            }
        }
        if let Ok(src_rid) = con.query_row("SELECT rid FROM files WHERE rel = ?1", params![src_rel], |r| r.get::<_, i64>(0)) {
            if let Ok(mut stmt) = con.prepare(
                "SELECT dm.rel, dt1.term FROM doc_terms dt1 JOIN term_stats ts ON ts.term = dt1.term
                 JOIN doc_terms dt2 ON dt2.term = dt1.term AND dt2.rid <> dt1.rid JOIN docs_meta dm ON dm.rid = dt2.rid
                 WHERE dt1.rid = ?1 AND ts.df <= 6 AND dm.tier <> 'dead' AND dm.kb_kind = '' LIMIT 60",
            ) {
                let mut by_other: HashMap<String, Vec<String>> = HashMap::new();
                for (orel, term) in stmt.query_map(params![src_rid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).ok().into_iter().flatten().filter_map(Result::ok) {
                    if term.chars().count() < 2 { continue; }
                    let list = by_other.entry(orel).or_default();
                    if list.len() < 4 && !list.contains(&term) { list.push(term); }
                }
                for (orel, shared) in by_other {
                    if shared.len() >= 2 {
                        add_cand(orel, seed_w * weight_of("words") * (shared.len() as f64 * 0.25).min(1.0), ViaStep { kind: "words".into(), from: src_rel.clone(), words: shared });
                    }
                }
            }
        }
    }

    let mut results = Vec::new();
    for (rel, (score, via)) in accum {
        if score < 0.08 { continue; }
        if let Ok((tier, status, how, kb_kind)) = con.query_row("SELECT tier, status, how, kb_kind FROM docs_meta WHERE rel = ?1", params![rel], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        }) {
            if tier == "dead" || !kb_kind.is_empty() || !visible(&rel) { continue; }
            results.push(AssocHit { rel, tier, status, how, score: (score * 10000.0).round() / 10000.0, via });
        }
    }
    results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.rel.cmp(&b.rel)));
    results.truncate(limit);
    results
}

pub fn settled_clauses(body: &str) -> Vec<String> {
    let (mut clauses, mut pending_level) = (Vec::new(), 0usize);
    let norm: String = body.nfkc().collect::<String>().to_lowercase();
    for line in norm.lines() {
        if let Some(caps) = HEADING_LEVEL_RE.captures(line) {
            let lvl = caps[1].len();
            if pending_level > 0 && lvl <= pending_level { pending_level = 0; }
            if pending_level == 0 && PENDING_WORDING_RE.is_match(&caps[2]) { pending_level = lvl; }
        }
        if pending_level == 0 {
            for part in CHANGE_SENTENCE_RE.split(line) {
                let s = part.trim();
                if !s.is_empty() { clauses.push(s.to_string()); }
            }
        }
    }
    clauses
}

pub fn agrees_with_wording_change(old_raw: &str, new_raw: &str, peer_clauses: &[String]) -> bool {
    let old: String = old_raw.nfkc().collect::<String>().to_lowercase();
    let new: String = new_raw.nfkc().collect::<String>().to_lowercase();
    if old.is_empty() || new.is_empty() || old.contains(&new) || new.contains(&old) { return false; }
    let mut agrees = false;
    for clause in peer_clauses {
        if !clause.contains(&old) && !clause.contains(&new) { continue; }
        let ctx = QUOTED_WORDING_RE.replace_all(clause, "");
        if PENDING_WORDING_RE.is_match(&ctx) || ctx.trim_end().ends_with(&['?', '？'][..]) { continue; }
        let rejects = REJECT_WORDING_RE.is_match(&ctx);
        if clause.contains(&new) && rejects { return false; }
        if let Some(caps) = WORDING_CHANGE_RE.captures(clause) {
            if caps[1] == old && caps[2] == new { agrees = true; continue; }
        }
        if clause.contains(&old) && !(PAST_WORDING_RE.is_match(&ctx) || rejects) { return false; }
        if clause.contains(&new) { agrees = true; }
    }
    agrees
}

fn distinctive_subject_tokens(body: &str) -> HashSet<String> {
    const SKIP_PREFIXES: &[&str] = &[
        "- 适用范围", "- 分类", "- 出处", "- 复现来源", "- 取代同作用域旧规则", "来源：", "来源:",
        "- Scope", "- Category", "- Source", "- Seen again", "- Replaces prior same-scope",
    ];
    const CONTENT_LABELS: &[&str] = &[
        "# 防错规则", "- 触发场景", "- 曾犯错误", "- 正确规则", "- 原来：", "- 原来:", "- 现在：", "- 现在:",
        "# Guardrail", "- Trigger", "- Mistake", "- Rule", "- Was:", "- Now:",
    ];
    const STOP: &[&str] = &[
        "项目", "规则", "通用", "使用", "修改", "问题", "方法", "测试", "系统", "设计", "进行", "处理",
        "需要", "必须", "不要", "禁止", "以后", "可以", "应该", "确保", "来自", "出处", "会话", "摘录",
        "提炼", "不对", "改成", "改为", "原来", "现在", "确认", "检查", "核对", "结果", "实际", "文件", "页面", "代码",
        "防错", "错规", "适用", "用范", "范围", "分类", "正确", "确规", "触发", "发场", "场景", "曾犯", "犯错",
        "the", "and", "for", "with", "from", "that", "this", "use", "not", "only", "must", "when",
        "after", "before", "page", "file", "rule", "note", "project", "session", "guardrail",
        "active", "status", "date", "title", "scope", "was", "now", "seen", "again",
        "wrong_edit", "bad_advice", "missing_test", "process_rule", "correction", "wrong", "edit",
        "advice", "missing", "process",
    ];
    let stop: HashSet<&str> = STOP.iter().copied().collect();
    let mut out = HashSet::new();
    for line in body.lines() {
        let mut s = line.trim();
        if s.is_empty() || SKIP_PREFIXES.iter().any(|p| s.starts_with(p)) {
            continue;
        }
        if let Some(rest) = CONTENT_LABELS.iter().find_map(|p| s.strip_prefix(p)) {
            s = rest.trim_start_matches([':', '：', ' ']);
        }
        let owned;
        if s.contains("[[") {
            let mut cur = s.to_string();
            while let Some(a) = cur.find("[[") {
                let Some(rel_b) = cur[a + 2..].find("]]") else { break };
                cur.replace_range(a..a + 4 + rel_b, " ");
            }
            owned = cur;
            s = &owned;
        }
        for t in tokens(s) {
            if t.chars().count() >= 2 && !t.chars().all(|c| c.is_ascii_digit()) && !stop.contains(t.as_str()) {
                out.insert(t);
            }
        }
    }
    out
}

fn links_target(con: &Connection, text: &str, target_rel: &str) -> bool {
    let target_stem = Path::new(target_rel).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    crate::markdown::extract_wikilinks(text).into_iter().any(|lk| {
        resolve_name(con, &lk).as_deref() == Some(target_rel)
            || (!target_stem.is_empty() && Path::new(&lk).file_stem().and_then(|s| s.to_str()) == Some(target_stem))
    })
}

pub fn resolve_top_conflict(
    vault: &Path, con: &Connection, hits: &mut [(String, String, String, String, f64)], strong_counts: (usize, usize),
) -> Option<ConflictInfo> {
    if !crate::config::env_flag_on("LMEMORY_CONFLICT", true) || hits.len() < 2 { return None; }
    let (rel0, tier0, status0, day0, sc0) = hits[0].clone();
    let (rel1, tier1, status1, day1, sc1) = hits[1].clone();
    if day0.len() != 10 || day1.len() != 10 || sc1 * 2.2 < sc0 || day0 == day1
        || tier0 == "dead" || tier1 == "dead" || (tier0 == "log" && tier1 == "log")
        || crate::markdown::DEAD_STATUSES.contains(&status0.as_str())
        || crate::markdown::DEAD_STATUSES.contains(&status1.as_str())
    { return None; }
    let (newer_rel, older_rel, newer_strong, older_strong) = if day1 > day0 {
        (&rel1, &rel0, strong_counts.1, strong_counts.0)
    } else {
        (&rel0, &rel1, strong_counts.0, strong_counts.1)
    };
    let (Ok(nt), Ok(ot)) = (fs::read_to_string(vault.join(newer_rel)), fs::read_to_string(vault.join(older_rel))) else {
        return None;
    };
    let (_, nb) = crate::markdown::split_frontmatter(&nt);
    let (_, ob) = crate::markdown::split_frontmatter(&ot);
    let (sup_rep, _) = supersede_sides(con, vault, newer_rel);
    let explicit_rel = sup_rep.iter().any(|r| r == older_rel)
        || links_target(con, &nt, older_rel)
        || links_target(con, &ot, newer_rel);
    if !explicit_rel {
        if newer_strong == 0 && older_strong >= 2 { return None; }
        let ntoks = distinctive_subject_tokens(nb);
        let otoks = distinctive_subject_tokens(ob);
        if ntoks.intersection(&otoks).count() < 2 { return None; }
    }
    let renames: Vec<_> = nb.lines().flat_map(|l| WORDING_CHANGE_RE.captures_iter(l).map(|c| (c[1].to_string(), c[2].to_string()))).collect();
    if !renames.is_empty() {
        let peer = settled_clauses(ob);
        if renames.iter().all(|(o, n)| agrees_with_wording_change(o, n, &peer)) { return None; }
    }
    if day1 > day0 {
        hits.swap(0, 1);
        Some(ConflictInfo { newer: rel1, newer_day: day1, older: rel0, older_day: day0, sure: true, reorder: true })
    } else {
        Some(ConflictInfo { newer: rel0, newer_day: day0, older: rel1, older_day: day1, sure: true, reorder: false })
    }
}

pub fn reinforce_cocite(vault: &Path, pages: &[String], delta: f64) {
    if pages.len() < 2 { return; }
    let dir = crate::config::state_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("cocite-{}.jsonl", crate::index::legacy_vault_sha12(vault)));
    let mut weights: BTreeMap<(String, String), f64> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(&path) {
        for line in raw.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                if let (Some(a), Some(b), Some(w)) = (v.get("a").and_then(|x| x.as_str()), v.get("b").and_then(|x| x.as_str()), v.get("w").and_then(|x| x.as_f64())) {
                    let key = if a <= b { (a.into(), b.into()) } else { (b.into(), a.into()) };
                    weights.insert(key, w);
                }
            }
        }
    }
    let top = &pages[..pages.len().min(3)];
    for i in 0..top.len() {
        for j in (i + 1)..top.len() {
            if top[i] == top[j] { continue; }
            let key = if top[i] <= top[j] { (top[i].clone(), top[j].clone()) } else { (top[j].clone(), top[i].clone()) };
            *weights.entry(key).or_insert(0.0) += delta;
        }
    }
    let mut out = String::new();
    for ((a, b), w) in weights {
        out.push_str(&format!("{}\n", serde_json::json!({"a": a, "b": b, "w": (w * 100.0).round() / 100.0})));
    }
    let _ = crate::config::atomic_write(&path, out.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wording_change_agreement_suppresses_false_conflict() {
        let peer_ok = settled_clauses("统一使用 \"Lmemory\" 作为项目名称。\n## 待核对\n是否还需要提 \"KRouter\"？");
        assert!(agrees_with_wording_change("KRouter", "Lmemory", &peer_ok));
        assert!(!agrees_with_wording_change("KRouter", "Lmemory", &settled_clauses("继续使用 \"KRouter\" 处理请求。")));
        assert!(!agrees_with_wording_change("KRouter", "Lmemory", &settled_clauses("不要再用 \"Lmemory\" 这个称呼。")));
    }

    #[test]
    fn resolve_top_conflict_ignores_unrelated_newer_guardrail_and_swaps_same_topic() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-assoc-conf-{nanos}"));
        fs::create_dir_all(root.join("02 经验与方法/防错规则/项目/html-report-generator-master")).unwrap();
        fs::create_dir_all(root.join("02 经验与方法/防错规则/项目/geo")).unwrap();
        fs::create_dir_all(root.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(root.join("02 经验与方法")).unwrap();

        let fk_rel = "05 时间日志/会话摘录/2026-11-23｜sqlite-fk.md";
        let report_rel = "02 经验与方法/防错规则/项目/html-report-generator-master/2026-12-06｜report-layout.md";
        let g2_rel = "02 经验与方法/防错规则/项目/geo/2026-12-05｜geo-cache.md";
        fs::write(root.join(fk_rel), "---\ndate: 2026-11-23\nstatus: imported\n---\n\n- **问**：SQLite 外键约束怎么处理\n  **答**：数据库设计禁止使用 FOREIGN KEY 外键约束。\n").unwrap();
        fs::write(root.join(report_rel), "---\ndate: 2026-12-06\nstatus: active\n---\n\n# 防错规则：报告排版\n- 适用范围：项目 html-report-generator-master\n- 分类：wrong_edit\n- 正确规则：修改或合并页面时确保底部不留大空白。\n").unwrap();
        fs::write(root.join(g2_rel), "---\ndate: 2026-12-05\nstatus: active\n---\n\n# 防错规则：Redis 缓存\n- 适用范围：项目 geo\n- 分类：wrong_edit\n- 正确规则：缓存键必须带租户前缀，不能命中 [[2026-11-23｜sqlite-fk-extra]]。\n").unwrap();

        let db_old = "02 经验与方法/Database choice.md";
        let db_new = "02 经验与方法/Database choice, revisited.md";
        fs::write(root.join(db_old), "---\ndate: 2026-03-01\nstatus: active\n---\n\n# Database choice\n\nThe billing service keeps its data in PostgreSQL.\n").unwrap();
        fs::write(root.join(db_new), "---\ndate: 2026-10-05\nstatus: active\n---\n\n# Database choice, revisited\n\nSwitched from PostgreSQL to SQLite.\n").unwrap();

        let con = crate::index::connect(Path::new(":memory:")).unwrap();
        let mut unrelated = vec![
            (fk_rel.into(), "log".into(), "imported".into(), "2026-11-23".into(), 71.155),
            (report_rel.into(), "rule".into(), "active".into(), "2026-12-06".into(), 67.979),
        ];
        assert!(resolve_top_conflict(&root, &con, &mut unrelated, (3, 0)).is_none());
        assert_eq!(unrelated[0].0, fk_rel);

        let mut two_guardrails = vec![
            (g2_rel.into(), "rule".into(), "active".into(), "2026-12-05".into(), 68.0),
            (report_rel.into(), "rule".into(), "active".into(), "2026-12-06".into(), 67.0),
        ];
        assert!(resolve_top_conflict(&root, &con, &mut two_guardrails, (2, 1)).is_none());

        let mut prefix_link = vec![
            (fk_rel.into(), "log".into(), "imported".into(), "2026-11-23".into(), 71.0),
            (g2_rel.into(), "rule".into(), "active".into(), "2026-12-05".into(), 68.0),
        ];
        assert!(resolve_top_conflict(&root, &con, &mut prefix_link, (2, 1)).is_none());

        let mut same_topic = vec![
            (db_old.into(), "rule".into(), "active".into(), "2026-03-01".into(), 50.0),
            (db_new.into(), "rule".into(), "active".into(), "2026-10-05".into(), 48.0),
        ];
        let info = resolve_top_conflict(&root, &con, &mut same_topic, (2, 2)).expect("same-topic conflict should reorder");
        assert!(info.reorder && same_topic[0].0 == db_new);

        let fk_guard = "02 经验与方法/防错规则/项目/geo/2026-12-06｜sqlite-fk-guard.md";
        fs::write(root.join(fk_guard), "---\ndate: 2026-12-06\nstatus: active\n---\n\n# 防错规则：SQLite 外键约束例外\n- 适用范围：项目 geo\n- 分类：wrong_edit\n- 正确规则：SQLite 本地分析库保留 FOREIGN KEY 外键约束用于级联清理。\n").unwrap();
        let mut same_topic_guardrail = vec![
            (fk_rel.into(), "log".into(), "imported".into(), "2026-11-23".into(), 71.0),
            (fk_guard.into(), "rule".into(), "active".into(), "2026-12-06".into(), 69.0),
        ];
        let guard_info = resolve_top_conflict(&root, &con, &mut same_topic_guardrail, (2, 2))
            .expect("same-topic guardrail without arrow/wikilink should still reorder");
        assert!(guard_info.reorder && same_topic_guardrail[0].0 == fk_guard);

        let en_old = "02 经验与方法/防错规则/项目/geo/2026-12-01｜en-dock.md";
        let en_new = "02 经验与方法/防错规则/项目/geo/2026-12-06｜en-retry.md";
        fs::write(root.join(en_old), "---\ndate: 2026-12-01\nstatus: active\n---\n\n# Guardrail: Docker layer cache\n- Rule: Pin BuildKit mount ordering.\n- was skipped → now enabled (10:00)\n- Seen again (2026-12-02): [[2026-12-02｜sess]] [[2026-11-23｜sqlite-fk-other]]\n").unwrap();
        fs::write(root.join(en_new), "---\ndate: 2026-12-06\nstatus: active\n---\n\n# Guardrail: Retry jitter\n- Rule: Add bounded exponential backoff.\n- was fixed delay → now exponential jitter (11:00)\n- Seen again (2026-12-06): [[2026-12-06｜sess2]]\n").unwrap();
        let mut merged_unrelated = vec![
            (en_old.into(), "rule".into(), "active".into(), "2026-12-01".into(), 60.0),
            (en_new.into(), "rule".into(), "active".into(), "2026-12-06".into(), 58.0),
        ];
        assert!(resolve_top_conflict(&root, &con, &mut merged_unrelated, (2, 1)).is_none());

        let zh_seen_a = "02 经验与方法/防错规则/项目/geo/2026-12-02｜zh-seen-a.md";
        let zh_seen_b = "02 经验与方法/防错规则/项目/geo/2026-12-06｜zh-seen-b.md";
        fs::write(root.join(zh_seen_a), "---\ndate: 2026-12-02\nstatus: active\n---\n\n# 防错规则：图表配色\n- 正确规则：热力图保留色盲安全调色板。\n- 复现来源（2026-12-03）：[[2026-12-03｜a]]\n").unwrap();
        fs::write(root.join(zh_seen_b), "---\ndate: 2026-12-06\nstatus: active\n---\n\n# 防错规则：音频采样\n- 正确规则：语音转写统一降采样至十六千赫兹。\n- 复现来源（2026-12-06）：[[2026-12-06｜b]]\n").unwrap();
        let mut zh_merged_unrelated = vec![
            (zh_seen_a.into(), "rule".into(), "active".into(), "2026-12-02".into(), 60.0),
            (zh_seen_b.into(), "rule".into(), "active".into(), "2026-12-06".into(), 58.0),
        ];
        assert!(resolve_top_conflict(&root, &con, &mut zh_merged_unrelated, (2, 1)).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
