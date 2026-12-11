use crate::canonical;
use crate::config::{acquire_named_lock, atomic_write, env_flag_on, expand_tilde, home_dir, project_root, sha256_hex, state_dir, try_acquire_named_lock, vault_path};
use crate::import;
use crate::index;
use crate::kb;
use crate::markdown::{in_force, split_frontmatter};
use crate::recall;
use crate::redact::{human_words, is_machine_noise, is_secret_page, redact, unwrap_user_text};
use crate::tokenize::is_cjk;
use crate::zones::{self, DEFAULT_CANONICAL_PSV, ZONES_EN_PSV};
use chrono::{Duration, Local, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use walkdir::WalkDir;

const DAYS_WINDOW: i64 = 30;
const MAX_LINES: usize = 8;
const COMPACT_START_MAX: usize = 400;
const DECISIONS_MAX_CHARS: usize = 1600;
const START_MAX_CHARS: usize = 9400;
const EXPERIENCE_MAX_CHARS: usize = 3000;
const SKILLS_MAX_CHARS: usize = 2000;
const INDEX_MAX_CHARS: usize = 5400;
const INDEX_MIN_CHARS: usize = 800;
const PER_PROMPT: usize = 2;
const PER_SESSION: usize = 10;
const PROSE_MAX: usize = 2000;
const HOW_MAX: usize = 160;
const SENTENCE_MAX: usize = 200;
const PROMPT_MAX: usize = 1500;
const CANDIDATE_MAX: usize = 300;
const RECALL_MARGIN: f64 = 2.5;
const GATE_STRONG: usize = 4;
const TEMPLATE_ZH_SHAS: &[&str] = &[
    "59450a0f5751cc3d087d58550072f6a203d1851af1d2840d120215348f2942ab",
    "b29d30c975741f8390b55c8ab36a898e0c2c9db918020bf31b008ccf4b0be70c",
    "1eac0a4a4d66615a2a0e889f1bb0f387900ef0f82c2adaab0eb1b59dd5bb32e7",
];

static UNCLOSED_ATTACHED_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<(?:pasted_content|artifact-view-context|system-reminder|ide_[\w-]+)\b[^>]*>.*$").unwrap());
static SELF_CLOSING_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[A-Za-z][\w-]*\b[^>]*/>").unwrap());
static OPEN_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<([A-Za-z][\w-]*)\b[^>]*>").unwrap());
static LOG_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"^\s*(?:\[?\d{4}-\d{2}-\d{2}[T ]\d{1,2}:\d{2}|\[?\d{1,2}:\d{2}:\d{2}|Traceback \(most recent|File "[^"]+", line \d+|at [\w.$<>\[\]/]+[(:]|[\w.]*(?:Error|Exception|Warning)\b[:(]|(?:ERROR|WARN|WARNING|INFO|DEBUG|TRACE|FATAL|CRITICAL)\b|(?:\+\+\+|---|@@) |diff --git|index [0-9a-f]{7,}|[+-]\s+[A-Za-z_][\w.-]*:(?:\s|$)|<{7}|={7}|>{7}|[\w.-]+\s+\|\s|[$#%>] |>>> |\.\.\. |PS [A-Z]:\\|[A-Z]:\\|~?/[\w.-]+/[\w./-]+(?::\d+)?\s*$)"#).unwrap());
static KEYWORD_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*(?:import|from|def|class|return|const|let|var|function|func|package|public|private|protected|static|async|await|if|elif|else|for|while|try|except|catch|finally|switch|case|resource|module|provider|variable)\b").unwrap());
static SQL_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*(?:SELECT|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|WITH)\s").unwrap());
static CODE_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"^\s*(?:[{}\[\]<]|"[\w.-]+"\s*:|[A-Za-z_][\w.-]*\s*(?:=|:=|=>|->)\s*\S|[a-z_][\w.-]*:\s*\S*\s*$|(?i:apiVersion|kind|metadata|spec):|(?:git|npm|pnpm|yarn|npx|pip3?|python3?|docker|kubectl|helm|curl|wget|terraform|psql|mysql|redis-cli|ssh|scp|brew|sudo|apt|cargo)\s+[-\w./~"'$]|(?:go|make|cd|ls|cat|grep|echo|export|node)\s+[-./~$])"#).unwrap());
static SENTENCE_PUNCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:[.?!。？！]\s*$|,\s|，)").unwrap());
static CHANGED_NOTE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"⚠\s*(?:已改|changed)\s*[（(]([^）)]*)[）)]\s*[：:]\s*(.+)").unwrap());
static WIKILINK_CAPTURE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[\[([^\]|#]+)(?:#[^\]|]*)?(?:\|[^\]]*)?\]\]").unwrap());
static AGY_META_OUTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>").unwrap());
static KILL_CMD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:killall|pkill)\b").unwrap());
static DESTRUCTIVE_CMD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(?:mv|rm|rmdir|unlink|rename|trash)\b").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecollectHit {
    pub rel: String, pub real: String, pub how: String, pub notes: Vec<(String, String)>,
    pub related: Vec<String>, pub route: String, pub word: String, pub sentence: String, pub provisional: bool,
}

#[derive(Clone)]
struct PhraseEntry { route: &'static str, norm_phrase: String, word: String, rel: String, anchor: String, learned: bool, provisional: bool }

fn has_cjk(s: &str) -> bool { s.chars().any(is_cjk) }
fn trunc_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars { return s.into(); }
    if max_chars <= 1 { return s.chars().take(max_chars).collect(); }
    format!("{}…", s.chars().take(max_chars - 1).collect::<String>().trim_end())
}
fn in_distill_env() -> bool { env_flag_on("LMEMORY_IN_DISTILL", false) }
pub fn consented() -> bool { fs::read_to_string(state_dir().join("import.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v["consent"].as_bool()).unwrap_or(false) }
fn contains_no_capture(text: &str) -> bool {
    text.split_whitespace().any(|tok| { let l = tok.to_lowercase(); l == "#nocapture" || l.trim_end_matches(&['.', ',', '!', '?', ';', ':', ')', ']', '}', '。', '，', '！', '？'][..]) == "#nocapture" })
}
fn own_words(text: &str) -> String {
    let norm = text.replace("\r\n", "\n");
    let stripped = UNCLOSED_ATTACHED_RE.replace_all(&norm, "");
    let mut lines: Vec<&str> = stripped.lines().collect();
    while lines.last().is_some_and(|l| !l.trim().is_empty() && (SELF_CLOSING_TAG_RE.is_match(l.trim()) || OPEN_TAG_RE.is_match(l.trim()))) { lines.pop(); }
    lines.join("\n").trim().to_string()
}
pub fn correction_cue(text: &str) -> Option<String> { crate::extract::detect_correction_cue(text).map(|(_, cue)| cue) }
fn norm_table_sha(raw: &str) -> String { sha256_hex(raw.replace("\r\n", "\n").trim().as_bytes()) }
pub fn has_own_alias_table(vault: &Path) -> bool {
    let (mp, exists) = canonical::map_path_for(vault);
    if !exists || !mp.is_file() { return false; }
    if env::var("LMEMORY_MAP").ok().is_some_and(|s| !s.trim().is_empty()) { return true; }
    let Ok(raw) = fs::read_to_string(&mp) else { return false; };
    let h = norm_table_sha(&raw);
    h != norm_table_sha(DEFAULT_CANONICAL_PSV) && h != norm_table_sha(ZONES_EN_PSV) && !TEMPLATE_ZH_SHAS.contains(&h.as_str())
}
pub fn standing_index_enabled() -> bool { env_flag_on("LMEMORY_STANDING_INDEX", true) }
pub fn prompt_routes_enabled() -> bool { env_flag_on("LMEMORY_PROMPT_RECALL", true) && env_flag_on("LMEMORY_RECALL_PROMPT", true) }
fn active_prompt_routes() -> Vec<&'static str> {
    if !prompt_routes_enabled() { return Vec::new(); }
    let raw = env::var("LMEMORY_PROMPT_ROUTES").unwrap_or_else(|_| "alias,trigger,recall".into()).to_lowercase();
    if matches!(raw.trim(), "off" | "0" | "none" | "false" | "no") { return Vec::new(); }
    let mut out = Vec::new();
    for p in raw.split(',').map(str::trim) {
        let r = match p { "alias" | "aliases" => "alias", "trigger" | "triggers" => "trigger", "recall" => "recall", _ => continue };
        if !out.contains(&r) { out.push(r); }
    }
    out
}

fn query_active_facts(vault: &Path, root: &str, strict_confirmed: bool) -> Vec<(String, String, bool)> {
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else { return Vec::new(); };
    let _ = index::refresh(vault, &mut con, false);
    let cut = (Local::now().date_naive() - Duration::days(DAYS_WINDOW)).format("%Y-%m-%d").to_string();
    let Ok(mut stmt) = con.prepare("SELECT entity, value, old_value, rel FROM memory_facts WHERE project_root = ?1 AND status = 'active' AND fact_kind <> 'guardrail' AND (day = '' OR day >= ?2) ORDER BY CASE WHEN value LIKE '%→%' OR old_value <> '' THEN 0 ELSE 1 END ASC, day DESC, hm DESC, fact_id DESC") else { return Vec::new(); };
    let mut conf_cache = HashMap::new();
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    if let Ok(rows) = stmt.query_map(params![root, cut], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))) {
        for (ent, val, old_val, rel) in rows.flatten() {
            let (es, vs) = (ent.split_whitespace().collect::<Vec<_>>().join(" "), val.split_whitespace().collect::<Vec<_>>().join(" "));
            if vs.is_empty() { continue; }
            let is_corr = !old_val.trim().is_empty() || vs.contains('→');
            let ok = *conf_cache.entry(rel.clone()).or_insert_with(|| fs::read_to_string(vault.join(&rel)).ok().is_some_and(|t| {
                let m = split_frontmatter(&t).0;
                matches!(m.get("status").map(|s| s.to_lowercase()).as_deref(), Some("active" | "confirmed" | "adopted")) || m.get("confirmed").is_some_and(|s| s.eq_ignore_ascii_case("true"))
            }));
            if strict_confirmed && !ok && !is_corr { continue; }
            let fmt = if !old_val.trim().is_empty() && !es.is_empty() && !matches!(es.to_lowercase().as_str(), "general" | "rule") && !vs.to_lowercase().contains(&es.to_lowercase()) { format!("{es}：{vs}") } else { vs };
            if seen.insert(fmt.trim_end_matches(&[' ', '。', '.', '；', ';'][..]).to_lowercase()) {
                out.push((fmt, zones::canon(vault, &rel), ok));
                if out.len() >= MAX_LINES { break; }
            }
        }
    }
    out
}

fn query_active_guardrails(vault: &Path, root: &str) -> Vec<(String, String, String, usize)> {
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else { return Vec::new(); };
    let _ = index::refresh(vault, &mut con, false);
    let rname = if root.is_empty() { "" } else { Path::new(root).file_name().and_then(|s| s.to_str()).unwrap_or("") };
    let Ok(mut stmt) = con.prepare("SELECT scope, project_root, entity, value, rel, occurrences FROM memory_facts WHERE fact_kind = 'guardrail' AND status = 'active' ORDER BY CASE WHEN scope = 'project' THEN 0 ELSE 1 END ASC, occurrences DESC, day DESC, fact_id DESC") else { return Vec::new(); };
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5).unwrap_or(1).max(1) as usize))) {
        for (sc, pr, ent, val, rel, occ) in rows.flatten() {
            let vs = val.split_whitespace().collect::<Vec<_>>().join(" ");
            if vs.is_empty() || (sc == "project" && !((!root.is_empty() && pr.eq_ignore_ascii_case(root)) || (!rname.is_empty() && ent.eq_ignore_ascii_case(rname)))) { continue; }
            if seen.insert(vs.trim_end_matches(&[' ', '。', '.', '；', ';'][..]).to_lowercase()) {
                out.push((sc, vs, zones::canon(vault, &rel), occ));
                if out.len() >= MAX_LINES { break; }
            }
        }
    }
    out
}

fn pack_lines_within(rows: Vec<String>, head: &str, tail: &str, max_budget: usize, trunc_single_min: usize) -> String {
    let budget = max_budget.saturating_sub(head.chars().count() + tail.chars().count() + 2);
    let (mut picked, mut used) = (Vec::new(), 0usize);
    for r in rows {
        let need = r.chars().count() + usize::from(!picked.is_empty());
        if used + need <= budget { used += need; picked.push(r); }
        else { if picked.is_empty() && budget >= trunc_single_min { picked.push(trunc_chars(&r, budget)); } break; }
    }
    let mut all = Vec::with_capacity(picked.len() + 2); all.push(head.into()); all.extend(picked); all.push(tail.into());
    all.join("\n")
}

fn compact_start_text(vault: &Path, root: &str, mode: &str) -> String {
    let strict = mode == "confirmed";
    let guardrails = query_active_guardrails(vault, root);
    let lines: Vec<String> = if consented() && !root.is_empty() {
        query_active_facts(vault, root, strict).into_iter().map(|(ln, _, ok)| {
            format!("{ln}{}", if strict && !ok { if has_cjk(&ln) { "（待确认）" } else { " (unconfirmed)" } } else { "" })
        }).collect()
    } else { Vec::new() };
    let v_en = zones::lang(vault) == "en";
    let (t_zh, t_en) = ("工具：lmemory_ask 查库（recall: none=没有），lmemory_correct 记纠错，lmemory_learn 记经验。", "Tools: lmemory_ask (recall: none=missing), lmemory_correct, lmemory_learn.");
    let repo = Path::new(root).file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("repo");
    if !guardrails.is_empty() {
        let en = v_en || (!guardrails.iter().any(|(_, v, _, _)| has_cjk(v)) && !lines.iter().any(|l| has_cjk(l)));
        let head = if en { format!("Lmemory Guardrails ({repo} + global, must follow):") } else { format!("Lmemory 防错规则（{repo} + 通用，必须遵守）：") };
        let mut rows: Vec<String> = guardrails.iter().take(6).map(|(sc, val, _, _)| {
            let tag = match (en, sc.as_str()) { (true, "global") => "[global]", (true, _) => "[project]", (false, "global") => "[通用]", (false, _) => "[项目]" };
            format!("- {tag} {}", redact(val))
        }).collect();
        rows.extend(lines.into_iter().take(2).map(|ln| format!("- {}", redact(&ln))));
        return pack_lines_within(rows, &head, if en { t_en } else { t_zh }, 900, 16);
    }
    if !lines.is_empty() {
        let en = v_en || !lines.iter().any(|l| has_cjk(l));
        let head = if en { format!("Lmemory ({repo}):") } else { format!("Lmemory（{repo}）：") };
        let out = pack_lines_within(lines.into_iter().take(MAX_LINES).map(|ln| format!("- {}", redact(&ln))).collect(), &head, if en { t_en } else { t_zh }, COMPACT_START_MAX, 12);
        return out.chars().take(COMPACT_START_MAX).collect();
    }
    if standing_index_enabled() && has_own_alias_table(vault) { if v_en { t_en } else { t_zh }.into() } else { String::new() }
}

fn format_skills_digest(vault: &Path, root: &str, max_chars: usize) -> String {
    if !crate::ops::experience_digest_on() || !env_flag_on("LMEMORY_SKILLS", true) { return String::new(); }
    let items = crate::ops::skills_listing_for_project(vault, root);
    if items.is_empty() { return String::new(); }
    let en = zones::lang(vault) == "en" || items.iter().filter(|(_, n, _, w)| !has_cjk(n) && !has_cjk(w)).count() * 2 > items.len();
    let head = if en { "Lmemory skills (procedures grown from experience cards; fetch full steps with `lmemory_skill` by id):" } else { "Lmemory 技能（从经验卡长出来的做法；需要时用 `lmemory_skill` 按编号读取完整步骤）：" };
    let (mut lines, mut used) = (vec![head.to_string()], head.chars().count());
    for (id, name, st, uw) in items {
        let dm = if st == "draft" { if en { " (draft)" } else { "（草稿）" } } else { "" };
        let row = redact(&match (en, uw.is_empty()) {
            (true, true) => format!("- [{id}] {name}{dm}"), (true, false) => format!("- [{id}] {name}{dm}: {uw}"),
            (false, true) => format!("- 〔{id}〕{name}{dm}"), (false, false) => format!("- 〔{id}〕{name}{dm}：{uw}"),
        });
        let c = row.chars().count() + 1; if used + c > max_chars { break; }
        used += c; lines.push(row);
    }
    if lines.len() <= 1 { String::new() } else { lines.join("\n") }
}

fn build_standing_index(vault: &Path, room_chars: usize) -> String {
    if !standing_index_enabled() || room_chars < INDEX_MIN_CHARS || !has_own_alias_table(vault) { return String::new(); }
    let (cap, today, rows) = (room_chars.min(INDEX_MAX_CHARS), Local::now().format("%Y-%m-%d").to_string(), canonical::load_rows(vault));
    let mut by_rel: BTreeMap<String, (Vec<String>, String)> = BTreeMap::new();
    for r in rows {
        let Some((cur, _)) = resolve_current_live_page(vault, &r.rel, &today) else { continue; };
        let e = by_rel.entry(cur.clone()).or_insert_with(|| (Vec::new(), String::new()));
        for a in r.aliases { if !e.0.contains(&a) { e.0.push(a); } }
        if cur == r.rel && e.1.is_empty() { e.1 = r.anchor; }
    }
    if by_rel.is_empty() { return String::new(); }
    let en = zones::lang(vault) == "en";
    let (head, total) = (if en { "Lmemory standing index (things the user's vault has settled; each line: name / other names: what was decided [page]; not something the user said):" } else { "Lmemory 下意识索引（用户记忆库里定过的事，每行：名字／别的叫法：定了什么〔页〕；不是用户说的话）：" }, by_rel.len());
    let tail = if en { format!("Only open [page] with lmemory_ask when the prompt matches its names ({total} topics); leave unrelated topics alone.") } else { format!("只在问题贴着上面的名字时用 lmemory_ask 查对应〔页〕（共 {total} 条）；无关的主题不要去查。") };
    let mut lines = Vec::new();
    for (rel, (al, anc)) in &by_rel {
        let mut names = String::new();
        for a in al {
            let sep = if names.is_empty() { "" } else { "／" };
            if names.len() + sep.len() + a.len() <= 60 { names.push_str(sep); names.push_str(a); } else { break; }
        }
        let stem = Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or(rel);
        let a_s = redact(if anc.is_empty() { stem } else { anc }).chars().take(48).collect::<String>();
        let cand = redact(&if en { format!("- {names}: {a_s} [{rel}]") } else { format!("- {names}：{a_s}〔{rel}〕") });
        let cur_len: usize = head.chars().count() + tail.chars().count() + lines.iter().map(|l: &String| l.chars().count() + 1).sum::<usize>() + cand.chars().count() + 4;
        if cur_len > cap { break; }
        lines.push(cand);
    }
    if lines.is_empty() { return String::new(); }
    let mut all = vec![head.into()]; all.extend(lines); all.push(tail); all.join("\n")
}

pub fn start_text(vault: &Path, cwd: &str, mode: &str) -> String {
    if !vault.is_dir() { return String::new(); }
    let raw_root = if cwd.trim().is_empty() { String::new() } else { project_root(cwd) };
    let root = if !raw_root.is_empty() && crate::config::is_container_parent_dir(Path::new(&raw_root)) {
        String::new()
    } else {
        raw_root
    };
    let m = mode.trim().to_lowercase();
    if matches!(m.as_str(), "compact" | "confirmed") { return compact_start_text(vault, &root, &m); }
    let guardrails = query_active_guardrails(vault, &root);
    let g_en = zones::lang(vault) == "en" || (!guardrails.is_empty() && !guardrails.iter().any(|(_, v, _, _)| has_cjk(v)));
    let repo_n = Path::new(&root).file_name().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("repo");
    let guardrails_part = if guardrails.is_empty() { String::new() } else {
        let h = if g_en { format!("Lmemory active guardrails (anti-mistake rules for {repo_n} + global; follow strictly):") } else { format!("Lmemory 生效防错规则（{repo_n} + 通用；必须严格遵守）：") };
        let rows: Vec<String> = guardrails.iter().take(6).map(|(sc, val, _, occ)| {
            let tg = match (g_en, sc.as_str()) { (true, "global") => "[global]", (true, _) => "[project]", (false, "global") => "[通用]", (false, _) => "[项目]" };
            format!("- {tg}{} {}", if *occ > 1 { format!(" (x{occ})") } else { String::new() }, redact(val))
        }).collect();
        format!("{h}\n{}", rows.join("\n"))
    };
    let facts = if consented() && !root.is_empty() { query_active_facts(vault, &root, false) } else { Vec::new() };
    let dec_part = if facts.is_empty() { String::new() } else {
        let den = zones::lang(vault) == "en" || !facts.iter().any(|(l, _, _)| has_cjk(l));
        let mut s = if den { format!("Lmemory: decisions recorded from your earlier sessions in this project ({repo_n}; recent {DAYS_WINDOW} days, for reference; check with lmemory_ask before repeating):\n{}", facts.iter().map(|(l, r, _)| format!("- {} ({r})", redact(l))).collect::<Vec<_>>().join("\n")) }
            else { format!("Lmemory：你在本项目的历史会话里定过的事（最近 {DAYS_WINDOW} 天，供参考，不确定的用 lmemory_ask 核对）：\n{}", facts.iter().map(|(l, r, _)| format!("- {}（{r}）", redact(l))).collect::<Vec<_>>().join("\n")) };
        if s.chars().count() > DECISIONS_MAX_CHARS { s = trunc_chars(&s, DECISIONS_MAX_CHARS); }
        s
    };
    let exp_part = if crate::ops::experience_digest_on() { crate::ops::experience_digest_text(vault, EXPERIENCE_MAX_CHARS) } else { String::new() };
    let sk_part = format_skills_digest(vault, &root, SKILLS_MAX_CHARS);
    let en = zones::lang(vault) == "en" || exp_part.contains("How to use:") || sk_part.contains("Lmemory skills") || dec_part.starts_with("Lmemory: decisions recorded");
    let (tf, tw, nl) = if en {
        ("Lmemory tools (MCP server lmemory; look them up by name if your tool list does not show them): lmemory_ask for what was decided before; when the user changes a decision or says to do something differently from now on, call lmemory_correct in that same turn (also when lmemory_ask finds nothing about the old one: leave old out); when this session met an error or a wrong result and you found the cause and fixed it, call lmemory_learn before your final reply.",
         "Lmemory's two write tools (MCP server lmemory; look them up by name if your tool list does not show them): when the user changes a decision or says to do something differently from now on, call lmemory_correct in that same turn (also when a lookup finds nothing about the old one: leave old out); when this session met an error or a wrong result and you found the cause and fixed it, call lmemory_learn before your final reply.",
         "A lookup that says recall: none means the vault does not know: say so instead of guessing.")
    } else {
        ("Lmemory 工具（MCP 服务 lmemory，工具列表里没有就按名字查）：问以前定过什么用 lmemory_ask；用户改了一个决定、或说「以后改成……」时，当轮就调用 lmemory_correct（库里查不到旧决定也调用，不填 old）；这次会话遇到报错或错误结果、并找到原因修好了，最终回复前调用 lmemory_learn 记一条经验。",
         "Lmemory 的两个写入工具（MCP 服务 lmemory，工具列表里没有就按名字查）：用户改了一个决定、或说「以后改成……」时，当轮就调用 lmemory_correct（库里查不到旧决定也调用，不填 old）；这次会话遇到报错或错误结果、并找到原因修好了，最终回复前调用 lmemory_learn 记一条经验。",
         "查库得到 recall: none，就是库里没有：直说，不要猜。")
    };
    let mut secs: Vec<String> = [guardrails_part, dec_part, exp_part, sk_part].into_iter().filter(|s| !s.is_empty()).collect();
    let head_u: usize = secs.iter().map(|s| s.chars().count() + 2).sum();
    let idx_part = build_standing_index(vault, START_MAX_CHARS.saturating_sub(head_u + tf.chars().count().max(tw.chars().count()) + nl.chars().count() + 3));
    if secs.is_empty() && idx_part.is_empty() { return String::new(); }
    let chosen = format!("{} {nl}", if idx_part.is_empty() { tf } else { tw });
    if !idx_part.is_empty() { secs.push(idx_part); }
    secs.push(chosen);
    secs.join("\n\n")
}

fn extract_prose(text: &str) -> String {
    let (mut out, mut in_fence, mut fm) = (Vec::new(), false, "");
    let norm = text.replace("\r\n", "\n");
    for line in norm.lines() {
        let tr = line.trim_start();
        if !in_fence && (tr.starts_with("```") || tr.starts_with("~~~")) { in_fence = true; fm = if tr.starts_with("```") { "```" } else { "~~~" }; continue; }
        if in_fence { if tr.starts_with(fm) { in_fence = false; } continue; }
        let s = line.trim_end();
        let symbols = "{}[]()<>;=|\\$&*`^~";
        let sym_c = s.chars().filter(|c| symbols.contains(*c)).count();
        let cjk_c = s.chars().filter(|c| is_cjk(*c)).count();
        let code = !s.trim().is_empty() && (s.starts_with("    ") || s.starts_with('\t') || LOG_LINE_RE.is_match(s)
            || ((tr.starts_with('+') || tr.starts_with('-')) && !tr.starts_with("++") && !tr.starts_with("--") && tr.chars().nth(1).is_some_and(|c| !c.is_whitespace()) && !has_cjk(tr))
            || (s.starts_with("  ") && !has_cjk(s) && !SENTENCE_PUNCT_RE.is_match(s))
            || !(cjk_c > 0 && cjk_c * 3 >= s.trim().chars().count() || sym_c == 0 && s.split_whitespace().count() >= 5 && SENTENCE_PUNCT_RE.is_match(s))
                && (SQL_LINE_RE.is_match(s) || CODE_LINE_RE.is_match(s) || (KEYWORD_LINE_RE.is_match(s) && (s.ends_with(':') || s.ends_with('{') || s.ends_with(';') || s.contains('(') || s.contains('='))) || (cjk_c == 0 && sym_c >= 3 && sym_c * 12 >= s.len())));
        if !code { out.push(line); }
    }
    out.join("\n").trim().into()
}

fn squash_with_boundaries(text: &str) -> (String, Vec<usize>, HashSet<usize>) {
    let (mut nc, mut bo, mut cuts, mut gap) = (Vec::new(), Vec::new(), HashSet::from([0]), false);
    for (bi, ch) in text.char_indices() {
        if matches!(ch, '的' | '了' | '吗' | '呢' | '吧' | '啊' | '呀') || ch.is_whitespace() || (!is_cjk(ch) && !ch.is_alphanumeric()) { gap = true; continue; }
        if gap { cuts.insert(nc.len()); gap = false; }
        for lc in ch.to_lowercase() { nc.push(lc); bo.push(bi); }
    }
    cuts.insert(nc.len());
    for k in 1..nc.len() { if !(nc[k - 1].is_ascii_alphanumeric() && nc[k].is_ascii_alphanumeric()) { cuts.insert(k); } }
    (nc.into_iter().collect(), bo, cuts)
}

fn find_word_spans(phrase_norm: &str, haystack_norm: &str, cuts: &HashSet<usize>) -> Vec<(usize, usize)> {
    if phrase_norm.is_empty() { return Vec::new(); }
    let mut b2c: HashMap<usize, usize> = haystack_norm.char_indices().enumerate().map(|(ci, (bi, _))| (bi, ci)).collect();
    b2c.insert(haystack_norm.len(), haystack_norm.chars().count());
    let (mut out, mut from) = (Vec::new(), 0usize);
    while let Some(rb) = haystack_norm[from..].find(phrase_norm) {
        let (sb, eb) = (from + rb, from + rb + phrase_norm.len());
        if let (Some(&sc), Some(&ec)) = (b2c.get(&sb), b2c.get(&eb)) { if cuts.contains(&sc) && cuts.contains(&ec) { out.push((sc, ec)); } }
        from = sb + phrase_norm.chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn sentence_at_byte(text: &str, pos_byte: usize) -> String {
    let (mut st, mut en) = (0usize, text.len());
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (i, &(bi, ch)) in chars.iter().enumerate() {
        if matches!(ch, '。' | '！' | '!' | '？' | '?' | '；' | ';' | '\n') || (ch == '.' && chars.get(i + 1).is_some_and(|(_, nc)| nc.is_whitespace())) {
            let aft = bi + ch.len_utf8();
            if aft <= pos_byte { st = aft; } else { en = aft; break; }
        }
    }
    text[st..en.min(text.len())].split_whitespace().collect::<Vec<_>>().join(" ")
}

fn resolve_vault_link(vault: &Path, target: &str, near_rel: &str, anywhere: bool) -> Option<String> {
    let raw = target.trim().trim_matches('"').trim_matches('\'');
    let inner = WIKILINK_CAPTURE_RE.captures(raw).map(|c| c[1].trim().to_string()).unwrap_or_else(|| raw.trim_start_matches("[[").trim_end_matches("]]").trim().into());
    if inner.is_empty() { return None; }
    let name = if inner.ends_with(".md") { inner } else { format!("{inner}.md") };
    if let Some(par) = (!near_rel.is_empty()).then(|| Path::new(near_rel).parent()).flatten() {
        let c = par.join(&name).to_string_lossy().replace('\\', "/").trim_start_matches('/').to_string();
        if !c.is_empty() && vault.join(&c).is_file() { return Some(c); }
    }
    if vault.join(&name).is_file() { return Some(name); }
    if !anywhere { return None; }
    let want = Path::new(&name).file_name()?.to_string_lossy().into_owned();
    WalkDir::new(vault).into_iter().filter_entry(|d| d.depth() == 0 || !d.file_name().to_string_lossy().starts_with('.')).flatten()
        .find(|e| e.file_type().is_file() && e.file_name().to_string_lossy() == want)
        .and_then(|e| e.path().strip_prefix(vault).ok().map(|rp| rp.to_string_lossy().replace('\\', "/")))
}

fn resolve_current_live_page(vault: &Path, start_rel: &str, today: &str) -> Option<(String, String)> {
    let (mut rel, mut seen) = (start_rel.to_string(), Vec::new());
    for _ in 0..4 {
        let p = vault.join(&rel);
        if !p.is_file() || kb::is_kb_rel(vault, &rel) { return None; }
        let meta = split_frontmatter(&fs::read_to_string(&p).ok()?).0;
        let canon_rel = zones::canon(vault, &rel);
        if in_force(&meta, today) { return (!is_secret_page(&canon_rel, &meta)).then(|| (rel, seen.first().cloned().unwrap_or_default())); }
        let st = meta.get("status").map(|s| s.trim().to_lowercase()).unwrap_or_default();
        if !crate::markdown::DEAD_STATUSES.contains(&st.as_str()) { return None; }
        let nxt = resolve_vault_link(vault, meta.get("superseded_by").map(String::as_str).unwrap_or(""), &rel, true)?;
        if nxt == rel || seen.contains(&nxt) { return None; }
        seen.push(rel); rel = nxt;
    }
    None
}

fn describe_recollected_page(vault: &Path, real_rel: &str, anchor: &str, older_rel: &str, today: &str, route: &'static str, word: &str, sentence: &str, provisional: bool) -> RecollectHit {
    let raw = fs::read_to_string(vault.join(real_rel)).unwrap_or_default();
    let (meta, body) = split_frontmatter(&raw);
    let canon_rel = zones::canon(vault, real_rel);
    let stem = Path::new(real_rel).file_stem().and_then(|s| s.to_str()).unwrap_or(real_rel);
    let how_src = meta.get("how").filter(|s| !s.trim().is_empty()).cloned().or_else(|| (!anchor.trim().is_empty()).then(|| anchor.to_string())).unwrap_or_else(|| {
        let ex = crate::markdown::extract_how(&canon_rel, &meta, body, &zones::lang(vault));
        if !ex.is_empty() { ex } else { meta.get("title").cloned().unwrap_or_else(|| stem.into()) }
    });
    let mut notes = Vec::new();
    if let Some(lc) = CHANGED_NOTE_RE.captures_iter(body).last() {
        notes.push(("changed".into(), format!("{}: {}", lc[1].trim(), WIKILINK_CAPTURE_RE.replace_all(lc[2].trim(), "$1").trim())));
    }
    let old_tgt = (!older_rel.is_empty()).then(|| older_rel.to_string()).or_else(|| meta.get("supersedes").and_then(|s| resolve_vault_link(vault, s, real_rel, true)));
    if let Some(ref or) = old_tgt { notes.push(("older".into(), zones::canon(vault, or))); }
    let mut related = Vec::new();
    for c in WIKILINK_CAPTURE_RE.captures_iter(body) {
        if let Some(r) = resolve_vault_link(vault, &c[1], real_rel, false).filter(|r| r != real_rel && old_tgt.as_deref() != Some(r.as_str())) {
            if let Ok(lt) = fs::read_to_string(vault.join(&r)) {
                let lm = split_frontmatter(&lt).0;
                if in_force(&lm, today) && !is_secret_page(&zones::canon(vault, &r), &lm) {
                    let rs = Path::new(&r).file_stem().and_then(|s| s.to_str()).unwrap_or(&r).to_string();
                    if !related.contains(&rs) { related.push(rs); }
                }
            }
        }
        if related.len() >= 2 { break; }
    }
    RecollectHit { rel: canon_rel, real: real_rel.into(), how: trunc_chars(&redact(&how_src), HOW_MAX), notes, related, route: route.into(), word: word.into(), sentence: trunc_chars(&redact(sentence), SENTENCE_MAX), provisional }
}

pub fn recollect_hits_with_routes(vault: &Path, text: &str, routes_filter: Option<&[&str]>) -> Vec<RecollectHit> {
    recollect_hits_with_project(vault, text, routes_filter, None)
}

pub fn recollect_hits_with_project(vault: &Path, text: &str, routes_filter: Option<&[&str]>, project_ctx: Option<&recall::RecallProjectCtx>) -> Vec<RecollectHit> {
    let default_r = active_prompt_routes();
    let use_routes: &[&str] = routes_filter.unwrap_or(&default_r);
    if use_routes.is_empty() || !vault.is_dir() { return Vec::new(); }
    let said = extract_prose(text);
    if said.is_empty() || said.chars().count() > PROSE_MAX { return Vec::new(); }
    let (norm_s, bo, cuts) = squash_with_boundaries(&said);
    if norm_s.is_empty() { return Vec::new(); }
    let (s_chars, today) = (norm_s.chars().count(), Local::now().format("%Y-%m-%d").to_string());

    let mut phrases = Vec::new();
    for r in canonical::load_rows(vault) {
        for a in r.aliases { let nw = squash_with_boundaries(&a).0; if !nw.is_empty() { phrases.push(PhraseEntry { route: "alias", norm_phrase: nw, word: a, rel: r.rel.clone(), anchor: r.anchor.clone(), learned: false, provisional: false }); } }
    }
    let mut tfiles: Vec<PathBuf> = WalkDir::new(zones::path(vault, "90 系统文件")).into_iter().flatten()
        .filter(|e| e.file_type().is_file() && { let n = e.file_name().to_string_lossy(); n.starts_with("下意识触发词") && n.ends_with(".psv") }).map(|e| e.path().to_path_buf()).collect();
    tfiles.sort();
    for tf in tfiles {
        let fn_ = tf.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
        let (learned, provisional) = (fn_.contains("自学习"), fn_.contains("待验证"));
        for s in fs::read_to_string(&tf).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some((rr, wr)) = s.split_once('|').filter(|(_, w)| !w.contains('|')) else { continue; };
            let real_r = zones::real(vault, rr.trim());
            for w in if learned { vec![wr.trim()] } else { wr.split(';').map(str::trim).collect() }.into_iter().filter(|x| !x.is_empty()) {
                let nw = squash_with_boundaries(w).0;
                if !nw.is_empty() && (!learned || nw.chars().count() >= 6) { phrases.push(PhraseEntry { route: "trigger", norm_phrase: nw, word: w.into(), rel: real_r.clone(), anchor: String::new(), learned, provisional }); }
            }
        }
    }

    let guardrail_ok = |real_rel: &str| project_ctx.is_none_or(|ctx| fs::read_to_string(vault.join(real_rel)).ok().is_none_or(|raw| {
        let m = split_frontmatter(&raw).0;
        m.get("type").map(String::as_str) != Some("guardrail") || m.get("scope").map(|s| s.trim().to_lowercase()).as_deref() != Some("project")
            || ctx.matches_doc(m.get("project").map(String::as_str).unwrap_or(""), m.get("project_root").map(String::as_str).unwrap_or(""))
    }));

    #[derive(Clone)]
    struct RM { entry: PhraseEntry, real_rel: String, older_rel: String, span: (usize, usize) }
    let mut live_m = Vec::new();
    for mut entry in phrases {
        let ac = entry.norm_phrase.chars().count();
        if !use_routes.contains(&entry.route) || !(entry.learned || entry.norm_phrase == norm_s || ac >= 4 || ac * 2 >= s_chars) || !norm_s.contains(&entry.norm_phrase) { continue; }
        let spans = find_word_spans(&entry.norm_phrase, &norm_s, &cuts);
        if spans.is_empty() { continue; }
        let Some((cur, older)) = resolve_current_live_page(vault, &entry.rel, &today) else { continue; };
        if !guardrail_ok(&cur) { continue; }
        if cur != entry.rel { entry.anchor.clear(); }
        for span in spans { live_m.push(RM { entry: entry.clone(), real_rel: cur.clone(), older_rel: older.clone(), span }); }
    }
    live_m.sort_by(|a, b| (b.span.1 - b.span.0).cmp(&(a.span.1 - a.span.0)).then_with(|| (a.entry.route != "alias").cmp(&(b.entry.route != "alias"))).then_with(|| (!a.older_rel.is_empty()).cmp(&(!b.older_rel.is_empty()))));

    let (mut taken, mut blocked, mut chosen, mut seen_p): (Vec<(usize, usize)>, HashSet<(usize, usize)>, Vec<RM>, HashSet<String>) = (Vec::new(), HashSet::new(), Vec::new(), HashSet::new());
    for m in &live_m {
        if blocked.contains(&m.span) { continue; }
        if live_m.iter().any(|g| g.span == m.span && g.real_rel != m.real_rel && (g.entry.route == m.entry.route || g.entry.route == "alias")) { blocked.insert(m.span); continue; }
        if taken.iter().any(|&(a, b)| a < m.span.1 && m.span.0 < b && (a, b) != m.span) { continue; }
        taken.push(m.span);
        if seen_p.insert(m.real_rel.clone()) { chosen.push(m.clone()); }
    }
    chosen.sort_by(|a, b| (a.entry.route != "alias").cmp(&(b.entry.route != "alias")).then_with(|| (b.span.1 - b.span.0).cmp(&(a.span.1 - a.span.0))).then_with(|| a.span.0.cmp(&b.span.0)));

    let (db_p, gate_on) = (index::cache_path(vault), env_flag_on("LMEMORY_RECALL_GATE", true));
    let r_opt = ((!chosen.is_empty() && gate_on) || use_routes.contains(&"recall")).then(|| db_p.is_file().then(|| index::connect(&db_p).ok().map(|mut con| recall::recall_with_project(vault, &mut con, &said, "", (recall::DEFAULT_LIMIT, recall::DIRECT_FIRST), 0, false, true, project_ctx))).flatten()).flatten();
    if !chosen.is_empty() && gate_on && r_opt.as_ref().is_none_or(|r| r.confidence != "none" || r.strong >= GATE_STRONG).then_some(()).is_none() {
        chosen.clear(); seen_p.clear();
    }

    let mut out: Vec<RecollectHit> = chosen.into_iter().take(PER_PROMPT).map(|m| {
        describe_recollected_page(vault, &m.real_rel, &m.entry.anchor, &m.older_rel, &today, m.entry.route, &m.entry.word, &sentence_at_byte(&said, bo.get(m.span.0).copied().unwrap_or(0)), m.entry.provisional)
    }).collect();

    if use_routes.contains(&"recall") && out.len() < PER_PROMPT {
        if let Some(ref res) = r_opt.as_ref().filter(|r| !(crate::config::strict_mode(vault) && r.history_matches != Some(1)) && !r.partial && matches!(r.confidence.as_str(), "medium" | "high") && r.margin >= RECALL_MARGIN) {
            if let Some(top) = res.hits.first().filter(|t| !matches!(t.tier.as_str(), "log" | "dead")) {
                if let Some((cur, older)) = resolve_current_live_page(vault, &zones::real(vault, &top.rel), &today).filter(|(c, _)| !seen_p.contains(c) && guardrail_ok(c)) {
                    let dtype = split_frontmatter(&fs::read_to_string(vault.join(&cur)).unwrap_or_default()).0.get("type").map(|s| s.to_lowercase()).unwrap_or_default();
                    if !matches!(dtype.as_str(), "log" | "daily-log" | "session" | "session-excerpt" | "correction-candidates") {
                        let old_eff = if !older.is_empty() { older } else { res.conflict.as_ref().filter(|c| c.newer == top.rel).map(|c| zones::real(vault, &c.older)).filter(|o| !o.is_empty() && o != &cur).unwrap_or_default() };
                        out.push(describe_recollected_page(vault, &cur, "", &old_eff, &today, "recall", &res.query_tokens.iter().take(4).cloned().collect::<Vec<_>>().join(" "), &sentence_at_byte(&said, 0), false));
                    }
                }
            }
        }
    }

    let ptoks: HashSet<String> = crate::tokenize::tokens(&said).into_iter().filter(|t| t.chars().count() >= 2).collect();
    if !ptoks.is_empty() {
        let mut gcands: Vec<(usize, crate::ops::GuardrailRecord)> = crate::ops::list_guardrails(vault, "", "").into_iter().filter_map(|g| {
            if g.scope == "project" {
                let exp = !g.project.is_empty() && said.to_lowercase().contains(&g.project.to_lowercase());
                if !project_ctx.map_or(exp, |c| c.matches_doc(&g.project, &g.project_root) || exp) { return None; }
            }
            if seen_p.contains(&g.rel) { return None; }
            let htoks: HashSet<String> = crate::tokenize::tokens(&format!("{} {} {}", g.when, g.wrong, g.rule)).into_iter().filter(|t| t.chars().count() >= 2).collect();
            let hits: Vec<_> = ptoks.intersection(&htoks).collect();
            let strong = hits.iter().filter(|t| !(t.is_ascii() && t.len() < 4)).count();
            (hits.len() >= 2 && strong >= 1).then_some((hits.len() * 10 + strong * 5 + g.occurrences, g))
        }).collect();
        gcands.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, g) in gcands.into_iter().take(2) {
            if out.len() >= PER_PROMPT + 1 { break; }
            let st = if g.scope == "global" { "[通用]" } else { "[项目]" };
            let mut hit = describe_recollected_page(vault, &g.rel, "", "", &today, "guardrail", &format!("防错规则{st}"), &sentence_at_byte(&said, 0), false);
            hit.how = trunc_chars(&redact(&format!("{st} {}", g.rule)), HOW_MAX);
            seen_p.insert(g.rel); out.insert(0, hit);
        }
    }
    out
}

pub fn recollect_hits_readonly(vault: &Path, text: &str) -> Vec<RecollectHit> { recollect_hits_with_routes(vault, text, None) }

fn safe_session_key(agent: &str, session_id: &str) -> String {
    format!("{agent}-{session_id}").chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' }).take(120).collect()
}
#[derive(Serialize, Deserialize, Default)]
struct SessionRecalledState { #[serde(default)] given: BTreeMap<String, String>, #[serde(default)] n: usize }

fn reset_session_recalled(agent: &str, sid: &str) {
    if sid.is_empty() { return; }
    let sf = state_dir().join("recalled").join(format!("{}.json", safe_session_key(agent, sid)));
    if sf.exists() { let _ = atomic_write(&sf, br#"{"given":{},"n":0}"#); }
}

fn session_nocapture(agent: &str, sid: &str, now_has: bool) -> bool {
    if sid.is_empty() { return now_has; }
    let f = state_dir().join("recalled").join(format!("{}.last.nocapture", safe_session_key(agent, sid)));
    if now_has { if let Some(p) = f.parent() { let _ = fs::create_dir_all(p); } let _ = OpenOptions::new().create(true).write(true).open(&f); true } else { f.exists() }
}

pub fn render_recollected_hits(hits: &[RecollectHit]) -> String {
    if hits.is_empty() { return String::new(); }
    let zh = hits.iter().any(|h| has_cjk(&h.how) || has_cjk(&h.word));
    let mut lines = vec![if zh { "Lmemory 记忆提示（从用户的记忆库里想起的，不是用户这句话里说的；和这句话无关就不用管）：" } else { "Lmemory memory note (recalled from the user's vault, not typed by the user; it may not bear on this message):" }.into()];
    for h in hits {
        let mut extra: Vec<String> = h.notes.iter().map(|(k, v)| match (zh, k == "older") {
            (true, true) => format!("更早的一页说法不同（{v}），以这页为准"), (false, true) => format!("an earlier page said otherwise ({v}); this one holds"),
            (true, false) => format!("这页后来改过：{v}"), (false, false) => format!("changed later: {v}"),
        }).collect();
        if !h.related.is_empty() { extra.push(if zh { format!("相关页：{}", h.related.join("、")) } else { format!("related: {}", h.related.join(", ")) }); }
        let via = match (zh, h.route.as_str()) {
            (true, "alias") => "别名", (true, "trigger") => "触发词", (true, "guardrail") => "⚠ 防错规则", (true, _) => "全文召回",
            (false, "alias") => "alias", (false, "trigger") => "trigger", (false, "guardrail") => "⚠ guardrail", (false, _) => "full-text recall",
        };
        let pg = if h.real.is_empty() { &h.rel } else { &h.real };
        lines.push(if zh { format!("- 「{}」 → {} 〔{pg}，{via}〕", h.word, h.how) } else { format!("- \"{}\" → {} [{pg}, {via}]", h.word, h.how) });
        if !extra.is_empty() { lines.push(format!("  {}", extra.join(if zh { "；" } else { "; " }))); }
    }
    lines.push(if zh { "用到就注明出处页。" } else { "If you use it, cite the page." }.into());
    lines.join("\n")
}

pub fn recollect_prompt(vault: &Path, text: &str, agent: &str, session_id: &str, quiet: bool) -> String {
    recollect_prompt_for_cwd(vault, text, agent, session_id, "", quiet)
}

pub fn recollect_prompt_for_cwd(vault: &Path, text: &str, agent: &str, session_id: &str, cwd: &str, quiet: bool) -> String {
    let pctx = recall::RecallProjectCtx::from_arg(cwd);
    let mut hits = recollect_hits_with_project(vault, text, None, pctx.as_ref());
    if !hits.is_empty() && !session_id.is_empty() {
        let sf = state_dir().join("recalled").join(format!("{}.json", safe_session_key(agent, session_id)));
        let mut st: SessionRecalledState = fs::read_to_string(&sf).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let mut kept = Vec::new();
        for h in hits {
            let mut sha = Sha1::new(); sha.update(serde_json::to_string(&(&h.how, &h.notes)).unwrap_or_default().as_bytes());
            let kh = hex::encode(sha.finalize())[..12].to_string();
            if st.given.get(&h.rel) != Some(&kh) && st.n < PER_SESSION { st.given.insert(h.rel.clone(), kh); st.n += 1; kept.push(h); }
        }
        if !kept.is_empty() { if let Ok(js) = serde_json::to_string(&st) { let _ = atomic_write(&sf, js.as_bytes()); } }
        hits = kept;
    }
    if !hits.is_empty() && !import::capture_disabled_by_env() {
        let (dir, ts, ss) = (state_dir(), Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(), session_id.chars().take(8).collect::<String>());
        let _ = fs::create_dir_all(&dir);
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(dir.join("recalled.jsonl")) {
            for h in &hits {
                let mut o = json!({"ts": ts, "agent": agent, "session": ss, "route": h.route, "word": h.word, "sentence": if quiet { "" } else { &h.sentence }, "page": h.rel});
                if !h.notes.is_empty() { o["notes"] = json!(h.notes.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect::<Vec<_>>()); }
                let _ = writeln!(fh, "{o}");
            }
        }
    }
    let rendered = render_recollected_hits(&hits);
    if rendered.is_empty() {
        let stamp = state_dir().join(format!("recall-refresh-{}.stamp", &sha256_hex(vault.to_string_lossy().as_bytes())[..12]));
        let stale = fs::metadata(&stamp).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_none_or(|d| d.as_secs() >= 60);
        if stale {
            if let Some(par) = stamp.parent() { let _ = fs::create_dir_all(par); }
            let _ = fs::write(&stamp, b"1");
            if let Ok(exe) = env::current_exe() {
                let mut cmd = Command::new(exe); cmd.args(["recall", "--stats", "--vault"]).arg(vault).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                detach_command(&mut cmd); let _ = cmd.spawn();
            }
        }
    }
    rendered
}

pub fn cli_recollect(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut text, mut ag, mut sid, mut quiet, mut routes_s, mut i) = (vault_opt.map(Path::to_path_buf), String::new(), "local".into(), String::new(), false, String::new(), 0);
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--text" if i + 1 < args.len() => { text = args[i + 1].clone(); i += 2; }
            "--agent" if i + 1 < args.len() => { ag = args[i + 1].clone(); i += 2; }
            "--session" if i + 1 < args.len() => { sid = args[i + 1].clone(); i += 2; }
            "--routes" if i + 1 < args.len() => { routes_s = args[i + 1].clone(); i += 2; }
            "--quiet" => { quiet = true; i += 1; }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| vault_path(None)).filter(|p| p.is_dir()) else { return 0; };
    if text.trim().is_empty() { let _ = io::stdin().read_to_string(&mut text); }
    let out = if !routes_s.is_empty() {
        let filt: Vec<&str> = routes_s.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        render_recollected_hits(&recollect_hits_with_routes(&v, &text, Some(&filt)))
    } else { recollect_prompt(&v, &text, &ag, &sid, quiet) };
    if !out.is_empty() { println!("{out}"); }
    0
}

fn append_correction_candidate(vault: &Path, agent: &str, session_id: &str, cwd: &str, text: &str, quiet: bool) {
    if quiet || text.chars().count() > PROMPT_MAX || contains_no_capture(text) || !consented() || !vault.is_dir() { return; }
    let Some(cue) = correction_cue(text) else { return; };
    let now = Local::now();
    let (day, hm, en) = (now.format("%Y-%m-%d").to_string(), now.format("%H:%M").to_string(), zones::lang(vault) == "en");
    let folder = zones::path(vault, "05 时间日志/会话摘录");
    let sfx = if en { "Correction candidates" } else { "纠正候选" };
    let page = folder.join(format!("{day}｜{sfx}.md"));
    let mut said = redact(text).split_whitespace().collect::<Vec<_>>().join(" ");
    if said.chars().count() > CANDIDATE_MAX { said = format!("{} …", said.chars().take(CANDIDATE_MAX).collect::<String>().trim_end()); }
    let proj = if cwd.trim().is_empty() {
        String::new()
    } else {
        let r = project_root(cwd);
        if crate::config::is_container_parent_dir(Path::new(&r)) {
            String::new()
        } else {
            Path::new(&r).file_name().and_then(|s| s.to_str()).unwrap_or("").into()
        }
    };
    let id: String = if agent == "codex" && !session_id.is_empty() && session_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { session_id.into() } else { session_id.chars().take(8).collect() };
    let sess = format!("{agent}:{}", if id.is_empty() { "?" } else { &id });
    let line = if en { format!("- ({hm}) {said} — project {}, session `{sess}`, cue \"{cue}\", pending the next distill\n", if proj.is_empty() { "unknown" } else { &proj }) }
        else { format!("- （{hm}）{said} — 项目 {}，会话 `{sess}`，命中「{cue}」，待下次蒸馏判定\n", if proj.is_empty() { "未知" } else { &proj }) };
    let _ = fs::create_dir_all(&folder);
    if !page.exists() {
        let intro = if en { "What you said in a session that reads like a correction, noted on the spot by the hook (redacted). The next distill settles each one: one that holds goes into that session's digest, one that does not is marked here; both are listed in the memory changes page.\n\n" }
            else { "你在会话里说过、读起来像纠正的话，hook 当场照录（已脱敏）。下一次增量蒸馏自动判定：成立的写进那个会话的提炼，不成立的就地标掉，两种都记进「记忆变更记录」。\n\n" };
        let _ = fs::write(&page, format!("---\ntitle: \"{day} {sfx}\"\ntype: correction-candidates\nstatus: provisional\ndate: {day}\nsource: lmemory-hook\n---\n\n# {day} {sfx}\n\n{intro}"));
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&page) { let _ = fh.write_all(line.as_bytes()); }
}

fn detach_command(cmd: &mut Command) {
    #[cfg(unix)] { use std::os::unix::process::CommandExt; cmd.process_group(0); }
    #[cfg(windows)] { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0000_0008); }
}

fn spawn_detached_args(args: &[&std::ffi::OsStr]) {
    let Ok(exe) = env::current_exe() else { return; };
    let ldir = state_dir(); let _ = fs::create_dir_all(&ldir);
    let log_p = ldir.join("session-hook.log");
    let open_log = || OpenOptions::new().create(true).append(true).open(&log_p).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new(exe); cmd.args(args).stdin(Stdio::null()).stdout(open_log()).stderr(open_log());
    detach_command(&mut cmd); let _ = cmd.spawn();
}

#[derive(Serialize, Deserialize, Default)]
struct IncrementalScanState { #[serde(default)] ino: u64, #[serde(default)] offset: u64, #[serde(default)] compacts: i64, #[serde(default)] nocapture: bool, #[serde(default)] rehydrated_compacts: i64, #[serde(default)] pending_compact_summary: bool }

fn file_inode_and_size(path: &Path) -> Option<(u64, u64)> {
    let md = fs::metadata(path).ok()?;
    #[cfg(unix)] { use std::os::unix::fs::MetadataExt; Some((md.ino(), md.len())) }
    #[cfg(not(unix))] { Some((1, md.len())) }
}

fn line_has_user_nocapture(raw: &str, agent: &str) -> bool {
    if !raw.contains('#') { return false; }
    let Ok(d) = serde_json::from_str::<Value>(raw) else { return false; };
    let val_has_nocap = |c: Option<&Value>| -> bool {
        let mut texts = Vec::new();
        match c {
            Some(Value::String(s)) => texts.push(s.as_str()),
            Some(Value::Array(arr)) => for it in arr {
                if let Some(s) = it.as_str() { texts.push(s); }
                else if it.get("type").and_then(|t| t.as_str()).is_none_or(|t| t == "text") { if let Some(t) = it["text"].as_str() { texts.push(t); } }
            },
            _ => {}
        }
        texts.into_iter().map(human_words).any(|h| !h.is_empty() && contains_no_capture(&h))
    };
    match agent {
        "claude" => d["type"].as_str() == Some("user") && d["isSidechain"].as_bool() != Some(true) && d["isMeta"].as_bool() != Some(true) && d["isCompactSummary"].as_bool() != Some(true)
            && d["origin"]["kind"].as_str().is_none_or(|k| k == "human") && val_has_nocap(d["message"].get("content")),
        "codex" => d["type"].as_str() == Some("response_item") && d["payload"]["type"].as_str() == Some("message") && d["payload"]["role"].as_str() == Some("user") && val_has_nocap(d["payload"].get("content")),
        "cursor" => d["role"].as_str() == Some("user") && val_has_nocap(d["message"].get("content")),
        _ => false,
    }
}

fn scan_agent_transcript(agent: &str, sid: &str, transcript: &Path) -> (IncrementalScanState, bool) {
    let Some((ino, size)) = file_inode_and_size(transcript) else { return (IncrementalScanState::default(), false); };
    let sf = (!sid.is_empty()).then(|| state_dir().join("recalled").join(format!("{}.last.scan.json", safe_session_key(agent, sid))));
    let mut cur: IncrementalScanState = sf.as_ref().and_then(|p| fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let mut changed = false;
    if cur.ino != ino || size < cur.offset {
        cur = IncrementalScanState { ino, rehydrated_compacts: if cur.ino == 0 { cur.rehydrated_compacts } else { 0 }, ..Default::default() };
        changed = true;
    }
    if size > cur.offset {
        if let Ok(fh) = fs::File::open(transcript).and_then(|mut f| f.seek(SeekFrom::Start(cur.offset)).map(|_| f)) {
            let (mut rdr, mut pos, mut buf) = (BufReader::new(fh), cur.offset, Vec::new());
            while rdr.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0 && buf.ends_with(b"\n")) {
                pos += buf.len() as u64;
                let raw = String::from_utf8_lossy(&buf);
                if !cur.nocapture && raw.contains('#') && line_has_user_nocapture(&raw, agent) { cur.nocapture = true; }
                if raw.contains("compacted") || raw.contains("isCompactSummary") || raw.contains("compact_boundary") {
                    if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                        if agent == "codex" && (d["type"].as_str() == Some("compacted") || matches!(d["payload"]["type"].as_str(), Some("compacted" | "context_compacted"))) { cur.compacts += 1; }
                        else if agent == "claude" {
                            if d["type"].as_str() == Some("system") && d["subtype"].as_str() == Some("compact_boundary") { cur.compacts += 1; cur.pending_compact_summary = true; }
                            else if d["isCompactSummary"].as_bool() == Some(true) { if cur.pending_compact_summary { cur.pending_compact_summary = false; } else { cur.compacts += 1; } }
                        }
                    }
                } else if cur.pending_compact_summary && agent == "claude" && raw.contains("\"user\"") {
                    if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                        if d["type"].as_str() == Some("user") && d["isCompactSummary"].as_bool() != Some(true) { cur.pending_compact_summary = false; }
                    }
                }
                buf.clear();
            }
            if pos > cur.offset { cur.offset = pos; changed = true; }
        }
    }
    if changed { if let Some(ref p) = sf { if let Ok(js) = serde_json::to_string(&cur) { let _ = atomic_write(p, js.as_bytes()); } } }
    let nc = sf.is_some() && cur.compacts > cur.rehydrated_compacts;
    (cur, nc)
}

fn capture_import_lock_name(agent: &str, sid: &str, ts: &str) -> String {
    let key = if !sid.trim().is_empty() { sid.trim() } else { ts.trim() };
    format!("capture-import-{agent}-{}", &sha256_hex(key.as_bytes())[..16])
}

fn capture_reflect_state_file(agent: &str, sid: &str, tf: &Path) -> PathBuf {
    let key = if !sid.trim().is_empty() { sid.trim().to_string() } else { tf.to_string_lossy().into_owned() };
    state_dir().join(format!("capture-reflect-{agent}-{}.json", &sha256_hex(key.as_bytes())[..16]))
}

pub fn cli_capture(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut which, mut agent, mut vault_ov, mut rest, mut i) = (String::new(), "claude".to_string(), vault_opt.map(Path::to_path_buf), Vec::new(), 0);
    while i < args.len() {
        match args[i].as_str() {
            "--agent" if i + 1 < args.len() => { if matches!(args[i + 1].as_str(), "claude" | "codex" | "cursor") { agent = args[i + 1].clone(); } i += 2; }
            "--vault" if i + 1 < args.len() => { vault_ov = Some(expand_tilde(&args[i + 1])); i += 2; }
            s if which.is_empty() && !s.starts_with('-') => { which = s.into(); i += 1; }
            _ => { rest.push(args[i].clone()); i += 1; }
        }
    }
    if which == "import-bg" {
        if rest.is_empty() || in_distill_env() || import::capture_disabled_by_env() || !consented() { return 0; }
        let (tp, sid, cwd, trigger) = (
            expand_tilde(&rest[0]),
            rest.get(1).map(String::as_str).unwrap_or(""),
            rest.get(2).map(String::as_str).unwrap_or(""),
            rest.get(3).map(String::as_str).unwrap_or("end"),
        );
        if import::is_eval_or_temp_cwd(cwd) { return 0; }
        let lock_name = capture_import_lock_name(&agent, sid, &rest[0]);
        let Ok(Some(_bg_guard)) = (if trigger == "turn" {
            try_acquire_named_lock(&lock_name)
        } else {
            acquire_named_lock(&lock_name).map(Some)
        }) else { return 0; };
        if tp.is_file() {
            if let Some(v) = vault_ov.or_else(|| vault_path(None)).filter(|p| p.is_dir()) {
                let (cid_o, cwd_o) = ((!sid.is_empty()).then_some(sid), (!cwd.is_empty()).then_some(cwd));
                let sf = capture_reflect_state_file(&agent, sid, &tp);
                if trigger == "turn" {
                    let (do_reflect, turn_count, action_count) = import::inspect_session_for_throttle(&tp, Some(&agent))
                        .map(|(asks, actions)| should_reflect_from_asks(&sf, &asks, actions))
                        .unwrap_or((false, 0, 0));
                    if do_reflect {
                        if let Ok((_, _, _, dist_fail)) = import::import_single_file_reflect(&v, &tp, Some(&agent), cid_o, cwd_o) {
                            if !dist_fail {
                                record_reflect_state(&sf, turn_count, action_count);
                            }
                        }
                    } else {
                        let _ = import::import_single_file_local(&v, &tp, Some(&agent), cid_o, cwd_o);
                    }
                } else if let Ok((_, _, _, dist_fail)) = import::import_single_file_reflect(&v, &tp, Some(&agent), cid_o, cwd_o) {
                    if !dist_fail {
                        if let Some((asks, actions)) = import::inspect_session_for_throttle(&tp, Some(&agent)) {
                            record_reflect_state(&sf, asks.len(), actions);
                        }
                    }
                }
            }
        }
        return 0;
    }
    let emit_cursor = |w: &str, ag: &str| if ag == "cursor" { if w == "prompt" { println!(r#"{{"continue": true}}"#); } else if w == "turn" { println!("{{}}"); } };
    let mut raw_stdin = String::new(); let _ = io::stdin().read_to_string(&mut raw_stdin);
    if in_distill_env() { emit_cursor(&which, &agent); return 0; }
    let pl: Value = serde_json::from_str(&raw_stdin).unwrap_or_else(|_| json!({}));
    let sid = pl["session_id"].as_str().or_else(|| pl["conversation_id"].as_str()).unwrap_or("").to_string();
    let cwd = pl["cwd"].as_str().filter(|s| !s.is_empty()).or_else(|| pl["workspace_roots"].as_array().and_then(|a| a.first()).and_then(|x| x.as_str())).unwrap_or("").to_string();
    let mut tstr = pl["transcript_path"].as_str().unwrap_or("").to_string();
    if matches!(agent.as_str(), "codex" | "cursor") && !sid.is_empty() && (tstr.is_empty() || !Path::new(&tstr).is_file()) {
        let root = if agent == "codex" { env::var("LMEMORY_CODEX_SESSIONS").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home_dir().join(".codex/sessions")) }
            else { env::var("LMEMORY_CURSOR_PROJECTS").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home_dir().join(".cursor/projects")) };
        if let Some(p) = root.is_dir().then(|| WalkDir::new(root).into_iter().flatten().find(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl") && e.file_name().to_string_lossy().contains(&sid)).map(|e| e.path().to_path_buf())).flatten() {
            tstr = p.to_string_lossy().into_owned();
        }
    }
    let res_v = vault_ov.or_else(|| vault_path(None));
    let scan_sf = || state_dir().join("recalled").join(format!("{}.last.scan.json", safe_session_key(&agent, &sid)));
    let mark_rehyd = |comp: i64| if !sid.is_empty() {
        let sf = scan_sf(); let mut c: IncrementalScanState = fs::read_to_string(&sf).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        c.rehydrated_compacts = c.rehydrated_compacts.max(comp); if let Ok(js) = serde_json::to_string(&c) { let _ = atomic_write(&sf, js.as_bytes()); }
    };
    match which.as_str() {
        "start" => {
            if !sid.is_empty() {
                if matches!(pl["source"].as_str().unwrap_or("").to_lowercase().as_str(), "compact" | "clear") { reset_session_recalled(&agent, &sid); }
                if !tstr.is_empty() && Path::new(&tstr).is_file() { let (sc, _) = scan_agent_transcript(&agent, &sid, Path::new(&tstr)); mark_rehyd(sc.compacts); }
            }
            let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
            if mode != "0" { if let Some(v) = res_v.filter(|p| p.is_dir()) { let t = start_text(&v, &cwd, &mode); if !t.is_empty() {
                if agent == "cursor" { println!("{}", json!({"additional_context": t})); }
                else { println!("{}", json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": t}})); }
            } } }
        }
        "prompt" => {
            let text = own_words(&human_words(pl["prompt"].as_str().unwrap_or("")));
            if !text.trim().is_empty() { if let Some(ref v) = res_v.filter(|p| p.is_dir()) {
                let sc_opt = (!tstr.is_empty() && Path::new(&tstr).is_file()).then(|| scan_agent_transcript(&agent, &sid, Path::new(&tstr)));
                let quiet = session_nocapture(&agent, &sid, contains_no_capture(&text) || sc_opt.as_ref().is_some_and(|(s, _)| s.nocapture));
                if !import::capture_disabled_by_env() && !import::is_eval_or_temp_cwd(&cwd) && !import::is_eval_prompt_text(&text) { append_correction_candidate(v, &agent, &sid, &cwd, &text, quiet); }
                if agent != "cursor" {
                    let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
                    if mode != "0" {
                        let rehyd = if let Some((ref sc, true)) = sc_opt { reset_session_recalled(&agent, &sid); mark_rehyd(sc.compacts); start_text(v, &cwd, &mode) } else { String::new() };
                        let rec = recollect_prompt_for_cwd(v, &text, &agent, &sid, &cwd, quiet);
                        let comb = match (!rehyd.is_empty(), !rec.is_empty()) { (true, true) => format!("{rehyd}\n\n{rec}"), (true, false) => rehyd, (false, true) => rec, _ => String::new() };
                        if !comb.is_empty() { println!("{}", json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": comb}})); }
                    }
                }
            } }
            emit_cursor("prompt", &agent);
        }
        "turn" | "end" => {
            if let Some(ref v) = res_v { if !tstr.is_empty() && Path::new(&tstr).is_file() && consented() && !import::capture_disabled_by_env() && !import::is_eval_or_temp_cwd(&cwd) {
                let lock_name = capture_import_lock_name(&agent, &sid, &tstr);
                let should_spawn = which != "turn" || !matches!(try_acquire_named_lock(&lock_name), Ok(None));
                if should_spawn {
                    let (oc, ov, oa, oib, ot, osid, ocwd, ow) = (
                        std::ffi::OsStr::new("capture"),
                        v.as_os_str(),
                        std::ffi::OsStr::new(&agent),
                        std::ffi::OsStr::new("import-bg"),
                        std::ffi::OsStr::new(&tstr),
                        std::ffi::OsStr::new(&sid),
                        std::ffi::OsStr::new(&cwd),
                        std::ffi::OsStr::new(&which),
                    );
                    let a = [oc, std::ffi::OsStr::new("--vault"), ov, std::ffi::OsStr::new("--agent"), oa, oib, ot, osid, ocwd, ow];
                    spawn_detached_args(&a);
                }
            } }
            emit_cursor(&which, &agent);
        }
        _ => {}
    }
    0
}

#[derive(Serialize, Deserialize)]
struct AgyScanState { ino: u64, offset: u64, latest_user_step: Option<i64>, latest_checkpoint_step: i64, rehydrated_checkpoint_step: i64, nocapture: bool, full_ino: u64, full_offset: u64 }
impl Default for AgyScanState { fn default() -> Self { Self { ino: 0, offset: 0, latest_user_step: None, latest_checkpoint_step: -1, rehydrated_checkpoint_step: -1, nocapture: false, full_ino: 0, full_offset: 0 } } }

fn agy_scan_state_file(conv_id: &str) -> PathBuf {
    let base = env::var("AGY_HOOK_STATE_DIR").ok().filter(|s| !s.trim().is_empty()).map(|s| expand_tilde(&s))
        .or_else(|| env::var("LMEMORY_STATE_DIR").ok().filter(|s| !s.trim().is_empty()).map(|s| expand_tilde(&s)))
        .unwrap_or_else(|| env::var("XDG_STATE_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home_dir().join(".local/state")).join("lmemory"));
    base.join(format!("scan-{}.json", &sha256_hex((if conv_id.is_empty() { "default" } else { conv_id }).as_bytes())[..16]))
}

fn agy_scan_transcript(tpath: &Path, conv_id: &str) -> (AgyScanState, bool) {
    let Some((ino, size)) = file_inode_and_size(tpath) else { return (AgyScanState::default(), false); };
    let sf = (!conv_id.is_empty()).then(|| agy_scan_state_file(conv_id));
    let mut cur: AgyScanState = sf.as_ref().and_then(|p| fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let mut changed = false;
    if cur.ino != ino || size < cur.offset {
        cur = AgyScanState { ino, rehydrated_checkpoint_step: if cur.ino == 0 { cur.rehydrated_checkpoint_step } else { -1 }, ..Default::default() };
        changed = true;
    }
    let mut saw_trunc = false;
    if size > cur.offset {
        if let Ok(fh) = fs::File::open(tpath).and_then(|mut f| f.seek(SeekFrom::Start(cur.offset)).map(|_| f)) {
            let (mut rdr, mut pos, mut buf) = (BufReader::new(fh), cur.offset, Vec::new());
            while rdr.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0 && buf.ends_with(b"\n")) {
                pos += buf.len() as u64;
                let raw = String::from_utf8_lossy(&buf);
                if raw.contains("\"USER_INPUT\"") || raw.contains("\"CHECKPOINT\"") {
                    if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                        match d["type"].as_str().unwrap_or("") {
                            "CHECKPOINT" => { cur.latest_checkpoint_step = cur.latest_checkpoint_step.max(d["step_index"].as_i64().unwrap_or(cur.latest_checkpoint_step + 1)); }
                            "USER_INPUT" if matches!(d["source"].as_str(), Some("USER_EXPLICIT") | None) => {
                                if let Some(idx) = d["step_index"].as_i64() { cur.latest_user_step = Some(idx); }
                                if !cur.nocapture {
                                    if contains_no_capture(&unwrap_user_text(d["content"].as_str().unwrap_or(""))) { cur.nocapture = true; }
                                    else if d["truncated_fields"].as_array().is_some_and(|a| a.iter().any(|v| v.as_str() == Some("content"))) { saw_trunc = true; }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                buf.clear();
            }
            if pos > cur.offset { cur.offset = pos; changed = true; }
        }
    }
    if saw_trunc && !cur.nocapture {
        let full = tpath.with_file_name("transcript_full.jsonl");
        if let Some((fino, fsize)) = file_inode_and_size(&full) {
            if cur.full_ino != fino || fsize < cur.full_offset { cur.full_ino = fino; cur.full_offset = 0; changed = true; }
            if fsize > cur.full_offset {
                if let Ok(fh) = fs::File::open(&full).and_then(|mut f| f.seek(SeekFrom::Start(cur.full_offset)).map(|_| f)) {
                    let (mut rdr, mut fpos, mut buf) = (BufReader::new(fh), cur.full_offset, Vec::new());
                    while rdr.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0 && buf.ends_with(b"\n")) {
                        fpos += buf.len() as u64;
                        let raw = String::from_utf8_lossy(&buf);
                        if raw.contains('#') && raw.contains("\"USER_INPUT\"") {
                            if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                                if d["type"].as_str() == Some("USER_INPUT") && matches!(d["source"].as_str(), Some("USER_EXPLICIT") | None) && contains_no_capture(&unwrap_user_text(d["content"].as_str().unwrap_or(""))) {
                                    cur.nocapture = true; break;
                                }
                            }
                        }
                        buf.clear();
                    }
                    if fpos > cur.full_offset { cur.full_offset = fpos; changed = true; }
                }
            }
        }
    }
    if changed { if let Some(ref p) = sf { if let Ok(js) = serde_json::to_string(&cur) { let _ = atomic_write(p, js.as_bytes()); } } }
    let nc = sf.is_some() && cur.latest_checkpoint_step > cur.rehydrated_checkpoint_step;
    (cur, nc)
}

fn agy_import_lock_name(cid: &str, ts: &str) -> String {
    let key = if !cid.trim().is_empty() { cid.trim() } else { ts.trim() };
    format!("agy-import-{}", &sha256_hex(key.as_bytes())[..16])
}

#[derive(Serialize, Deserialize, Default)]
struct ReflectThrottleState {
    last_reflect_epoch: i64,
    last_reflect_turns: usize,
    #[serde(default)]
    last_reflect_actions: usize,
}

fn agy_reflect_state_file(cid: &str, tf: &Path) -> PathBuf {
    let key = if !cid.trim().is_empty() { cid.trim().to_string() } else { tf.to_string_lossy().into_owned() };
    agy_scan_state_file(cid).with_file_name(format!("agy-reflect-{}.json", &sha256_hex(key.as_bytes())[..16]))
}

fn should_reflect_from_asks(sf: &Path, asks: &[String], action_count: usize) -> (bool, usize, usize) {
    let total = asks.len();
    if total == 0 { return (false, 0, action_count); }
    let st: ReflectThrottleState = fs::read_to_string(sf).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if total <= st.last_reflect_turns && action_count <= st.last_reflect_actions { return (false, total, action_count); }
    if total > st.last_reflect_turns && asks[st.last_reflect_turns..].iter().any(|a| crate::extract::detect_correction_cue(a).is_some()) {
        return (true, total, action_count);
    }
    let now = chrono::Utc::now().timestamp();
    let elapsed = now - st.last_reflect_epoch;
    let min_turns: usize = env::var("LMEMORY_AGY_STOP_MIN_TURNS").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4);
    let cooldown: i64 = env::var("LMEMORY_AGY_STOP_COOLDOWN_SECS").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(300);
    if total.saturating_sub(st.last_reflect_turns) >= min_turns && elapsed >= cooldown {
        return (true, total, action_count);
    }
    let min_actions: usize = env::var("LMEMORY_REFLECT_MIN_ACTIONS").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(5);
    let action_cooldown: i64 = env::var("LMEMORY_REFLECT_ACTION_COOLDOWN_SECS").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(60);
    let due_actions = action_count.saturating_sub(st.last_reflect_actions) >= min_actions
        && (st.last_reflect_epoch == 0 || elapsed >= action_cooldown);
    (due_actions, total, action_count)
}

fn record_reflect_state(sf: &Path, turn_count: usize, action_count: usize) {
    let st = ReflectThrottleState {
        last_reflect_epoch: chrono::Utc::now().timestamp(),
        last_reflect_turns: turn_count,
        last_reflect_actions: action_count,
    };
    if let Ok(js) = serde_json::to_string(&st) { let _ = atomic_write(sf, js.as_bytes()); }
}

fn should_reflect_on_agy_stop(cid: &str, tf: &Path) -> (bool, usize, usize) {
    let Some((asks, actions)) = import::inspect_session_for_throttle(tf, Some("antigravity")) else { return (false, 0, 0); };
    should_reflect_from_asks(&agy_reflect_state_file(cid, tf), &asks, actions)
}

fn record_agy_reflect_state(cid: &str, tf: &Path, turn_count: usize, action_count: usize) {
    record_reflect_state(&agy_reflect_state_file(cid, tf), turn_count, action_count);
}

pub fn cli_agy_hook(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut sub, mut vault_ov, mut rest, mut i) = (String::new(), vault_opt.map(Path::to_path_buf), Vec::new(), 0);
    while i < args.len() {
        if args[i] == "--vault" && i + 1 < args.len() { vault_ov = Some(expand_tilde(&args[i + 1])); i += 2; }
        else if sub.is_empty() && !args[i].starts_with('-') { sub = args[i].clone(); i += 1; }
        else { rest.push(args[i].clone()); i += 1; }
    }
    if sub == "import-bg" {
        if rest.is_empty() || in_distill_env() || import::capture_disabled_by_env() || !consented() { return 0; }
        let (tp, cid, cwd, trigger) = (
            expand_tilde(&rest[0]),
            rest.get(1).map(String::as_str).unwrap_or(""),
            rest.get(2).map(String::as_str).unwrap_or(""),
            rest.get(3).map(String::as_str).unwrap_or("end"),
        );
        if import::is_eval_or_temp_cwd(cwd) { return 0; }
        let Ok(Some(_bg_guard)) = try_acquire_named_lock(&agy_import_lock_name(cid, &rest[0])) else { return 0; };
        let cand = tp.with_file_name("transcript_full.jsonl");
        let ftp = if cand.is_file() { cand } else { tp };
        if ftp.is_file() {
            if let Some(v) = vault_ov.or_else(|| vault_path(None)).filter(|p| p.is_dir()) {
                let (cid_o, cwd_o) = ((!cid.is_empty()).then_some(cid), (!cwd.is_empty()).then_some(cwd));
                if trigger == "stop" {
                    let (do_reflect, turn_count, action_count) = should_reflect_on_agy_stop(cid, &ftp);
                    if do_reflect {
                        if let Ok((_, _, _, dist_fail)) = import::import_single_file_reflect(&v, &ftp, Some("antigravity"), cid_o, cwd_o) {
                            if !dist_fail {
                                record_agy_reflect_state(cid, &ftp, turn_count, action_count);
                            }
                        }
                    } else {
                        let _ = import::import_single_file_local(&v, &ftp, Some("antigravity"), cid_o, cwd_o);
                    }
                } else if let Ok((_, _, _, dist_fail)) = import::import_single_file_reflect(&v, &ftp, Some("antigravity"), cid_o, cwd_o) {
                    if !dist_fail {
                        if let Some((asks, actions)) = import::inspect_session_for_throttle(&ftp, Some("antigravity")) {
                            record_agy_reflect_state(cid, &ftp, asks.len(), actions);
                        }
                    }
                }
            }
        }
        return 0;
    }
    let mut raw_in = String::new(); let _ = io::stdin().read_to_string(&mut raw_in);
    let pl: Value = serde_json::from_str(&raw_in).unwrap_or_else(|_| json!({}));
    let res_v = vault_ov.or_else(|| vault_path(None));
    let (ts, cid) = (pl["transcriptPath"].as_str().unwrap_or(""), pl["conversationId"].as_str().unwrap_or(""));
    let cwd = pl["cwd"].as_str().filter(|s| !s.trim().is_empty()).map(|s| s.trim().into())
        .or_else(|| pl["workspace"].as_str().filter(|s| !s.trim().is_empty()).map(|s| s.trim().into()))
        .or_else(|| (!ts.is_empty()).then(|| import::agy_recorded_workspace(Path::new(ts), cid)).flatten()).unwrap_or_default();
    let is_eval_cwd = import::is_eval_or_temp_cwd(&cwd) || (!ts.is_empty() && import::agy_recorded_workspace(Path::new(ts), cid).as_deref().is_some_and(import::is_eval_or_temp_cwd));
    let mark_rehyd = |step: i64| if !cid.is_empty() {
        let sf = agy_scan_state_file(cid); let mut c: AgyScanState = fs::read_to_string(&sf).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        c.rehydrated_checkpoint_step = c.rehydrated_checkpoint_step.max(step); if let Ok(js) = serde_json::to_string(&c) { let _ = atomic_write(&sf, js.as_bytes()); }
    };
    match sub.as_str() {
        "start" => {
            if in_distill_env() { println!("{{}}"); return 0; }
            if !cid.is_empty() && !ts.is_empty() && Path::new(ts).is_file() { let (sc, _) = agy_scan_transcript(Path::new(ts), cid); if sc.latest_checkpoint_step >= 0 { mark_rehyd(sc.latest_checkpoint_step); } }
            let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
            let text = if mode != "0" { res_v.filter(|p| p.is_dir()).map(|v| start_text(&v, &cwd, &mode)).unwrap_or_default() } else { String::new() };
            if text.is_empty() { println!("{{}}"); } else { println!("{}", json!({"injectSteps": [{"systemMessage": {"systemMessage": text}}]})); }
        }
        "prompt" => {
            let raw_in_s = pl["lastUserInput"].as_str().unwrap_or("");
            if raw_in_s.trim().is_empty() || is_machine_noise(raw_in_s) || in_distill_env() { println!("{{}}"); return 0; }
            let sc_opt = (!ts.is_empty() && Path::new(ts).is_file()).then(|| agy_scan_transcript(Path::new(ts), cid));
            let (vdir, mode, mut steps) = (res_v.filter(|p| p.is_dir()), env::var("LMEMORY_INJECT").unwrap_or_default(), Vec::new());
            if let Some((ref sc, true)) = sc_opt {
                reset_session_recalled("antigravity", cid);
                if let Some(ref v) = vdir { if mode != "0" { let rt = start_text(v, &cwd, &mode); if !rt.is_empty() { steps.push(json!({"systemMessage": {"systemMessage": rt}})); } } }
                mark_rehyd(sc.latest_checkpoint_step);
            }
            let skey = sc_opt.as_ref().and_then(|(s, _)| s.latest_user_step).map(|n| format!("step:{n}"));
            let unwr = unwrap_user_text(raw_in_s);
            let dig = sha256_hex((if unwr.is_empty() { raw_in_s } else { &unwr }).as_bytes())[..16].to_string();
            let om = AGY_META_OUTER_RE.find_iter(raw_in_s).map(|m| m.as_str().trim()).collect::<Vec<_>>().join("\n");
            let mdig = (!om.is_empty()).then(|| sha256_hex(om.as_bytes())[..16].to_string());
            let ikey = pl["initialNumSteps"].as_i64().map(|n| format!("init:{n}:{dig}"));
            let fkey = skey.clone().or_else(|| ikey.clone()).unwrap_or_else(|| format!("raw:{dig}"));
            let st_f = agy_scan_state_file(cid).with_file_name(format!("turn-{}.json", &sha256_hex((if cid.is_empty() { "default" } else { cid }).as_bytes())[..16]));
            let is_dup = fs::read_to_string(&st_f).ok().and_then(|r| serde_json::from_str::<Value>(&r).ok()).is_some_and(|prev| {
                ikey.as_deref().is_some_and(|k| prev["initKey"].as_str() == Some(k)) || skey.as_deref().is_some_and(|k| prev["stepKey"].as_str() == Some(k))
                    || mdig.as_deref().is_some_and(|m| prev["metaDigest"].as_str() == Some(m) && prev["digest"].as_str() == Some(dig.as_str())) || prev["fallbackKey"].as_str() == Some(fkey.as_str())
            });
            if !is_dup {
                let _ = atomic_write(&st_f, json!({"stepKey": skey, "initKey": ikey, "digest": dig, "metaDigest": mdig, "fallbackKey": fkey}).to_string().as_bytes());
                let text = own_words(&human_words(&unwr));
                if let Some(ref v) = vdir.filter(|_| !text.trim().is_empty()) {
                    let quiet = session_nocapture("antigravity", cid, contains_no_capture(&unwr) || sc_opt.as_ref().is_some_and(|(s, _)| s.nocapture));
                    if !import::capture_disabled_by_env() && !is_eval_cwd && !import::is_eval_prompt_text(&unwr) { append_correction_candidate(v, "antigravity", cid, &cwd, &text, quiet); }
                    let inj = recollect_prompt_for_cwd(v, &text, "antigravity", cid, &cwd, quiet);
                    if !inj.is_empty() { steps.push(json!({"systemMessage": {"systemMessage": inj}})); }
                }
            }
            if steps.is_empty() { println!("{{}}"); } else { println!("{}", json!({"injectSteps": steps})); }
        }
        "stop" | "end" => {
            if !ts.is_empty() && Path::new(ts).is_file() && !in_distill_env() && !import::capture_disabled_by_env() && !is_eval_cwd && consented() {
                let mut bg_args: Vec<&std::ffi::OsStr> = vec![std::ffi::OsStr::new("agy-hook")];
                if let Some(ref v) = res_v {
                    bg_args.push(std::ffi::OsStr::new("--vault"));
                    bg_args.push(v.as_os_str());
                }
                bg_args.extend([std::ffi::OsStr::new("import-bg"), std::ffi::OsStr::new(ts), std::ffi::OsStr::new(cid), std::ffi::OsStr::new(&cwd), std::ffi::OsStr::new(&sub)]);
                let lock_name = agy_import_lock_name(cid, ts);
                if !matches!(try_acquire_named_lock(&lock_name), Ok(None)) {
                    spawn_detached_args(&bg_args);
                }
            }
            println!("{{}}");
        }
        _ => { println!("{{}}"); }
    }
    0
}

pub fn cli_exec_gate() -> i32 {
    let mut raw = String::new(); let _ = io::stdin().read_to_string(&mut raw);
    let pl: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    let cmd = pl.get("command").or_else(|| pl["tool_input"].get("command")).or_else(|| pl["tool_input"].get("CommandLine")).or_else(|| pl["tool_input"].get("cmd")).and_then(|v| v.as_str()).unwrap_or("");
    let tool = pl.get("tool_name").or_else(|| pl.get("toolName")).and_then(|v| v.as_str()).unwrap_or("");
    let inbox = env::var("LMEMORY_INBOX").ok().or_else(|| vault_path(None).map(|v| zones::path(&v, "00 收件箱").to_string_lossy().into_owned())).unwrap_or_default().replace('\\', "/");
    let mut parts = Vec::new();
    for src in [pl.get("tool_input"), Some(&pl)].into_iter().flatten() {
        for k in ["file_path", "target_file", "path", "TargetFile", "Path"] { if let Some(s) = src[k].as_str() { parts.push(s.replace('\\', "/")); } }
    }
    let clow = cmd.to_lowercase();
    let restart = (KILL_CMD_RE.is_match(&clow) && clow.contains("obsidian")) || (clow.contains("quit app") && clow.contains("obsidian")) || clow.contains("obsidian --reload");
    let mutating = ["Delete", "Write", "StrReplace", "EditNotebook", "edit_file", "write_file"].iter().any(|n| tool.contains(n));
    let hits_inbox = !inbox.is_empty() && (cmd.replace('\\', "/").contains(&inbox) || parts.join(" ").contains(&inbox));
    if restart || ((mutating || DESTRUCTIVE_CMD_RE.is_match(cmd)) && hits_inbox) {
        println!("{}", json!({"permission": "deny", "user_message": "Execution gate: do not move, edit, or delete Clippings originals; do not quit or reload Obsidian.", "agent_message": "Vault execution gate denied this action."}));
    } else { println!("{}", json!({"permission": "allow"})); }
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*UNCLOSED_ATTACHED_RE, &*SELF_CLOSING_TAG_RE, &*OPEN_TAG_RE, &*LOG_LINE_RE, &*KEYWORD_LINE_RE, &*SQL_LINE_RE, &*CODE_LINE_RE, &*SENTENCE_PUNCT_RE, &*CHANGED_NOTE_RE, &*WIKILINK_CAPTURE_RE, &*AGY_META_OUTER_RE, &*KILL_CMD_RE, &*DESTRUCTIVE_CMD_RE] { let _ = re.as_str(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_import_lock_name_prefers_cid_and_import_bg_skips_when_held() {
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        assert_eq!(agy_import_lock_name("conv-123", "/tmp/a.jsonl"), agy_import_lock_name("conv-123", "/tmp/b.jsonl"));
        assert_ne!(agy_import_lock_name("", "/tmp/a.jsonl"), agy_import_lock_name("", "/tmp/b.jsonl"));

        let tmp_dir = env::temp_dir().join(format!("lmemory-capture-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, logs) = (
            tmp_dir.join("state"),
            tmp_dir.join("cache"),
            tmp_dir.join("vault"),
            tmp_dir.join("11111111-2222-3333-4444-555555555556").join(".system_generated").join("logs"),
        );
        for d in [&state, &cache, &vault, &logs] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true}"#).unwrap();
        let tf = logs.join("transcript_full.jsonl");
        let rows = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:00:00Z","content":"如何固定 CPU Execution Provider"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"在 TextInitOptions 调用 with_auto_device(AutoDevicePolicy::PreferCPU)。"}),
        ];
        fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_SESSION_REFLECT", "local");
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "0");
        _env.set("LMEMORY_EMBED", "0");
        for k in ["LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN"] {
            _env.remove(k);
        }

        let cid = "conv-singleflight";
        let tf_str = tf.to_string_lossy().to_string();
        let lock_name = agy_import_lock_name(cid, &tf_str);
        let excerpt_dir = vault.join("05 时间日志").join("会话摘录");

        let guard = try_acquire_named_lock(&lock_name).unwrap().unwrap();
        let rc_locked = cli_agy_hook(
            Some(&vault),
            &["import-bg".into(), tf_str.clone(), cid.into(), "/work/demo".into()],
        );
        assert_eq!(rc_locked, 0);
        assert!(!excerpt_dir.exists() || fs::read_dir(&excerpt_dir).unwrap().count() == 0);
        drop(guard);

        let rc_unlocked = cli_agy_hook(
            Some(&vault),
            &["import-bg".into(), tf_str, cid.into(), "/work/demo".into()],
        );
        assert_eq!(rc_unlocked, 0);
        let written = fs::read_dir(&excerpt_dir).unwrap().count();
        assert_eq!(written, 1);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn agy_hook_stop_throttles_normal_turns_but_reflects_on_correction_and_end() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-capture-throttle-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(5)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, logs) = (
            tmp_dir.join("state"), tmp_dir.join("cache"), tmp_dir.join("vault"),
            tmp_dir.join("22222222-2222-3333-4444-555555555556/.system_generated/logs"),
        );
        for d in [&state, &cache, &vault.join("05 时间日志/会话摘录"), &logs] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok(mut req) = srv.recv() else { break; };
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let resp = serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string();
                let _ = req.respond(tiny_http::Response::from_string(resp).with_status_code(200)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let tf = logs.join("transcript_full.jsonl");
        let cid = "conv-throttle";
        let tf_str = tf.to_string_lossy().to_string();
        let write_agy = |rows: &[Value]| {
            fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        };

        // 1) Normal single turn -> stop syncs locally with 0 LLM calls
        write_agy(&[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:00:00Z","content":"查看一下这个配置项"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已经查完配置。"}),
        ]);
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str.clone(), cid.into(), "/work/demo".into(), "stop".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().count(), 1);

        // 2) Turn 2 has a correction cue -> stop reflects immediately (hits == 1)
        write_agy(&[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:00:00Z","content":"查看一下这个配置项"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已经查完配置。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:01:00Z","content":"改错了！不要修改默认端口配置"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已恢复。"}),
        ]);
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str.clone(), cid.into(), "/work/demo".into(), "stop".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 3) Turn 3 normal turn within cooldown -> stop syncs locally with 0 extra LLM calls
        write_agy(&[
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:00:00Z","content":"查看一下这个配置项"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已经查完配置。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:01:00Z","content":"改错了！不要修改默认端口配置"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已恢复。"}),
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:02:00Z","content":"继续检查下一个文件"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已完成。"}),
        ]);
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str.clone(), cid.into(), "/work/demo".into(), "stop".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 4) end trigger reflects immediately even on normal turn (hits == 2)
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str, cid.into(), "/work/demo".into(), "end".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn agy_hook_stop_does_not_advance_throttle_state_on_distill_failure() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-capture-fail-throttle-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(6)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, logs) = (
            tmp_dir.join("state"), tmp_dir.join("cache"), tmp_dir.join("vault"),
            tmp_dir.join("33333333-2222-3333-4444-555555555556/.system_generated/logs"),
        );
        for d in [&state, &cache, &vault.join("05 时间日志/会话摘录"), &logs] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            for idx in 0..2 {
                let Ok(mut req) = srv.recv() else { break; };
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let (code, body) = if idx == 0 {
                    (500u16, "upstream error".to_string())
                } else {
                    (200u16, serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string())
                };
                let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(code)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let tf = logs.join("transcript_full.jsonl");
        let cid = "conv-fail-throttle";
        let tf_str = tf.to_string_lossy().to_string();
        let rows = [
            serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-07T10:00:00Z","content":"改错了！不要跳过验证直接提交"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"已收到。"}),
        ];
        fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sf = agy_reflect_state_file(cid, &tf);
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str.clone(), cid.into(), "/work/demo".into(), "stop".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!sf.exists(), "throttle cursor must NOT advance when distill failed");

        // Retry same turn without adding new turns -> must retry reflection and then record state
        assert_eq!(cli_agy_hook(Some(&vault), &["import-bg".into(), tf_str, cid.into(), "/work/demo".into(), "stop".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let st_txt = fs::read_to_string(&sf).expect("throttle state should exist after successful retry");
        assert!(st_txt.contains("\"last_reflect_turns\":1"), "st_txt={st_txt}");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn codex_capture_turn_throttles_normal_turns_reflects_on_correction_or_min_turns_and_end() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-codex-throttle-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(7)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, sess_dir) = (
            tmp_dir.join("state"), tmp_dir.join("cache"), tmp_dir.join("vault"), tmp_dir.join("codex-sessions"),
        );
        for d in [&state, &cache, &vault.join("05 时间日志/会话摘录"), &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            for _ in 0..6 {
                let Ok(mut req) = srv.recv() else { break; };
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let resp = serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string();
                let _ = req.respond(tiny_http::Response::from_string(resp).with_status_code(200)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let sid = "01a2500d-1111-2222-3333-444444444444";
        let tf = sess_dir.join(format!("rollout-2026-12-07T18-00-00-{sid}.jsonl"));
        let tf_str = tf.to_string_lossy().to_string();
        let write_codex = |path: &Path, sess_id: &str, pairs: &[(&str, &str)]| {
            let mut rows = vec![serde_json::json!({
                "timestamp": "2026-12-07T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": sess_id, "cwd": "/work/demo"}
            })];
            for (idx, (ask, ans)) in pairs.iter().enumerate() {
                let ts_u = format!("2026-12-07T10:{idx:02}:00Z");
                let ts_a = format!("2026-12-07T10:{idx:02}:30Z");
                rows.push(serde_json::json!({"timestamp": ts_u, "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": ask}]}}));
                rows.push(serde_json::json!({"timestamp": ts_a, "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": ans}]}}));
            }
            fs::write(path, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        };

        // 1) Normal turn 1 -> local import only (0 LLM calls)
        write_codex(&tf, sid, &[("查看当前数据库配置", "已核对连接参数。")]);
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str.clone(), sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_dir(vault.join("05 时间日志/会话摘录")).unwrap().count(), 1);

        // 2) Turn 2 has a correction cue -> reflects immediately (1 LLM call) & advances cursor
        write_codex(&tf, sid, &[
            ("查看当前数据库配置", "已核对连接参数。"),
            ("改错了！不要修改全局配置，只改这一条只读连接", "已按要求只改当前只读连接。"),
        ]);
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str.clone(), sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let sf = capture_reflect_state_file("codex", sid, &tf);
        assert!(fs::read_to_string(&sf).unwrap().contains("\"last_reflect_turns\":2"));

        // 3) Turn 3 normal turn within cooldown -> local only (still 1 LLM call)
        write_codex(&tf, sid, &[
            ("查看当前数据库配置", "已核对连接参数。"),
            ("改错了！不要修改全局配置，只改这一条只读连接", "已按要求只改当前只读连接。"),
            ("再查一下最新写入行数", "共 531,523 条。"),
        ]);
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str.clone(), sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 4) end trigger reflects immediately even on normal turn (2 LLM calls)
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str, sid.into(), "/work/demo".into(), "end".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(fs::read_to_string(&sf).unwrap().contains("\"last_reflect_turns\":3"));

        // 5) Fresh normal session hits 4 turns -> turn 4 reflects automatically without correction cue (3 LLM calls)
        let sid2 = "01a2500d-5555-6666-7777-888888888888";
        let tf2 = sess_dir.join(format!("rollout-2026-12-07T18-10-00-{sid2}.jsonl"));
        let tf2_str = tf2.to_string_lossy().to_string();
        write_codex(&tf2, sid2, &[
            ("第一步检查日志", "已检查。"),
            ("第二步检查端口", "已检查。"),
            ("第三步检查配置", "已检查。"),
            ("第四步核对结果", "全部完成。"),
        ]);
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf2_str, sid2.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let sf2 = capture_reflect_state_file("codex", sid2, &tf2);
        assert!(fs::read_to_string(&sf2).unwrap().contains("\"last_reflect_turns\":4"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn codex_capture_turn_does_not_advance_throttle_state_on_distill_failure() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-codex-fail-throttle-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(8)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, sess_dir) = (
            tmp_dir.join("state"), tmp_dir.join("cache"), tmp_dir.join("vault"), tmp_dir.join("codex-sessions"),
        );
        for d in [&state, &cache, &vault.join("05 时间日志/会话摘录"), &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            for idx in 0..2 {
                let Ok(mut req) = srv.recv() else { break; };
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let (code, body) = if idx == 0 {
                    (500u16, "upstream error".to_string())
                } else {
                    (200u16, serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string())
                };
                let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(code)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let sid = "01a2500d-9999-8888-7777-666666666666";
        let tf = sess_dir.join(format!("rollout-2026-12-07T18-20-00-{sid}.jsonl"));
        let tf_str = tf.to_string_lossy().to_string();
        let rows = [
            serde_json::json!({"timestamp":"2026-12-07T10:00:00Z","type":"session_meta","payload":{"id":sid,"cwd":"/work/demo"}}),
            serde_json::json!({"timestamp":"2026-12-07T10:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"改错了！不要跳过验证直接提交"}]}}),
            serde_json::json!({"timestamp":"2026-12-07T10:00:10Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已收到。"}]}}),
        ];
        fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sf = capture_reflect_state_file("codex", sid, &tf);
        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str.clone(), sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!sf.exists(), "codex throttle cursor must NOT advance when distill failed");

        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str, sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let st_txt = fs::read_to_string(&sf).expect("codex throttle state should exist after successful retry");
        assert!(st_txt.contains("\"last_reflect_turns\":1"), "st_txt={st_txt}");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn codex_capture_end_waits_for_inflight_turn_lock_and_ignores_agy_state_dir() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-codex-end-lock-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(9)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, agy_state, cache, vault, sess_dir) = (
            tmp_dir.join("state"), tmp_dir.join("agy-state"), tmp_dir.join("cache"), tmp_dir.join("vault"), tmp_dir.join("codex-sessions"),
        );
        for d in [&state, &agy_state, &cache, &vault.join("05 时间日志/会话摘录"), &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            if let Ok(mut req) = srv.recv() {
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let resp = serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string();
                let _ = req.respond(tiny_http::Response::from_string(resp).with_status_code(200)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("AGY_HOOK_STATE_DIR", agy_state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let sid = "01a2500d-7777-8888-9999-000000000001";
        let tf = sess_dir.join(format!("rollout-2026-12-07T18-30-00-{sid}.jsonl"));
        let tf_str = tf.to_string_lossy().to_string();
        let rows = [
            serde_json::json!({"timestamp":"2026-12-07T10:00:00Z","type":"session_meta","payload":{"id":sid,"cwd":"/work/demo"}}),
            serde_json::json!({"timestamp":"2026-12-07T10:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"查一下日志"}]}}),
            serde_json::json!({"timestamp":"2026-12-07T10:00:10Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已查完。"}]}}),
        ];
        fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        let sf = capture_reflect_state_file("codex", sid, &tf);
        assert!(sf.starts_with(&state), "capture_reflect_state_file must stay under state_dir, got {sf:?}");

        // Hold lock briefly to simulate an in-flight `turn`, then release so `end` blocks and completes.
        let lock_name = capture_import_lock_name("codex", sid, &tf_str);
        let guard = acquire_named_lock(&lock_name).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(guard);
        });

        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str, sid.into(), "/work/demo".into(), "end".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(sf.is_file(), "state file should be written in LMEMORY_STATE_DIR after end completes");
        assert_eq!(fs::read_dir(&agy_state).unwrap().count(), 0, "AGY_HOOK_STATE_DIR must remain untouched");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn codex_capture_turn_reflects_single_turn_heavy_action_session() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let _env_guard = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let tmp_dir = env::temp_dir().join(format!("lmemory-codex-heavy-turn-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(12)));
        let _ = fs::remove_dir_all(&tmp_dir);
        let (state, cache, vault, sess_dir) = (
            tmp_dir.join("state"), tmp_dir.join("cache"), tmp_dir.join("vault"), tmp_dir.join("codex-sessions"),
        );
        for d in [&state, &cache, &vault.join("05 时间日志/会话摘录"), &sess_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(state.join("import.json"), r#"{"consent":true,"distill":true}"#).unwrap();
        let empty_keys = tmp_dir.join("empty.env");
        fs::write(&empty_keys, "").unwrap();

        let srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = srv.server_addr().to_ip().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            if let Ok(mut req) = srv.recv() {
                let mut _b = String::new();
                let _ = req.as_reader().read_to_string(&mut _b);
                hits_c.fetch_add(1, Ordering::SeqCst);
                let resp = serde_json::json!({"choices":[{"message":{"content": r#"{"items":[],"skill_actions":[]}"#}}]}).to_string();
                let _ = req.respond(tiny_http::Response::from_string(resp).with_status_code(200)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()));
            }
        });

        for &(k, _, _, _) in crate::llm::CHAT_SPECS { _env.remove(k); }
        for k in ["LMEMORY_LEARN_CLI", "LMEMORY_WRITER", "LMEMORY_IN_DISTILL", "LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN", "LMEMORY_SKILL_SYNC_DIRS"] { _env.remove(k); }
        for (k, v) in [
            ("LMEMORY_KEYS_ENV", empty_keys.to_string_lossy().into_owned()),
            ("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned()),
            ("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned()),
            ("LMEMORY_HOST_CLI", "0".into()),
            ("LMEMORY_KEYS", "1".into()),
            ("OPENAI_API_KEY", "test-key".into()),
            ("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1")),
            ("LMEMORY_LEARN_MODEL", "mock-reflect".into()),
            ("LMEMORY_EMBED", "0".into()),
            ("LMEMORY_SESSION_REFLECT", "auto".into()),
            ("LMEMORY_AUTO_SKILL_SYNC", "0".into()),
        ] {
            _env.set(k, v);
        }

        let sid = "01a24f86-aaaa-bbbb-cccc-111111111111";
        let tf = sess_dir.join(format!("rollout-2026-12-07T16-01-54-{sid}.jsonl"));
        let tf_str = tf.to_string_lossy().to_string();
        let mut rows = vec![
            serde_json::json!({"timestamp":"2026-12-07T08:01:54Z","type":"session_meta","payload":{"id":sid,"cwd":"/work/demo"}}),
            serde_json::json!({"timestamp":"2026-12-07T08:01:55Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"查一下微信后台推广状态"}]}}),
        ];
        for i in 1..=5 {
            rows.push(serde_json::json!({
                "timestamp":"2026-12-07T08:02:00Z",
                "type":"response_item",
                "payload":{"type":"custom_tool_call","name":"js","input": serde_json::json!({"title": format!("步骤{i} 点击菜单"), "code": "await app.click(1);"}).to_string()}
            }));
        }
        rows.push(serde_json::json!({"timestamp":"2026-12-07T08:03:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"已查完。"}]}}));
        fs::write(&tf, rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n") + "\n").unwrap();

        assert_eq!(cli_capture(Some(&vault), &["--agent".into(), "codex".into(), "import-bg".into(), tf_str, sid.into(), "/work/demo".into(), "turn".into()]), 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1, "1-turn session with >=5 actions must reflect on turn hook");
        let sf = capture_reflect_state_file("codex", sid, &tf);
        let st_txt = fs::read_to_string(&sf).unwrap();
        assert!(st_txt.contains("\"last_reflect_turns\":1") && st_txt.contains("\"last_reflect_actions\":5"), "st_txt={st_txt}");

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
