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
    pub reason: &'static str,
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

// Historical link inventory for checkup and the viewer, including broken or
// superseded sources. Never use this inventory to adjudicate a retrieval result.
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

type Meta = BTreeMap<String, String>;

fn same_scope(a: &Meta, b: &Meta) -> bool {
    fn field<'a>(m: &'a Meta, k: &str) -> &'a str { m.get(k).map_or("",String::as_str) }
    let (root, other) = (field(a,"project_root"), field(b,"project_root"));
    (root == other || (cfg!(windows) && root.eq_ignore_ascii_case(other)))
        && (!root.is_empty() || field(a,"project").eq_ignore_ascii_case(field(b,"project")))
        && (field(a,"scope") != "project" || !root.is_empty() || !field(a,"project").is_empty())
        && ["scope", "condition", "conditions", "applies_to"].iter().all(|k| a.get(*k) == b.get(*k))
}

#[derive(Debug)]
pub(crate) struct DecisionSource {
    pub(crate) meta: Meta,
    pub(crate) raw: String,
    body_start: usize,
    line_changes: HashSet<String>,
}

type Sides = (Vec<String>, Vec<String>);

// One retrieval snapshot owns these checks, including misses. A later request
// always reads the source again, even when the SQLite refresh is on cooldown.
#[derive(Debug, Clone, Default)]
pub(crate) struct Relations {
    sources: std::cell::RefCell<HashMap<String, Option<std::rc::Rc<DecisionSource>>>>,
    sides: std::cell::RefCell<HashMap<String, Option<Sides>>>,
    names: std::cell::RefCell<HashMap<String, Option<String>>>,
}

pub(crate) fn inline_change(line: &str) -> bool {
    let s = line.trim_start();
    s.starts_with("- ⚠ 已改") || s.starts_with("- ⚠ changed")
}

fn decision_source(vault: &Path, rel: &str) -> Option<DecisionSource> {
    let path = crate::zones::normalize_inside_vault(vault, rel).ok()?;
    if fs::metadata(&path).ok()?.len() > 2_097_152 { return None; }
    let raw = fs::read_to_string(path).ok()?;
    let (mut meta, body) = crate::markdown::split_frontmatter(&raw);
    let canon = crate::zones::canon(vault, rel);
    let status = meta.get("status").map_or("", String::as_str);
    if crate::redact::is_outbound_secret_page(&canon, &meta)
        || !crate::kb::classify_page(vault,&crate::kb::read_kb_config(vault).ok()?,crate::kb::kb_auto_on(vault),rel,&canon,&meta,body).0.is_empty()
        || canon.starts_with("02 经验与方法/经验卡/") || canon.starts_with("02 经验与方法/技能/")
        || (status != "superseded" && (!crate::markdown::in_force(&meta, &crate::ops::effective_today().to_string())
            || status == "generated" || (meta.get("type").is_some_and(|t| t == "guardrail") && status != "active")))
    { return None; }
    let scope = crate::markdown::page_scope(&canon, &meta);
    meta.insert("scope".into(), scope);
    let line_changes = body.lines().filter(|s| inline_change(s))
        .filter_map(|s| crate::markdown::extract_wikilinks(s).pop())
        .map(|s| format!("{}.md",s.trim_end_matches(".md"))).collect();
    Some(DecisionSource { meta, body_start: raw.len()-body.len(), raw, line_changes })
}

// The index folds punctuation and stores both directions under the same edge kind.
// Re-read the actual field and require one unambiguous target before following it.
fn unique_target(con: &Connection, link: &str) -> Option<String> {
    let mut st = con.prepare_cached("SELECT DISTINCT n.rel,d.title_raw FROM names n JOIN docs_meta d USING(rel) WHERE n.key=?1 LIMIT 2").ok()?;
    let mut rows = st.query([compact_norm(link)]).ok()?;
    let row = rows.next().ok()??;
    let rel: String = row.get(0).ok()?;
    let title: String = row.get(1).ok()?;
    if rows.next().ok()?.is_some() { return None; }
    let path = rel.trim_end_matches(".md");
    if link != title && link.trim_end_matches(".md") != path
        && link.trim_end_matches(".md") != path.rsplit('/').next()? { return None; }
    Some(rel)
}

impl Relations {
    pub(crate) fn source(&self, vault: &Path, rel: &str) -> Option<std::rc::Rc<DecisionSource>> {
        self.sources.borrow_mut().entry(rel.to_owned())
            .or_insert_with(|| decision_source(vault,rel).map(std::rc::Rc::new)).clone()
    }

    fn targets(&self, con: &Connection, meta: &Meta, keys: &[&str]) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for value in keys.iter().filter_map(|k| meta.get(*k)) {
            for part in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let mut links = crate::markdown::extract_wikilinks(part);
                if links.is_empty() { links.push(part.to_owned()); }
                for link in links {
                    let rel = self.names.borrow_mut().entry(link.clone()).or_insert_with(|| unique_target(con,&link)).clone()?;
                    if !out.contains(&rel) { out.push(rel); }
                }
            }
        }
        Some(out)
    }

    pub(crate) fn checked_sides(&self, con: &Connection, vault: &Path, rel: &str) -> Option<Sides> {
        if let Some(sides) = self.sides.borrow().get(rel) { return sides.clone(); }
        let sides = self.check(con,vault,rel);
        self.sides.borrow_mut().insert(rel.to_owned(),sides.clone());
        sides
    }

    fn check(&self, con: &Connection, vault: &Path, rel: &str) -> Option<Sides> {
        const OLD: &[&str] = &["supersedes", "replaces"];
        const NEW: &[&str] = &["superseded_by", "replaced_by"];
        let source = self.source(vault,rel)?;
        let mut old = self.targets(con,&source.meta,OLD)?;
        let mut new = self.targets(con,&source.meta,NEW)?;
        for target in old.iter().chain(&new) {
            if target == rel || !same_scope(&source.meta,&self.source(vault,target)?.meta) { return None; }
        }
        let mut st = con.prepare_cached("SELECT DISTINCT e.rel FROM names n INDEXED BY idx_names_rel
            CROSS JOIN edges e INDEXED BY idx_edges_kind_key
            WHERE n.rel=?1 AND e.kind='supersedes' AND e.key=n.key AND e.rel<>?1").ok()?;
        let rows = st.query_map([rel], |row| row.get::<_,String>(0)).ok()?;
        for row in rows {
            let other = row.ok()?;
            let Some(peer) = self.source(vault,&other) else { continue; };
            if !same_scope(&source.meta,&peer.meta) { continue; }
            for (keys, dest) in [(OLD,&mut new), (NEW,&mut old)] {
                if !dest.contains(&other) && self.targets(con,&peer.meta,keys)?.iter().any(|r| r == rel) { dest.push(other.clone()); }
            }
        }
        // The writer also puts a supersedes link on a correction of just one
        // line. The original page remains authoritative for every other line.
        old.retain(|r| self.source(vault,r).is_some_and(|s| !s.line_changes.contains(rel)));
        new.retain(|r| !source.line_changes.contains(r));
        Some((old,new))
    }

    pub(crate) fn verified_sides(&self, con: &Connection, vault: &Path, rel: &str) -> Sides {
        self.checked_sides(con,vault,rel).unwrap_or_default()
    }

    pub(crate) fn replacement_head(&self, con: &Connection, vault: &Path, rel: &str) -> Option<String> {
        let mut seen = HashSet::new();
        let mut cur = rel.to_owned();
        for _ in 0..32 {
            if !seen.insert(cur.clone()) { return None; }
            let (_, mut next) = self.checked_sides(con,vault,&cur)?;
            match next.len() {
                0 if cur != rel && self.source(vault,&cur)?.meta.get("status").is_none_or(|s| s != "superseded") => return Some(cur),
                1 => cur = next.pop()?,
                _ => return None,
            }
        }
        None
    }
}

pub(crate) fn replacement_head(con: &Connection, vault: &Path, rel: &str) -> Option<String> {
    Relations::default().replacement_head(con,vault,rel)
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

// A change verb alone can describe an unrelated task. A text-only replacement
// needs the same named subject and an explicit old → new statement.
fn explicit_change(old: &str, new: &str) -> bool {
    static SWITCH: Lazy<Regex> = Lazy::new(|| Regex::new(
        r"(?i)^(?:we\s+)?(?:switched|changed|moved)\s+from\s+(.{2,80}?)\s+to\s+(.{2,80})$"
    ).unwrap());
    let subject = |s: &str| crate::markdown::first_heading(s).to_lowercase();
    let topic = subject(old);
    if topic.is_empty() || topic != subject(new).split([',','，']).next().unwrap_or_default().trim() { return false; }
    let peer = settled_clauses(old);
    settled_clauses(new).iter().any(|line| {
        if REJECT_WORDING_RE.is_match(line) || PENDING_WORDING_RE.is_match(line) || line.ends_with('?') { return false; }
        let Some(c) = SWITCH.captures(line).or_else(|| WORDING_CHANGE_RE.captures(line)) else { return false; };
        let (from, to) = (c[1].trim(), c[2].trim().trim_end_matches('.'));
        from != to && !agrees_with_wording_change(from,to,&peer) && peer.iter().any(|s| !s.starts_with('#')
            && s.contains(from) && !s.contains(to) && !REJECT_WORDING_RE.is_match(s) && !PAST_WORDING_RE.is_match(s))
    })
}

#[cfg(test)]
fn resolve_top_conflict(
    vault: &Path, con: &Connection, hits: &mut [(String, String, String, String, f64)], strong_counts: (usize, usize),
) -> Option<ConflictInfo> {
    resolve_evidence_conflict(vault,con,hits,strong_counts,&Relations::default(),|_,_| true)
}

pub(crate) fn resolve_evidence_conflict(
    vault: &Path, con: &Connection, hits: &mut [(String, String, String, String, f64)], strong_counts: (usize, usize),
    relations: &Relations, visible: impl Fn(usize,&crate::markdown::ExtractedFact)->bool,
) -> Option<ConflictInfo> {
    if !crate::config::env_flag_on("LMEMORY_CONFLICT", true) || hits.len() < 2 { return None; }
    let mut edges = Vec::new();
    let mut alternatives = Vec::new();
    let mut related_rule = false;
    let mut pages = Vec::new();
    for (i, (rel,tier,status,_,_)) in hits.iter().enumerate() {
        if tier == "dead" || crate::markdown::DEAD_STATUSES.contains(&status.as_str()) { continue; }
        let Some(source) = relations.source(vault,rel) else { continue; };
        let meta = &source.meta;
        if meta.get("status").is_some_and(|s| s != status) { continue; }
        let canon = crate::zones::canon(vault,rel);
        let mut facts = if meta.get("type").is_some_and(|s| s == "guardrail") || source.raw.contains("lmemory-item:") {
            crate::markdown::extract_facts_from_page(rel,&canon,meta,&source.raw,tier,status)
        } else { Vec::new() };
        facts.retain(|f| !f.slot.is_empty() && visible(i,f));
        pages.push((i,source,facts,None));
    }
    if pages.iter().any(|p| ["supersedes","superseded_by","replaces","replaced_by"].iter().any(|k| p.1.meta.contains_key(*k))) {
        for (i,_,_,head) in &mut pages { *head = relations.replacement_head(con,vault,&hits[*i].0); }
    }
    for (idx, (a,l,afacts,anext)) in pages.iter().enumerate() {
        for (b,r,bfacts,bnext) in &pages[idx+1..] {
            let (a,b) = (*a,*b);
            if l.line_changes.contains(&hits[b].0) || r.line_changes.contains(&hits[a].0) { continue; }
            let (left,right) = (&l.meta,&r.meta);
            let (abody,bbody) = (&l.raw[l.body_start..],&r.raw[r.body_start..]);
            // Current, applicable guardrails may rank ahead of an ordinary log.
            // This preference has no bearing on whether either page is obsolete.
            if (a,b) == (0,1) && strong_counts.0 >= 2 && strong_counts.1 >= 2
                && hits[a].1 == "log" && hits[b].1 == "rule" && hits[b].2 == "active"
                && left.get("project_root") == right.get("project_root") && left.get("project") == right.get("project")
                && right.get("scope").is_some_and(|s| s == "project")
                && distinctive_subject_tokens(abody).intersection(&distinctive_subject_tokens(bbody)).take(2).count() == 2 {
                related_rule = true;
            }
            if !same_scope(left,right) { continue; }
            if anext.as_ref() == Some(&hits[b].0) { edges.push((a,b)); continue; }
            if bnext.as_ref() == Some(&hits[a].0) { edges.push((b,a)); continue; }
            for af in afacts {
                for bf in bfacts {
                    if af.entity != bf.entity || af.scope != bf.scope || af.fact_kind != bf.fact_kind
                        || af.value == bf.value { continue; }
                    let keyed = af.fact_kind != "guardrail" && !af.entity.is_empty() && af.slot == bf.slot
                        && left.get("when") == right.get("when");
                    if !keyed && af.fact_kind != "guardrail" { continue; }
                    if !af.old_value.is_empty() && af.old_value == bf.value { edges.push((b,a)); }
                    if !bf.old_value.is_empty() && bf.old_value == af.value { edges.push((a,b)); }
                    if keyed { alternatives.push((a,b)); }
                }
            }
            if hits[a].1 == "rule" && hits[b].1 == "rule" {
                if explicit_change(abody,bbody) { edges.push((a,b)); }
                if explicit_change(bbody,abody) { edges.push((b,a)); }
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    let terminal = |mut from: usize| {
        for _ in 0..hits.len() {
            let mut next = edges.iter().filter(|(src,_)| *src == from);
            let Some(&(_,target)) = next.next() else { return Some(from); };
            if next.next().is_some() { return None; }
            from = target;
        }
        None
    };
    let unresolved = alternatives.iter().chain(&edges).find(|&&(a,b)| terminal(a).is_none() || terminal(a) != terminal(b));
    let (a,b,reason) = if let Some(&(a,b)) = unresolved { (a,b,"unresolved") }
        else if let Some(&(from,_)) = edges.first() { (from,terminal(from)?,"explicit_replacement") }
        else if related_rule { (0,1,"applicable_rule") } else { return None; };
    let info = ConflictInfo {
        newer: hits[b].0.clone(), newer_day: hits[b].3.clone(),
        older: hits[a].0.clone(), older_day: hits[a].3.clone(),
        sure: reason == "explicit_replacement", reorder: reason != "unresolved" && b > a, reason,
    };
    if info.reorder { hits.swap(a,b); }
    Some(info)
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
