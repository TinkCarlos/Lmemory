use crate::canonical;
use crate::config::{
    atomic_write, env_flag_on, expand_tilde, home_dir, project_root, sha256_hex, state_dir,
    vault_path,
};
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

static CORRECTION_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(改成|改为|改回|改用|换成|换回|换用|以后都|以后一律|一律|锁死|不要再|别再|记住|纠正|纠错|搞错|说错|弄错|你错了|不对[，,。！!]|应该是|改错了?|写错了?|改坏了?|没跑测试|没有跑测试|没有执行测试|漏跑测试|忘了测试|建议不对|方案不对|理解错了?|判断错了?|from now on|instead of|that'?s wrong|that is wrong|don'?t ever|never again|stop doing|always use|you got it wrong|didn'?t run test|forgot to test)",
    )
    .unwrap()
});

static RHETORICAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(不是吗|对不对|是不是|难道不是|对吧|好不好|行不行|可不可以|能不能|isn'?t it|right\?)\s*[？?！!。]*\s*$",
    )
    .unwrap()
});

static QUESTION_TAIL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(吗|呢|么|[？?])\s*$").unwrap());

static UNCLOSED_ATTACHED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<(?:pasted_content|artifact-view-context|system-reminder|ide_[\w-]+)\b[^>]*>.*$")
        .unwrap()
});

static SELF_CLOSING_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"<[A-Za-z][\w-]*\b[^>]*/>").unwrap());

static OPEN_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"<([A-Za-z][\w-]*)\b[^>]*>").unwrap());

static LOG_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"^\s*(?:\[?\d{4}-\d{2}-\d{2}[T ]\d{1,2}:\d{2}|\[?\d{1,2}:\d{2}:\d{2}|Traceback \(most recent|File "[^"]+", line \d+|at [\w.$<>\[\]/]+[(:]|[\w.]*(?:Error|Exception|Warning)\b[:(]|(?:ERROR|WARN|WARNING|INFO|DEBUG|TRACE|FATAL|CRITICAL)\b|(?:\+\+\+|---|@@) |diff --git|index [0-9a-f]{7,}|[+-]\s+[A-Za-z_][\w.-]*:(?:\s|$)|<{7}|={7}|>{7}|[\w.-]+\s+\|\s|[$#%>] |>>> |\.\.\. |PS [A-Z]:\\|[A-Z]:\\|~?/[\w.-]+/[\w./-]+(?::\d+)?\s*$)"#,
    )
    .unwrap()
});

static KEYWORD_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^\s*(?:import|from|def|class|return|const|let|var|function|func|package|public|private|protected|static|async|await|if|elif|else|for|while|try|except|catch|finally|switch|case|resource|module|provider|variable)\b",
    )
    .unwrap()
});

static SQL_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?:SELECT|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|WITH)\s").unwrap());

static CODE_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"^\s*(?:[{}\[\]<]|"[\w.-]+"\s*:|[A-Za-z_][\w.-]*\s*(?:=|:=|=>|->)\s*\S|[a-z_][\w.-]*:\s*\S*\s*$|(?i:apiVersion|kind|metadata|spec):|(?:git|npm|pnpm|yarn|npx|pip3?|python3?|docker|kubectl|helm|curl|wget|terraform|psql|mysql|redis-cli|ssh|scp|brew|sudo|apt|cargo)\s+[-\w./~"'$]|(?:go|make|cd|ls|cat|grep|echo|export|node)\s+[-./~$])"#,
    )
    .unwrap()
});

static SENTENCE_PUNCT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:[.?!。？！]\s*$|,\s|，)").unwrap());

static CHANGED_NOTE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"⚠\s*(?:已改|changed)\s*[（(]([^）)]*)[）)]\s*[：:]\s*(.+)").unwrap());

static WIKILINK_CAPTURE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[\[([^\]|#]+)(?:#[^\]|]*)?(?:\|[^\]]*)?\]\]").unwrap());

static AGY_META_OUTER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?s)<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>",
    )
    .unwrap()
});

static KILL_CMD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:killall|pkill)\b").unwrap());
static DESTRUCTIVE_CMD_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:mv|rm|rmdir|unlink|rename|trash)\b").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecollectHit {
    pub rel: String,
    pub real: String,
    pub how: String,
    pub notes: Vec<(String, String)>,
    pub related: Vec<String>,
    pub route: String,
    pub word: String,
    pub sentence: String,
    #[serde(default)]
    pub provisional: bool,
}

#[derive(Debug, Clone)]
struct PhraseEntry {
    route: &'static str,
    norm_phrase: String,
    word: String,
    rel: String,
    anchor: String,
    learned: bool,
    provisional: bool,
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

fn trunc_chars(s: &str, max_chars: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let cut: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn in_distill_env() -> bool {
    let check = |k: &str| {
        env::var(k)
            .ok()
            .map(|v| !v.trim().is_empty() && v.trim() != "0")
            .unwrap_or(false)
    };
    check("LMEMORY_IN_DISTILL") || check("KROUTER_IN_DISTILL")
}

pub fn consented() -> bool {
    if import::capture_disabled_by_env() {
        return false;
    }
    let base = state_dir();
    for name in ["import.json", "import-claude-mem.json"] {
        if let Ok(raw) = fs::read_to_string(base.join(name)) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if v.get("consent").and_then(|b| b.as_bool()) == Some(true) {
                    return true;
                }
            }
        }
    }
    false
}

fn contains_no_capture(text: &str) -> bool {
    let low = text.to_lowercase();
    for pat in ["#不记", "#nocapture"] {
        let mut search_from = 0usize;
        while let Some(rel_idx) = low[search_from..].find(pat) {
            let after = search_from + rel_idx + pat.len();
            let next_ch = low[after..].chars().next();
            let attached_ident = next_ch
                .map(|c| c.is_ascii_alphanumeric() || c == '_')
                .unwrap_or(false);
            if !attached_ident {
                return true;
            }
            search_from = after;
        }
    }
    false
}

fn own_words(text: &str) -> String {
    let s1 = UNCLOSED_ATTACHED_RE.replace_all(text, " ");
    let s2 = SELF_CLOSING_TAG_RE.replace_all(&s1, " ");
    let mut cur = s2.into_owned();
    // Strip balanced <tag ...>...</tag> blocks attached by IDEs
    loop {
        let mut replaced = None;
        if let Some(m) = OPEN_TAG_RE.captures(&cur) {
            let full = m.get(0).unwrap();
            let tag = &m[1];
            let close_pat = format!("</{tag}>");
            if let Some(close_rel) = cur[full.end()..].find(&close_pat) {
                let end_idx = full.end() + close_rel + close_pat.len();
                let mut next_s = String::with_capacity(cur.len());
                next_s.push_str(&cur[..full.start()]);
                next_s.push(' ');
                next_s.push_str(&cur[end_idx..]);
                replaced = Some(next_s);
            }
        }
        match replaced {
            Some(ns) => cur = ns,
            None => break,
        }
    }
    cur.trim().to_string()
}

pub fn correction_cue(text: &str) -> Option<String> {
    for raw_sent in text.split_inclusive(&['。', '！', '!', '？', '?', '\n'][..]) {
        let s = raw_sent.trim();
        if s.is_empty() {
            continue;
        }
        for caps in CORRECTION_CUE_RE.captures_iter(s) {
            let m = caps.get(1).unwrap();
            if m.as_str() == "不要再" {
                let prev = s[..m.start()].chars().next_back();
                if prev == Some('要') {
                    continue;
                }
            }
            let trimmed_punct = s.trim_end_matches(&['。', '！', '!', ' '][..]);
            if !RHETORICAL_RE.is_match(s) && !QUESTION_TAIL_RE.is_match(trimmed_punct) {
                return Some(m.as_str().to_string());
            }
        }
    }
    None
}

fn norm_table_sha(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    sha256_hex(normalized.trim().as_bytes())
}

fn map_aliases_for_pairs(raw: &str, pairs: &[(String, String)], drop_cjk: bool) -> String {
    let mut sorted = pairs.to_vec();
    sorted.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    let swap = |rel: &str| -> String {
        let clean = rel.replace('\\', "/");
        for (src, dst) in &sorted {
            if clean == *src {
                return dst.clone();
            }
            if let Some(rest) = clean.strip_prefix(&format!("{src}/")) {
                return format!("{dst}/{rest}");
            }
        }
        clean
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() == 4 && !line.starts_with('#') {
            let aliases = parts[1]
                .split(';')
                .filter(|a| !a.is_empty() && (!drop_cjk || !has_cjk(a)))
                .collect::<Vec<_>>()
                .join(";");
            let mapped_rel = swap(parts[2]);
            out.push(format!("{}|{}|{}|{}", parts[0], aliases, mapped_rel, parts[3]));
        } else {
            out.push(line.to_string());
        }
    }
    format!("{}\n", out.join("\n"))
}

pub fn has_own_alias_table(vault: &Path) -> bool {
    let (mp, exists) = canonical::map_path_for(vault);
    if !exists {
        return false;
    }
    if env::var("LMEMORY_MAP")
        .ok()
        .map_or(false, |s| !s.trim().is_empty())
    {
        return true;
    }
    let Ok(mine_raw) = fs::read_to_string(&mp) else {
        return false;
    };
    let mine_sha = norm_table_sha(&mine_raw);
    if TEMPLATE_ZH_SHAS.contains(&mine_sha.as_str()) {
        return false;
    }
    if mine_sha == norm_table_sha(DEFAULT_CANONICAL_PSV) {
        return false;
    }
    let en_zt = zones::ZoneTable::parse(ZONES_EN_PSV);
    let en_mapped = map_aliases_for_pairs(DEFAULT_CANONICAL_PSV, &en_zt.pairs, true);
    if mine_sha == norm_table_sha(&en_mapped) {
        return false;
    }
    let v_zt = zones::ZoneTable::load(vault);
    let v_mapped = map_aliases_for_pairs(DEFAULT_CANONICAL_PSV, &v_zt.pairs, true);
    if mine_sha == norm_table_sha(&v_mapped) {
        return false;
    }
    true
}

pub fn standing_index_enabled() -> bool {
    if env::var("LMEMORY_INJECT").ok().as_deref() == Some("0") {
        return false;
    }
    env_flag_on("LMEMORY_RECALL_INDEX", true)
}

pub fn prompt_routes_enabled() -> bool {
    !active_prompt_routes().is_empty()
}

fn active_prompt_routes() -> Vec<&'static str> {
    if env::var("LMEMORY_INJECT").ok().as_deref() == Some("0") {
        return Vec::new();
    }
    let raw = env::var("LMEMORY_RECALL_PROMPT")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if matches!(raw.as_str(), "0" | "off" | "false" | "no") {
        return Vec::new();
    }
    if raw.is_empty() || matches!(raw.as_str(), "1" | "on" | "true" | "yes") {
        return vec!["alias", "trigger", "recall"];
    }
    let wanted: HashSet<&str> = raw.split(',').map(str::trim).collect();
    ["alias", "trigger", "recall"]
        .into_iter()
        .filter(|r| wanted.contains(*r))
        .collect()
}

fn query_active_facts(vault: &Path, root: &str, strict_confirmed: bool) -> Vec<(String, String, bool)> {
    if root.is_empty() {
        return Vec::new();
    }
    let db_path = index::cache_path(vault);
    let Ok(mut con) = index::connect(&db_path) else {
        return Vec::new();
    };
    let _ = index::refresh(vault, &mut con, false);
    let cut = (Local::now().date_naive() - Duration::days(DAYS_WINDOW))
        .format("%Y-%m-%d")
        .to_string();

    let Ok(mut stmt) = con.prepare(
        "SELECT entity, value, old_value, rel
         FROM memory_facts
         WHERE project_root = ?1 AND status = 'active' AND fact_kind <> 'guardrail' AND (day = '' OR day >= ?2)
         ORDER BY CASE WHEN value LIKE '%→%' OR old_value <> '' THEN 0 ELSE 1 END ASC,
                  day DESC, hm DESC, fact_id DESC",
    ) else {
        return Vec::new();
    };

    let rows: Vec<(String, String, String, String)> = stmt
        .query_map(params![root, cut], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect();

    let mut page_confirmed_cache: HashMap<String, bool> = HashMap::new();
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for (ent, val, old_val, rel) in rows {
        let ent_s = ent.split_whitespace().collect::<Vec<_>>().join(" ");
        let val_s = val.split_whitespace().collect::<Vec<_>>().join(" ");
        if val_s.is_empty() {
            continue;
        }
        let is_corr = !old_val.trim().is_empty() || val_s.contains('→');
        let ok_conf = *page_confirmed_cache.entry(rel.clone()).or_insert_with(|| {
            if let Ok(txt) = fs::read_to_string(vault.join(&rel)) {
                let (meta, _) = split_frontmatter(&txt);
                let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_default();
                matches!(st.as_str(), "active" | "confirmed" | "adopted")
                    || meta
                        .get("confirmed")
                        .map(|s| s.eq_ignore_ascii_case("true"))
                        .unwrap_or(false)
            } else {
                false
            }
        });
        if strict_confirmed && !ok_conf && !is_corr {
            continue;
        }
        let formatted = if !old_val.trim().is_empty()
            && !ent_s.is_empty()
            && !matches!(ent_s.to_lowercase().as_str(), "general" | "rule")
            && !val_s.to_lowercase().contains(&ent_s.to_lowercase())
        {
            format!("{ent_s}：{val_s}")
        } else {
            val_s
        };
        let dedup_key = formatted
            .trim_end_matches(&[' ', '。', '.', '；', ';'][..])
            .to_lowercase();
        if seen.insert(dedup_key) {
            let canon_rel = zones::canon(vault, &rel);
            out.push((formatted, canon_rel, ok_conf));
            if out.len() >= MAX_LINES {
                break;
            }
        }
    }
    out
}

fn query_active_guardrails(
    vault: &Path,
    root: &str,
) -> Vec<(String, String, String, usize)> {
    let db_path = index::cache_path(vault);
    let Ok(mut con) = index::connect(&db_path) else {
        return Vec::new();
    };
    let _ = index::refresh(vault, &mut con, false);
    let repo_name = if root.is_empty() {
        String::new()
    } else {
        Path::new(root)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    };

    let Ok(mut stmt) = con.prepare(
        "SELECT scope, project_root, entity, value, rel, occurrences
         FROM memory_facts
         WHERE fact_kind = 'guardrail' AND status = 'active'
         ORDER BY CASE WHEN scope = 'project' THEN 0 ELSE 1 END ASC,
                  occurrences DESC, day DESC, fact_id DESC",
    ) else {
        return Vec::new();
    };

    let rows: Vec<(String, String, String, String, String, usize)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5).unwrap_or(1).max(1) as usize,
            ))
        })
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect();

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (scope, pr, ent, val, rel, occ) in rows {
        let val_s = val.split_whitespace().collect::<Vec<_>>().join(" ");
        if val_s.is_empty() {
            continue;
        }
        if scope == "project" {
            if root.is_empty() && repo_name.is_empty() {
                continue;
            }
            let root_ok = !root.is_empty() && !pr.is_empty() && pr.eq_ignore_ascii_case(root);
            let name_ok =
                !repo_name.is_empty() && !ent.is_empty() && ent.eq_ignore_ascii_case(&repo_name);
            if !root_ok && !name_ok {
                continue;
            }
        }
        let dedup_key = val_s
            .trim_end_matches(&[' ', '。', '.', '；', ';'][..])
            .to_lowercase();
        if seen.insert(dedup_key) {
            out.push((scope, val_s, zones::canon(vault, &rel), occ));
            if out.len() >= MAX_LINES {
                break;
            }
        }
    }
    out
}

fn compact_start_text(vault: &Path, root: &str, mode: &str) -> String {
    let strict = mode == "confirmed";
    let guardrails = query_active_guardrails(vault, root);
    let mut lines: Vec<String> = Vec::new();
    if consented() && !root.is_empty() {
        let facts = query_active_facts(vault, root, strict);
        for (ln, _rel, ok) in facts {
            let suffix = if strict && !ok {
                if has_cjk(&ln) {
                    "（待确认）"
                } else {
                    " (unconfirmed)"
                }
            } else {
                ""
            };
            lines.push(format!("{ln}{suffix}"));
        }
    }

    let v_en = zones::lang(vault) == "en";
    let short_tools_zh =
        "工具：lmemory_ask 查库（recall: none=没有），lmemory_correct 记纠错，lmemory_learn 记经验。";
    let short_tools_en = "Tools: lmemory_ask (recall: none=missing), lmemory_correct, lmemory_learn.";

    if !guardrails.is_empty() {
        let english = v_en
            || (!guardrails.iter().any(|(_, v, _, _)| has_cjk(v))
                && !lines.iter().any(|l| has_cjk(l)));
        let repo_name = Path::new(root)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("repo");
        let head = if english {
            format!("Lmemory Guardrails ({repo_name} + global, must follow):")
        } else {
            format!("Lmemory 防错规则（{repo_name} + 通用，必须遵守）：")
        };
        let tools = if english { short_tools_en } else { short_tools_zh };
        let max_budget = 900usize;
        let head_chars = head.chars().count();
        let tools_chars = tools.chars().count();
        let budget = max_budget.saturating_sub(head_chars + tools_chars + 2);
        let mut picked: Vec<String> = Vec::new();
        let mut used = 0usize;
        for (scope, val, _, _) in guardrails.iter().take(6) {
            let tag = match (english, scope.as_str()) {
                (true, "global") => "[global]",
                (true, _) => "[project]",
                (false, "global") => "[通用]",
                (false, _) => "[项目]",
            };
            let row = format!("- {tag} {}", redact(val));
            let rc = row.chars().count();
            let need = rc + usize::from(!picked.is_empty());
            if used + need <= budget {
                picked.push(row);
                used += need;
            } else if picked.is_empty() && budget >= 16 {
                picked.push(trunc_chars(&row, budget));
                used += budget;
                break;
            } else {
                break;
            }
        }
        for ln in lines.into_iter().take(2) {
            let row = format!("- {}", redact(&ln));
            let rc = row.chars().count();
            let need = rc + usize::from(!picked.is_empty());
            if used + need <= budget {
                picked.push(row);
                used += need;
            } else {
                break;
            }
        }
        let mut all = Vec::with_capacity(picked.len() + 2);
        all.push(head);
        all.extend(picked);
        all.push(tools.to_string());
        return all.join("\n");
    }

    if !lines.is_empty() {
        let english = v_en || !lines.iter().any(|l| has_cjk(l));
        let repo_name = Path::new(root)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("repo");
        let head = if english {
            format!("Lmemory ({repo_name}):")
        } else {
            format!("Lmemory（{repo_name}）：")
        };
        let tools = if english {
            short_tools_en
        } else {
            short_tools_zh
        };
        let head_chars = head.chars().count();
        let tools_chars = tools.chars().count();
        let budget = COMPACT_START_MAX.saturating_sub(head_chars + tools_chars + 2);

        let mut picked: Vec<String> = Vec::new();
        let mut used = 0usize;
        for ln in lines.into_iter().take(MAX_LINES) {
            let row = format!("- {}", redact(&ln));
            let row_chars = row.chars().count();
            let need = row_chars + usize::from(!picked.is_empty());
            if used + need <= budget {
                picked.push(row);
                used += need;
            } else if picked.is_empty() && budget >= 12 {
                picked.push(trunc_chars(&row, budget));
                break;
            } else {
                break;
            }
        }
        let mut all = Vec::with_capacity(picked.len() + 2);
        all.push(head);
        all.extend(picked);
        all.push(tools.to_string());
        let joined = all.join("\n");
        if joined.chars().count() <= COMPACT_START_MAX {
            return joined;
        }
        return joined.chars().take(COMPACT_START_MAX).collect();
    }

    if standing_index_enabled() && has_own_alias_table(vault) {
        return if v_en {
            short_tools_en.to_string()
        } else {
            short_tools_zh.to_string()
        };
    }
    String::new()
}

fn format_skills_digest(vault: &Path, max_chars: usize) -> String {
    if !crate::ops::experience_digest_on() || !env_flag_on("LMEMORY_SKILLS", true) {
        return String::new();
    }
    let items = crate::ops::skills_listing(vault);
    if items.is_empty() {
        return String::new();
    }
    let en = zones::lang(vault) == "en"
        || items
            .iter()
            .filter(|(_, name, _, when)| !has_cjk(name) && !has_cjk(when))
            .count()
            * 2
            > items.len();
    let head = if en {
        "Lmemory skills (procedures grown from experience cards; fetch full steps with `lmemory_skill` by id):"
    } else {
        "Lmemory 技能（从经验卡长出来的做法；需要时用 `lmemory_skill` 按编号读取完整步骤）："
    };
    let mut lines = vec![head.to_string()];
    let mut used = head.chars().count();
    for (id, name, status, use_when) in items {
        let draft_mark = if status == "draft" {
            if en {
                " (draft)"
            } else {
                "（草稿）"
            }
        } else {
            ""
        };
        let row = if en {
            if use_when.is_empty() {
                format!("- [{id}] {name}{draft_mark}")
            } else {
                format!("- [{id}] {name}{draft_mark}: {use_when}")
            }
        } else if use_when.is_empty() {
            format!("- 〔{id}〕{name}{draft_mark}")
        } else {
            format!("- 〔{id}〕{name}{draft_mark}：{use_when}")
        };
        let r = redact(&row);
        let c = r.chars().count() + 1;
        if used + c > max_chars {
            break;
        }
        used += c;
        lines.push(r);
    }
    if lines.len() <= 1 {
        String::new()
    } else {
        lines.join("\n")
    }
}

fn build_standing_index(vault: &Path, room_chars: usize) -> String {
    if !standing_index_enabled() || room_chars < INDEX_MIN_CHARS || !has_own_alias_table(vault) {
        return String::new();
    }
    let cap = room_chars.min(INDEX_MAX_CHARS);
    let today = Local::now().format("%Y-%m-%d").to_string();
    let rows = canonical::load_rows(vault);
    if rows.is_empty() {
        return String::new();
    }
    let mut by_rel: BTreeMap<String, (Vec<String>, String)> = BTreeMap::new();
    for r in rows {
        let Some((cur_rel, _)) = resolve_current_live_page(vault, &r.rel, &today) else {
            continue;
        };
        let entry = by_rel
            .entry(cur_rel.clone())
            .or_insert_with(|| (Vec::new(), String::new()));
        for a in r.aliases {
            if !entry.0.contains(&a) {
                entry.0.push(a);
            }
        }
        if cur_rel == r.rel && entry.1.is_empty() {
            entry.1 = r.anchor;
        }
    }
    if by_rel.is_empty() {
        return String::new();
    }
    let en = zones::lang(vault) == "en";
    let head = if en {
        "Lmemory standing index (things the user's vault has settled; each line: name / other names: what was decided [page]; not something the user said):"
    } else {
        "Lmemory 下意识索引（用户记忆库里定过的事，每行：名字／别的叫法：定了什么〔页〕；不是用户说的话）："
    };
    let tail = if en {
        format!(
            "How to use: when the user's message touches anything listed above, fetch that page before answering with lmemory_ask, or read {}/[page], and cite it.",
            vault.display()
        )
    } else {
        format!(
            "用法：用户的话提到上面任何一件事，哪怕换了说法，回答前先调用 lmemory_ask 取那一页（或直接读 {}/〔页〕），并在回答里注明出处页。",
            vault.display()
        )
    };
    let fixed_chars = head.chars().count() + tail.chars().count() + 4;
    if fixed_chars >= cap {
        return String::new();
    }
    let mut budget = cap - fixed_chars;
    let mut items = Vec::new();
    for (rel, (names, anchor)) in by_rel.into_iter().take(60) {
        let Ok(raw) = fs::read_to_string(vault.join(&rel)) else {
            continue;
        };
        let (meta, body) = split_frontmatter(&raw);
        let canon_rel = zones::canon(vault, &rel);
        let how_raw = meta
            .get("how")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| if !anchor.is_empty() { Some(anchor) } else { None })
            .unwrap_or_else(|| crate::markdown::extract_how(&canon_rel, &meta, body, zones::lang(vault)));
        let cjk = has_cjk(&how_raw) || names.first().map_or(false, |n| has_cjk(n));
        let how_short = trunc_chars(&how_raw, if cjk { 26 } else { 48 });
        let label = if cjk {
            names.iter().take(2).cloned().collect::<Vec<_>>().join("／")
        } else {
            names.iter().take(2).cloned().collect::<Vec<_>>().join(" / ")
        };
        let line = if cjk {
            redact(&format!("- {label}：{how_short}〔{rel}〕"))
        } else {
            redact(&format!("- {label}: {how_short} [{rel}]"))
        };
        let lc = line.chars().count() + 1;
        if lc > budget {
            break;
        }
        budget -= lc;
        items.push(line);
    }
    if items.is_empty() {
        return String::new();
    }
    let mut out = Vec::with_capacity(items.len() + 2);
    out.push(head.to_string());
    out.extend(items);
    out.push(tail);
    out.join("\n")
}

pub fn start_text(vault: &Path, cwd: &str, mode: &str) -> String {
    let eff_mode = if mode.is_empty() {
        env::var("LMEMORY_INJECT").unwrap_or_default()
    } else {
        mode.to_string()
    };
    if eff_mode == "0" || !vault.is_dir() {
        return String::new();
    }
    let eff_cwd = if cwd.trim().is_empty() {
        env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        cwd.to_string()
    };
    let root = project_root(&eff_cwd);

    if env::var("LMEMORY_FULL_START").ok().as_deref() != Some("1") {
        return compact_start_text(vault, &root, &eff_mode);
    }

    // Full legacy session-start output (`LMEMORY_FULL_START=1`)
    let strict = eff_mode == "confirmed";
    let guardrails = query_active_guardrails(vault, &root);
    let guardrails_part = if guardrails.is_empty() {
        String::new()
    } else {
        let cjk = guardrails.iter().any(|(_, v, _, _)| has_cjk(v));
        let mut glines = vec![if cjk {
            "Lmemory 防错规则（人工纠正沉淀，本项目 + 通用，必须遵守；无 30 天过期限制）：".to_string()
        } else {
            "Lmemory Guardrails (project-scoped + global lessons from user corrections; must follow):".to_string()
        }];
        for (scope, val, rel, occ) in guardrails {
            let tag = match (cjk, scope.as_str()) {
                (true, _) if scope == "global" => "[通用]",
                (true, _) => "[项目]",
                (false, _) if scope == "global" => "[global]",
                (false, _) => "[project]",
            };
            let occ_mark = if occ > 1 {
                format!(" x{occ}")
            } else {
                String::new()
            };
            glines.push(format!("- {tag}{occ_mark} {val} 〔{rel}〕"));
        }
        redact(&glines.join("\n")).chars().take(DECISIONS_MAX_CHARS).collect()
    };

    let decisions = if consented() && !root.is_empty() {
        let facts = query_active_facts(vault, &root, strict);
        if facts.is_empty() {
            String::new()
        } else {
            let repo_name = Path::new(&root)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("repo");
            let cjk = facts.iter().any(|(l, _, _)| has_cjk(l));
            let mut dlines = vec![if cjk {
                format!(
                    "Lmemory：这个仓库（{repo_name}）最近 {DAYS_WINDOW} 天在你的库里记下的决定（模型从会话里提炼，括号里是来源页）。「→」是改过主意的，以箭头后面为准："
                )
            } else {
                format!(
                    "Lmemory: decisions recorded in your vault for this repository ({repo_name}) in the last {DAYS_WINDOW} days, distilled from sessions by a model (source page in brackets). \"→\" marks a change of mind; the side after it holds:"
                )
            }];
            for (ln, rel, ok) in facts {
                let mark = if strict && !ok {
                    if cjk {
                        "（待确认）"
                    } else {
                        " (unconfirmed)"
                    }
                } else {
                    ""
                };
                dlines.push(format!("- {ln}{mark} 〔{rel}〕"));
            }
            let joined = redact(&dlines.join("\n"));
            joined.chars().take(DECISIONS_MAX_CHARS).collect()
        }
    } else {
        String::new()
    };

    let experience_part = if crate::ops::experience_digest_on() {
        crate::ops::experience_digest_text(vault, EXPERIENCE_MAX_CHARS)
    } else {
        String::new()
    };
    let skills_part = format_skills_digest(vault, SKILLS_MAX_CHARS);

    let en = zones::lang(vault) == "en"
        || experience_part.contains("How to use:")
        || skills_part.contains("Lmemory skills")
        || decisions.starts_with("Lmemory: decisions recorded");

    let tools_full = if en {
        "Lmemory tools (MCP server lmemory; look them up by name if your tool list does not show them): lmemory_ask for what was decided before; when the user changes a decision or says to do something differently from now on, call lmemory_correct in that same turn (also when lmemory_ask finds nothing about the old one: leave old out); when this session met an error or a wrong result and you found the cause and fixed it, call lmemory_learn before your final reply."
    } else {
        "Lmemory 工具（MCP 服务 lmemory，工具列表里没有就按名字查）：问以前定过什么用 lmemory_ask；用户改了一个决定、或说「以后改成……」时，当轮就调用 lmemory_correct（库里查不到旧决定也调用，不填 old）；这次会话遇到报错或错误结果、并找到原因修好了，最终回复前调用 lmemory_learn 记一条经验。"
    };
    let tools_write = if en {
        "Lmemory's two write tools (MCP server lmemory; look them up by name if your tool list does not show them): when the user changes a decision or says to do something differently from now on, call lmemory_correct in that same turn (also when a lookup finds nothing about the old one: leave old out); when this session met an error or a wrong result and you found the cause and fixed it, call lmemory_learn before your final reply."
    } else {
        "Lmemory 的两个写入工具（MCP 服务 lmemory，工具列表里没有就按名字查）：用户改了一个决定、或说「以后改成……」时，当轮就调用 lmemory_correct（库里查不到旧决定也调用，不填 old）；这次会话遇到报错或错误结果、并找到原因修好了，最终回复前调用 lmemory_learn 记一条经验。"
    };
    let none_line = if en {
        "A lookup that says recall: none means the vault does not know: say so instead of guessing."
    } else {
        "查库得到 recall: none，就是库里没有：直说，不要猜。"
    };

    let head_parts: Vec<String> = [guardrails_part, decisions, experience_part, skills_part]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    let head_used: usize = head_parts.iter().map(|s| s.chars().count() + 2).sum();
    let worst_tools = tools_full.chars().count().max(tools_write.chars().count())
        + none_line.chars().count()
        + 3;
    let room = START_MAX_CHARS.saturating_sub(head_used + worst_tools);
    let index_part = build_standing_index(vault, room);
    if head_parts.is_empty() && index_part.is_empty() {
        return String::new();
    }
    let chosen_tools = if index_part.is_empty() {
        format!("{tools_full} {none_line}")
    } else {
        format!("{tools_write} {none_line}")
    };
    let mut sections = head_parts;
    if !index_part.is_empty() {
        sections.push(index_part);
    }
    sections.push(chosen_tools);
    sections.join("\n\n")
}

// ---------- Prompt Recollection (`recollect_prompt` & `cli_recollect`) ----------

fn code_like_line(line: &str) -> bool {
    let s = line.trim_end();
    if s.trim().is_empty() {
        return false;
    }
    if s.starts_with("    ") || s.starts_with('\t') || LOG_LINE_RE.is_match(s) {
        return true;
    }
    let trimmed = s.trim_start();
    if (trimmed.starts_with('+') || trimmed.starts_with('-'))
        && !trimmed.starts_with("++")
        && !trimmed.starts_with("--")
        && trimmed.chars().nth(1).map_or(false, |c| !c.is_whitespace())
        && !has_cjk(trimmed)
    {
        return true;
    }
    if s.starts_with("  ") && !has_cjk(s) && !SENTENCE_PUNCT_RE.is_match(s) {
        return true;
    }
    let symbols = "{}[]()<>;=|\\$&*`^~";
    let sym_cnt = s.chars().filter(|c| symbols.contains(*c)).count();
    let words = s.split_whitespace().count();
    let cjk_cnt = s.chars().filter(|c| is_cjk(*c)).count();
    if cjk_cnt > 0 && cjk_cnt * 3 >= s.trim().chars().count() {
        return false;
    }
    if sym_cnt == 0 && words >= 5 && SENTENCE_PUNCT_RE.is_match(s) {
        return false;
    }
    if SQL_LINE_RE.is_match(s) || CODE_LINE_RE.is_match(s) {
        return true;
    }
    if KEYWORD_LINE_RE.is_match(s)
        && (s.ends_with(':')
            || s.ends_with('{')
            || s.ends_with(';')
            || s.contains('(')
            || s.contains('='))
    {
        return true;
    }
    cjk_cnt == 0 && sym_cnt >= 3 && sym_cnt * 12 >= s.len()
}

fn extract_prose(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_marker = "";
    let norm = text.replace("\r\n", "\n");
    for line in norm.lines() {
        let trimmed = line.trim_start();
        if !in_fence && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            in_fence = true;
            fence_marker = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            continue;
        }
        if in_fence {
            if trimmed.starts_with(fence_marker) {
                in_fence = false;
            }
            continue;
        }
        if !code_like_line(line) {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

fn squash_with_boundaries(text: &str) -> (String, Vec<usize>, HashSet<usize>) {
    let mut norm_chars: Vec<char> = Vec::new();
    let mut byte_offsets: Vec<usize> = Vec::new();
    let mut cuts: HashSet<usize> = HashSet::new();
    cuts.insert(0);
    let mut gap = false;
    for (b_idx, ch) in text.char_indices() {
        let is_part = matches!(ch, '的' | '了' | '吗' | '呢' | '吧' | '啊' | '呀');
        let is_sep = is_part
            || ch.is_whitespace()
            || (!is_cjk(ch) && !ch.is_alphanumeric());
        if is_sep {
            gap = true;
            continue;
        }
        if gap {
            cuts.insert(norm_chars.len());
            gap = false;
        }
        for lc in ch.to_lowercase() {
            norm_chars.push(lc);
            byte_offsets.push(b_idx);
        }
    }
    cuts.insert(norm_chars.len());
    for k in 1..norm_chars.len() {
        let prev_lat = norm_chars[k - 1].is_ascii_alphanumeric();
        let cur_lat = norm_chars[k].is_ascii_alphanumeric();
        if !(prev_lat && cur_lat) {
            cuts.insert(k);
        }
    }
    let s: String = norm_chars.into_iter().collect();
    (s, byte_offsets, cuts)
}

fn find_word_spans(
    phrase_norm: &str,
    haystack_norm: &str,
    cuts: &HashSet<usize>,
) -> Vec<(usize, usize)> {
    let p_chars = phrase_norm.chars().count();
    if p_chars == 0 {
        return Vec::new();
    }
    // Map byte positions in haystack_norm to char indices
    let mut byte_to_char = HashMap::new();
    for (ci, (bi, _)) in haystack_norm.char_indices().enumerate() {
        byte_to_char.insert(bi, ci);
    }
    byte_to_char.insert(haystack_norm.len(), haystack_norm.chars().count());

    let mut out = Vec::new();
    let mut from_byte = 0usize;
    while let Some(rel_b) = haystack_norm[from_byte..].find(phrase_norm) {
        let start_b = from_byte + rel_b;
        let end_b = start_b + phrase_norm.len();
        if let (Some(&sc), Some(&ec)) = (byte_to_char.get(&start_b), byte_to_char.get(&end_b)) {
            if cuts.contains(&sc) && cuts.contains(&ec) {
                out.push((sc, ec));
            }
        }
        from_byte = start_b + phrase_norm.chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn sentence_at_byte(text: &str, pos_byte: usize) -> String {
    let mut start = 0usize;
    let mut end = text.len();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (idx, &(bi, ch)) in chars.iter().enumerate() {
        let is_end = matches!(ch, '。' | '！' | '!' | '？' | '?' | '；' | ';' | '\n')
            || (ch == '.' && chars.get(idx + 1).map_or(false, |(_, nc)| nc.is_whitespace()));
        if is_end {
            let after = bi + ch.len_utf8();
            if after <= pos_byte {
                start = after;
            } else {
                end = after;
                break;
            }
        }
    }
    text[start..end.min(text.len())]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_vault_link(vault: &Path, target: &str, near_rel: &str, anywhere: bool) -> Option<String> {
    let raw = target.trim().trim_matches('"').trim_matches('\'');
    let inner: String = if let Some(caps) = WIKILINK_CAPTURE_RE.captures(raw) {
        caps[1].trim().to_string()
    } else {
        raw.trim_start_matches("[[").trim_end_matches("]]").trim().to_string()
    };
    if inner.is_empty() {
        return None;
    }
    let name = if inner.ends_with(".md") {
        inner.to_string()
    } else {
        format!("{inner}.md")
    };
    if !near_rel.is_empty() {
        if let Some(parent) = Path::new(near_rel).parent() {
            let cand = parent.join(&name).to_string_lossy().replace('\\', "/");
            let cand = cand.trim_start_matches('/').to_string();
            if !cand.is_empty() && vault.join(&cand).is_file() {
                return Some(cand);
            }
        }
    }
    if vault.join(&name).is_file() {
        return Some(name);
    }
    if !anywhere {
        return None;
    }
    let want_fname = Path::new(&name).file_name()?.to_string_lossy().to_string();
    for e in WalkDir::new(vault)
        .into_iter()
        .filter_entry(|d| d.depth() == 0 || !d.file_name().to_string_lossy().starts_with('.'))
        .flatten()
    {
        if e.file_type().is_file() && e.file_name().to_string_lossy() == want_fname {
            if let Ok(rp) = e.path().strip_prefix(vault) {
                return Some(rp.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    None
}

fn resolve_current_live_page(vault: &Path, start_rel: &str, today: &str) -> Option<(String, String)> {
    let mut rel = start_rel.to_string();
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..4 {
        let p = vault.join(&rel);
        if !p.is_file() || kb::is_kb_rel(vault, &rel) {
            return None;
        }
        let raw = fs::read_to_string(&p).ok()?;
        let (meta, _) = split_frontmatter(&raw);
        let canon_rel = zones::canon(vault, &rel);
        if in_force(&meta, today) {
            if is_secret_page(&canon_rel, &meta) {
                return None;
            }
            let older = seen.first().cloned().unwrap_or_default();
            return Some((rel, older));
        }
        let st = meta
            .get("status")
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        if !crate::markdown::DEAD_STATUSES.contains(&st.as_str()) {
            return None;
        }
        let sup_by = meta.get("superseded_by").cloned().unwrap_or_default();
        let nxt = resolve_vault_link(vault, &sup_by, &rel, true)?;
        if nxt == rel || seen.contains(&nxt) {
            return None;
        }
        seen.push(rel);
        rel = nxt;
    }
    None
}

fn compile_phrase_entries(vault: &Path) -> Vec<PhraseEntry> {
    let mut out = Vec::new();
    for row in canonical::load_rows(vault) {
        for alias in row.aliases {
            let (norm_a, _, _) = squash_with_boundaries(&alias);
            if !norm_a.is_empty() {
                out.push(PhraseEntry {
                    route: "alias",
                    norm_phrase: norm_a,
                    word: alias,
                    rel: row.rel.clone(),
                    anchor: row.anchor.clone(),
                    learned: false,
                    provisional: false,
                });
            }
        }
    }
    let sys_dir = zones::path(vault, "90 系统文件");
    if sys_dir.is_dir() {
        let mut trig_files: Vec<PathBuf> = WalkDir::new(sys_dir)
            .into_iter()
            .flatten()
            .filter(|e| {
                e.file_type().is_file() && {
                    let n = e.file_name().to_string_lossy();
                    n.starts_with("下意识触发词") && n.ends_with(".psv")
                }
            })
            .map(|e| e.path().to_path_buf())
            .collect();
        trig_files.sort();
        for tf in trig_files {
            let fname = tf.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
            let learned = fname.contains("自学习");
            let provisional = fname.contains("待验证");
            if let Ok(raw) = fs::read_to_string(&tf) {
                for line in raw.lines() {
                    let s = line.trim();
                    if s.is_empty() || s.starts_with('#') {
                        continue;
                    }
                    let Some((r_raw, words_raw)) = s.split_once('|') else {
                        continue;
                    };
                    if words_raw.contains('|') {
                        continue;
                    }
                    let real_rel = zones::real(vault, r_raw.trim());
                    let items: Vec<&str> = if learned {
                        vec![words_raw.trim()]
                    } else {
                        words_raw.split(';').map(str::trim).collect()
                    };
                    for w in items {
                        if w.is_empty() {
                            continue;
                        }
                        let (norm_w, _, _) = squash_with_boundaries(w);
                        if !norm_w.is_empty() && (!learned || norm_w.chars().count() >= 6) {
                            out.push(PhraseEntry {
                                route: "trigger",
                                norm_phrase: norm_w,
                                word: w.to_string(),
                                rel: real_rel.clone(),
                                anchor: String::new(),
                                learned,
                                provisional,
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

fn describe_recollected_page(
    vault: &Path,
    real_rel: &str,
    anchor: &str,
    older_rel: &str,
    today: &str,
    route: &str,
    word: &str,
    sentence: &str,
    provisional: bool,
) -> RecollectHit {
    let raw = fs::read_to_string(vault.join(real_rel)).unwrap_or_default();
    let (meta, body) = split_frontmatter(&raw);
    let canon_rel = zones::canon(vault, real_rel);
    let stem = Path::new(real_rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(real_rel);
    let how_src = meta
        .get("how")
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .or_else(|| {
            if !anchor.trim().is_empty() {
                Some(anchor.to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            let ex = crate::markdown::extract_how(&canon_rel, &meta, body, zones::lang(vault));
            if !ex.is_empty() {
                ex
            } else {
                meta.get("title").cloned().unwrap_or_else(|| stem.to_string())
            }
        });

    let mut notes = Vec::new();
    if let Some(last_chg) = CHANGED_NOTE_RE.captures_iter(body).last() {
        let when_part = last_chg[1].trim();
        let what_part = WIKILINK_CAPTURE_RE.replace_all(last_chg[2].trim(), "$1");
        notes.push(("changed".to_string(), format!("{when_part}: {}", what_part.trim())));
    }
    let old_target = if !older_rel.is_empty() {
        Some(older_rel.to_string())
    } else {
        meta.get("supersedes")
            .and_then(|sup| resolve_vault_link(vault, sup, real_rel, true))
    };
    if let Some(ref old_r) = old_target {
        notes.push(("older".to_string(), zones::canon(vault, old_r)));
    }

    let mut related = Vec::new();
    for caps in WIKILINK_CAPTURE_RE.captures_iter(body) {
        if let Some(r) = resolve_vault_link(vault, &caps[1], real_rel, false) {
            if r != real_rel && old_target.as_deref() != Some(r.as_str()) {
                if let Ok(ltxt) = fs::read_to_string(vault.join(&r)) {
                    let (lmeta, _) = split_frontmatter(&ltxt);
                    let lcanon = zones::canon(vault, &r);
                    if in_force(&lmeta, today) && !is_secret_page(&lcanon, &lmeta) {
                        let rstem = Path::new(&r)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&r)
                            .to_string();
                        if !related.contains(&rstem) {
                            related.push(rstem);
                        }
                    }
                }
            }
        }
        if related.len() >= 2 {
            break;
        }
    }

    RecollectHit {
        rel: canon_rel,
        real: real_rel.to_string(),
        how: trunc_chars(&redact(&how_src), HOW_MAX),
        notes,
        related,
        route: route.to_string(),
        word: word.to_string(),
        sentence: trunc_chars(&redact(sentence), SENTENCE_MAX),
        provisional,
    }
}

fn guardrail_allowed_for_ctx(
    vault: &Path,
    real_rel: &str,
    project_ctx: Option<&recall::RecallProjectCtx>,
) -> bool {
    let Some(ctx) = project_ctx else {
        return true;
    };
    let Ok(raw) = fs::read_to_string(vault.join(real_rel)) else {
        return true;
    };
    let (meta, _) = split_frontmatter(&raw);
    if meta.get("type").map(String::as_str) != Some("guardrail") {
        return true;
    }
    if meta.get("scope").map(|s| s.trim().to_lowercase()).as_deref() != Some("project") {
        return true;
    }
    let doc_proj = meta.get("project").map(String::as_str).unwrap_or("");
    let doc_root = meta.get("project_root").map(String::as_str).unwrap_or("");
    ctx.matches_doc(doc_proj, doc_root)
}

pub fn recollect_hits_with_routes(
    vault: &Path,
    text: &str,
    routes_filter: Option<&[&str]>,
) -> Vec<RecollectHit> {
    recollect_hits_with_project(vault, text, routes_filter, None)
}

pub fn recollect_hits_with_project(
    vault: &Path,
    text: &str,
    routes_filter: Option<&[&str]>,
    project_ctx: Option<&recall::RecallProjectCtx>,
) -> Vec<RecollectHit> {
    let default_routes = active_prompt_routes();
    let use_routes: &[&str] = match routes_filter {
        Some(r) => r,
        None => &default_routes,
    };
    if use_routes.is_empty() || !vault.is_dir() {
        return Vec::new();
    }
    let said = extract_prose(text);
    if said.is_empty() || said.chars().count() > PROSE_MAX {
        return Vec::new();
    }
    let (norm_s, byte_offsets, cuts) = squash_with_boundaries(&said);
    if norm_s.is_empty() {
        return Vec::new();
    }
    let s_chars = norm_s.chars().count();
    let today = Local::now().format("%Y-%m-%d").to_string();

    #[derive(Clone)]
    struct RawSpanMatch {
        entry: PhraseEntry,
        real_rel: String,
        older_rel: String,
        span: (usize, usize),
    }

    let mut live_matches: Vec<RawSpanMatch> = Vec::new();
    for entry in compile_phrase_entries(vault) {
        if !use_routes.contains(&entry.route) {
            continue;
        }
        let a_chars = entry.norm_phrase.chars().count();
        let carries =
            entry.norm_phrase == norm_s || a_chars >= 4 || a_chars * 2 >= s_chars;
        if !(entry.learned || carries) || !norm_s.contains(&entry.norm_phrase) {
            continue;
        }
        let spans = find_word_spans(&entry.norm_phrase, &norm_s, &cuts);
        if spans.is_empty() {
            continue;
        }
        let Some((cur_rel, older)) = resolve_current_live_page(vault, &entry.rel, &today) else {
            continue;
        };
        if !guardrail_allowed_for_ctx(vault, &cur_rel, project_ctx) {
            continue;
        }
        let mut adj_entry = entry.clone();
        if cur_rel != entry.rel {
            adj_entry.anchor.clear();
        }
        for sp in spans {
            live_matches.push(RawSpanMatch {
                entry: adj_entry.clone(),
                real_rel: cur_rel.clone(),
                older_rel: older.clone(),
                span: sp,
            });
        }
    }

    live_matches.sort_by(|a, b| {
        let len_a = a.span.1 - a.span.0;
        let len_b = b.span.1 - b.span.0;
        len_b
            .cmp(&len_a)
            .then_with(|| (a.entry.route != "alias").cmp(&(b.entry.route != "alias")))
            .then_with(|| (!a.older_rel.is_empty()).cmp(&(!b.older_rel.is_empty())))
    });

    let mut taken_spans: Vec<(usize, usize)> = Vec::new();
    let mut blocked_spans: HashSet<(usize, usize)> = HashSet::new();
    let mut chosen: Vec<RawSpanMatch> = Vec::new();
    let mut seen_pages: HashSet<String> = HashSet::new();

    for m in &live_matches {
        if blocked_spans.contains(&m.span) {
            continue;
        }
        let tie = live_matches.iter().any(|g| {
            g.span == m.span
                && g.real_rel != m.real_rel
                && (g.entry.route == m.entry.route || g.entry.route == "alias")
        });
        if tie {
            blocked_spans.insert(m.span);
            continue;
        }
        if taken_spans
            .iter()
            .any(|&(a, b)| a < m.span.1 && m.span.0 < b && (a, b) != m.span)
        {
            continue;
        }
        taken_spans.push(m.span);
        if seen_pages.insert(m.real_rel.clone()) {
            chosen.push(m.clone());
        }
    }

    chosen.sort_by(|a, b| {
        (a.entry.route != "alias")
            .cmp(&(b.entry.route != "alias"))
            .then_with(|| (b.span.1 - b.span.0).cmp(&(a.span.1 - a.span.0)))
            .then_with(|| a.span.0.cmp(&b.span.0))
    });

    // Gate check & high-margin non-log recall
    let db_path = index::cache_path(vault);
    let mut recall_res_opt: Option<recall::RecallResult> = None;
    let gate_on = env_flag_on("LMEMORY_RECALL_GATE", true);

    if (!chosen.is_empty() && gate_on) || use_routes.contains(&"recall") {
        if db_path.is_file() {
            if let Ok(mut con) = index::connect(&db_path) {
                recall_res_opt = Some(recall::recall_with_project(
                    vault,
                    &mut con,
                    &said,
                    "",
                    5,
                    0,
                    false,
                    true,
                    project_ctx,
                ));
            }
        }
    }

    if !chosen.is_empty() && gate_on {
        let pass = recall_res_opt.as_ref().map_or(false, |r| {
            r.confidence != "none" || r.strong >= GATE_STRONG
        });
        if !pass {
            chosen.clear();
            seen_pages.clear();
        }
    }

    let mut out = Vec::new();
    for m in chosen.into_iter().take(PER_PROMPT) {
        let pos_b = byte_offsets.get(m.span.0).copied().unwrap_or(0);
        let sent = sentence_at_byte(&said, pos_b);
        out.push(describe_recollected_page(
            vault,
            &m.real_rel,
            &m.entry.anchor,
            &m.older_rel,
            &today,
            m.entry.route,
            &m.entry.word,
            &sent,
            m.entry.provisional,
        ));
    }

    if use_routes.contains(&"recall") && out.len() < PER_PROMPT {
        if let Some(ref res) = recall_res_opt {
            let strict_blocked = crate::config::strict_mode(vault) && res.history_matches != Some(1);
            if !strict_blocked
                && !res.partial
                && matches!(res.confidence.as_str(), "medium" | "high")
                && res.margin >= RECALL_MARGIN
            {
                if let Some(top) = res.hits.first() {
                    if !matches!(top.tier.as_str(), "log" | "dead") {
                        let real_cand = zones::real(vault, &top.rel);
                        if let Some((cur_rel, older)) =
                            resolve_current_live_page(vault, &real_cand, &today)
                        {
                            if !seen_pages.contains(&cur_rel)
                                && guardrail_allowed_for_ctx(vault, &cur_rel, project_ctx)
                            {
                                let raw_t = fs::read_to_string(vault.join(&cur_rel)).unwrap_or_default();
                                let (fm, _) = split_frontmatter(&raw_t);
                                let dtype = fm.get("type").map(|s| s.to_lowercase()).unwrap_or_default();
                                let is_log_type = matches!(
                                    dtype.as_str(),
                                    "log"
                                        | "daily-log"
                                        | "session"
                                        | "session-excerpt"
                                        | "correction-candidates"
                                );
                                if !is_log_type {
                                    let older_eff = if !older.is_empty() {
                                        older
                                    } else {
                                        res.conflict
                                            .as_ref()
                                            .filter(|c| c.newer == top.rel)
                                            .map(|c| zones::real(vault, &c.older))
                                            .filter(|o| !o.is_empty() && o != &cur_rel)
                                            .unwrap_or_default()
                                    };
                                    let word_q = res
                                        .query_tokens
                                        .iter()
                                        .take(4)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join(" ");
                                    let sent = sentence_at_byte(&said, 0);
                                    out.push(describe_recollected_page(
                                        vault,
                                        &cur_rel,
                                        "",
                                        &older_eff,
                                        &today,
                                        "recall",
                                        &word_q,
                                        &sent,
                                        false,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Proactive guardrail matching for current project + global rules (highest anti-mistake priority)
    let prompt_toks: HashSet<String> = crate::tokenize::tokens(&said)
        .into_iter()
        .filter(|t| !crate::tokenize::EN_STOP.contains(t.as_str()) && !crate::tokenize::ZH_QUERY_STOP.contains(t.as_str()))
        .collect();
    if !prompt_toks.is_empty() {
        let mut g_cands: Vec<(usize, crate::ops::GuardrailRecord)> = Vec::new();
        for g in crate::ops::list_guardrails(vault, "", "") {
            if g.scope == "project" {
                let explicitly_named = !g.project.is_empty()
                    && said.to_lowercase().contains(&g.project.to_lowercase());
                match project_ctx {
                    Some(ctx) => {
                        if !ctx.matches_doc(&g.project, &g.project_root) && !explicitly_named {
                            continue;
                        }
                    }
                    None => {
                        if !explicitly_named {
                            continue;
                        }
                    }
                }
            }
            if seen_pages.contains(&g.rel) {
                continue;
            }
            let hay = format!("{} {} {}", g.when, g.wrong, g.rule);
            let h_toks: HashSet<String> = crate::tokenize::tokens(&hay)
                .into_iter()
                .filter(|t| !crate::tokenize::EN_STOP.contains(t.as_str()) && !crate::tokenize::ZH_QUERY_STOP.contains(t.as_str()))
                .collect();
            let hits: Vec<&String> = prompt_toks.intersection(&h_toks).collect();
            let strong = hits
                .iter()
                .filter(|t| {
                    (!crate::tokenize::is_cjk_bigram(t) && t.len() >= 4)
                        || !crate::tokenize::LEXICON_GENERIC_ZH.contains(t.as_str())
                })
                .count();
            if hits.len() >= 2 && strong >= 1 {
                g_cands.push((hits.len() * 10 + strong * 5 + g.occurrences, g));
            }
        }
        g_cands.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, g) in g_cands.into_iter().take(2) {
            if out.len() >= PER_PROMPT + 1 {
                break;
            }
            let scope_tag = if g.scope == "global" { "[通用]" } else { "[项目]" };
            let sent = sentence_at_byte(&said, 0);
            let mut hit = describe_recollected_page(
                vault,
                &g.rel,
                "",
                "",
                &today,
                "guardrail",
                &format!("防错规则{scope_tag}"),
                &sent,
                false,
            );
            hit.how = trunc_chars(&redact(&format!("{scope_tag} {}", g.rule)), HOW_MAX);
            seen_pages.insert(g.rel.clone());
            out.insert(0, hit);
        }
    }

    out
}

pub fn recollect_hits_readonly(vault: &Path, text: &str) -> Vec<RecollectHit> {
    recollect_hits_with_routes(vault, text, None)
}

fn safe_session_key(agent: &str, session_id: &str) -> String {
    let raw = format!("{agent}-{session_id}");
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect()
}

fn hit_content_hash12(h: &RecollectHit) -> String {
    let mut sha = Sha1::new();
    let payload = serde_json::to_string(&(&h.how, &h.notes)).unwrap_or_default();
    sha.update(payload.as_bytes());
    hex::encode(sha.finalize())[..12].to_string()
}

#[derive(Serialize, Deserialize, Default)]
struct SessionRecalledState {
    #[serde(default)]
    given: BTreeMap<String, String>,
    #[serde(default)]
    n: usize,
}

fn filter_and_record_session_hits(
    hits: Vec<RecollectHit>,
    agent: &str,
    session_id: &str,
) -> Vec<RecollectHit> {
    if hits.is_empty() || session_id.is_empty() {
        return hits;
    }
    let folder = state_dir().join("recalled");
    let sf = folder.join(format!("{}.json", safe_session_key(agent, session_id)));
    let mut st: SessionRecalledState = fs::read_to_string(&sf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut out = Vec::new();
    for h in hits {
        let kh = hit_content_hash12(&h);
        if st.given.get(&h.rel) == Some(&kh) || st.n >= PER_SESSION {
            continue;
        }
        st.given.insert(h.rel.clone(), kh);
        st.n += 1;
        out.push(h);
    }
    if !out.is_empty() {
        if let Ok(js) = serde_json::to_string(&st) {
            let _ = atomic_write(&sf, js.as_bytes());
        }
    }
    out
}

fn reset_session_recalled(agent: &str, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let sf = state_dir()
        .join("recalled")
        .join(format!("{}.json", safe_session_key(agent, session_id)));
    if sf.exists() {
        let _ = atomic_write(&sf, br#"{"given":{},"n":0}"#);
    }
}

fn session_nocapture(agent: &str, session_id: &str, now_has: bool) -> bool {
    if session_id.is_empty() {
        return now_has;
    }
    let f = state_dir()
        .join("recalled")
        .join(format!("{}.last.nocapture", safe_session_key(agent, session_id)));
    if now_has {
        if let Some(p) = f.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = OpenOptions::new().create(true).write(true).open(&f);
        return true;
    }
    f.exists()
}

fn log_recalled_hits(hits: &[RecollectHit], agent: &str, session_id: &str, quiet: bool) {
    if hits.is_empty() || import::capture_disabled_by_env() {
        return;
    }
    let dir = state_dir();
    let _ = fs::create_dir_all(&dir);
    let log_p = dir.join("recalled.jsonl");
    let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let sid_short: String = session_id.chars().take(8).collect();
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(log_p) {
        for h in hits {
            let mut obj = json!({
                "ts": ts,
                "agent": agent,
                "session": sid_short,
                "route": h.route,
                "word": h.word,
                "sentence": if quiet { "" } else { h.sentence.as_str() },
                "page": h.rel,
            });
            if !h.notes.is_empty() {
                let notes_arr: Vec<Vec<String>> = h
                    .notes
                    .iter()
                    .map(|(k, v)| vec![k.clone(), v.clone()])
                    .collect();
                obj["notes"] = json!(notes_arr);
            }
            let _ = writeln!(fh, "{obj}");
        }
    }
}

pub fn render_recollected_hits(hits: &[RecollectHit]) -> String {
    if hits.is_empty() {
        return String::new();
    }
    let zh = hits.iter().any(|h| has_cjk(&h.how) || has_cjk(&h.word));
    let mut lines = Vec::new();
    lines.push(if zh {
        "Lmemory 记忆提示（从用户的记忆库里想起的，不是用户这句话里说的；和这句话无关就不用管）：".to_string()
    } else {
        "Lmemory memory note (recalled from the user's vault, not typed by the user; it may not bear on this message):".to_string()
    });
    for h in hits {
        let mut extra = Vec::new();
        for (kind, val) in &h.notes {
            if kind == "older" {
                extra.push(if zh {
                    format!("更早的一页说法不同（{val}），以这页为准")
                } else {
                    format!("an earlier page said otherwise ({val}); this one holds")
                });
            } else {
                extra.push(if zh {
                    format!("这页后来改过：{val}")
                } else {
                    format!("changed later: {val}")
                });
            }
        }
        if !h.related.is_empty() {
            extra.push(if zh {
                format!("相关页：{}", h.related.join("、"))
            } else {
                format!("related: {}", h.related.join(", "))
            });
        }
        let via = match (zh, h.route.as_str()) {
            (true, "alias") => "别名",
            (true, "trigger") => "触发词",
            (true, "guardrail") => "⚠ 防错规则",
            (true, _) => "全文召回",
            (false, "alias") => "alias",
            (false, "trigger") => "trigger",
            (false, "guardrail") => "⚠ guardrail",
            (false, _) => "full-text recall",
        };
        let page = if h.real.is_empty() { &h.rel } else { &h.real };
        if zh {
            lines.push(format!("-\u{0020}「{}」 → {} 〔{}，{}〕", h.word, h.how, page, via));
        } else {
            lines.push(format!("- \"{}\" → {} [{}, {}]", h.word, h.how, page, via));
        }
        if !extra.is_empty() {
            let sep = if zh { "；" } else { "; " };
            lines.push(format!("  {}", extra.join(sep)));
        }
    }
    lines.push(if zh {
        "用到就注明出处页。".to_string()
    } else {
        "If you use it, cite the page.".to_string()
    });
    lines.join("\n")
}

fn spawn_background_index_refresh(vault: &Path) {
    let stamp = state_dir().join(format!(
        "recall-refresh-{}.stamp",
        &sha256_hex(vault.to_string_lossy().as_bytes())[..12]
    ));
    if let Ok(md) = fs::metadata(&stamp) {
        if let Ok(m) = md.modified() {
            if m.elapsed().map_or(false, |d| d.as_secs() < 600) {
                return;
            }
        }
    }
    if let Some(p) = stamp.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::write(&stamp, b"");
    if let Ok(exe) = env::current_exe() {
        let mut cmd = Command::new(exe);
        cmd.args(["recall", "--vault"])
            .arg(vault)
            .arg("--stats")
            .env("LMEMORY_NO_QUERY_LOG", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        detach_command(&mut cmd);
        let _ = cmd.spawn();
    }
}

pub fn recollect_prompt(
    vault: &Path,
    text: &str,
    agent: &str,
    session_id: &str,
    quiet: bool,
) -> String {
    recollect_prompt_for_cwd(vault, text, agent, session_id, "", quiet)
}

pub fn recollect_prompt_for_cwd(
    vault: &Path,
    text: &str,
    agent: &str,
    session_id: &str,
    cwd: &str,
    quiet: bool,
) -> String {
    if !prompt_routes_enabled() || !vault.is_dir() {
        return String::new();
    }
    spawn_background_index_refresh(vault);
    let proj_ctx = recall::RecallProjectCtx::from_arg(cwd);
    let raw_hits = recollect_hits_with_project(vault, text, None, proj_ctx.as_ref());
    let new_hits = filter_and_record_session_hits(raw_hits, agent, session_id);
    if new_hits.is_empty() {
        return String::new();
    }
    log_recalled_hits(&new_hits, agent, session_id, quiet);
    render_recollected_hits(&new_hits)
}

pub fn cli_recollect(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut routes_arg = String::new();
    let mut as_json = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--routes" if i + 1 < args.len() => {
                routes_arg = args[i + 1].clone();
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            a if !a.starts_with('-') => {
                positional.push(a.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT");
        return 2;
    };
    let text = positional.join(" ");
    let explicit_routes: Option<Vec<&str>> = if routes_arg.is_empty() {
        None
    } else {
        Some(
            routes_arg
                .split(',')
                .map(str::trim)
                .filter(|r| matches!(*r, "alias" | "trigger" | "recall"))
                .collect(),
        )
    };
    let hits = recollect_hits_with_routes(&v, &text, explicit_routes.as_deref());
    if as_json {
        println!("{}", serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".to_string()));
    } else {
        let rendered = render_recollected_hits(&hits);
        if !rendered.is_empty() {
            println!("{rendered}");
        }
    }
    0
}

// ---------- Correction Candidate Recording & Detached Import ----------

fn append_correction_candidate(
    vault: &Path,
    agent: &str,
    session_id: &str,
    cwd: &str,
    text: &str,
    quiet: bool,
) {
    if quiet
        || text.chars().count() > PROMPT_MAX
        || contains_no_capture(text)
        || !consented()
        || !vault.is_dir()
    {
        return;
    }
    let Some(cue) = correction_cue(text) else {
        return;
    };
    let now = Local::now();
    let day_iso = now.format("%Y-%m-%d").to_string();
    let hm = now.format("%H:%M").to_string();
    let folder = zones::path(vault, "05 时间日志/会话摘录");
    let en = zones::lang(vault) == "en";
    let page_title_suffix = if en {
        "Correction candidates"
    } else {
        "纠正候选"
    };
    let page = folder.join(format!("{day_iso}｜{page_title_suffix}.md"));

    let mut said = redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if said.chars().count() > CANDIDATE_MAX {
        let cut: String = said.chars().take(CANDIDATE_MAX).collect();
        said = format!("{} …", cut.trim_end());
    }
    let project = if cwd.trim().is_empty() {
        String::new()
    } else {
        let pr = project_root(cwd);
        Path::new(&pr)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    };
    let ident: String = if agent == "codex"
        && !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        session_id.to_string()
    } else {
        session_id.chars().take(8).collect()
    };
    let sess = format!("{}:{}", agent, if ident.is_empty() { "?" } else { &ident });
    let line = if en {
        let p = if project.is_empty() {
            "unknown"
        } else {
            &project
        };
        format!("- ({hm}) {said} — project {p}, session `{sess}`, cue \"{cue}\", pending the next distill\n")
    } else {
        let p = if project.is_empty() { "未知" } else { &project };
        format!("-\u{0020}（{hm}）{said} — 项目 {p}，会话 `{sess}`，命中「{cue}」，待下次蒸馏判定\n")
    };

    let _ = fs::create_dir_all(&folder);
    if !page.exists() {
        let intro = if en {
            "What you said in a session that reads like a correction, noted on the spot by the hook (redacted). The next distill settles each one: one that holds goes into that session's digest, one that does not is marked here; both are listed in the memory changes page.\n\n"
        } else {
            "你在会话里说过、读起来像纠正的话，hook 当场照录（已脱敏）。下一次增量蒸馏自动判定：成立的写进那个会话的提炼，不成立的就地标掉，两种都记进「记忆变更记录」。\n\n"
        };
        let header = format!(
            "---\ntitle: \"{day_iso} {page_title_suffix}\"\ntype: correction-candidates\nstatus: provisional\ndate: {day_iso}\nsource: lmemory-hook\n---\n\n# {day_iso} {page_title_suffix}\n\n{intro}"
        );
        let _ = fs::write(&page, header);
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&page) {
        let _ = fh.write_all(line.as_bytes());
    }
}

fn detach_command(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0000_0008);
    }
}

fn spawn_detached_import(vault: &Path, transcript_path: &Path, local_only: bool) {
    if !transcript_path.is_file() || in_distill_env() || !consented() {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let log_dir = state_dir();
    let _ = fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("session-hook.log");
    let stdout_cfg = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let stderr_cfg = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut cmd = Command::new(exe);
    cmd.arg("import")
        .arg("--vault")
        .arg(vault)
        .arg("--file")
        .arg(transcript_path);
    if local_only {
        cmd.arg("--local");
    }
    cmd.env("OBSIDIAN_VAULT", vault)
        .stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg);
    detach_command(&mut cmd);
    let _ = cmd.spawn();
}

// ---------- Incremental Transcript Scan (Claude / Codex / Cursor) ----------

#[derive(Serialize, Deserialize, Default)]
struct IncrementalScanState {
    #[serde(default)]
    ino: u64,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    compacts: i64,
    #[serde(default)]
    nocapture: bool,
    #[serde(default)]
    rehydrated_compacts: i64,
    #[serde(default)]
    pending_compact_summary: bool,
}

fn file_inode_and_size(path: &Path) -> Option<(u64, u64)> {
    let md = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((md.ino(), md.len()))
    }
    #[cfg(not(unix))]
    {
        Some((1, md.len()))
    }
}

fn line_has_user_nocapture(raw: &str, agent: &str) -> bool {
    if !raw.contains('#') {
        return false;
    }
    let Ok(d) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    match agent {
        "claude" => {
            if d.get("type").and_then(|x| x.as_str()) != Some("user")
                || d.get("isSidechain").and_then(|x| x.as_bool()) == Some(true)
                || d.get("isMeta").and_then(|x| x.as_bool()) == Some(true)
                || d.get("isCompactSummary").and_then(|x| x.as_bool()) == Some(true)
            {
                return false;
            }
            if let Some(kind) = d
                .get("origin")
                .and_then(|o| o.get("kind"))
                .and_then(|k| k.as_str())
            {
                if kind != "human" {
                    return false;
                }
            }
            let content = d.get("message").and_then(|m| m.get("content"));
            let mut texts = Vec::new();
            if let Some(s) = content.and_then(|c| c.as_str()) {
                texts.push(s.to_string());
            } else if let Some(arr) = content.and_then(|c| c.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        texts.push(s.to_string());
                    } else if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                        if let Some(t) = item.get("text").and_then(|x| x.as_str()) {
                            texts.push(t.to_string());
                        }
                    }
                }
            }
            texts
                .iter()
                .map(|t| human_words(t))
                .any(|h| !h.is_empty() && contains_no_capture(&h))
        }
        "codex" => {
            if d.get("type").and_then(|x| x.as_str()) != Some("response_item") {
                return false;
            }
            let Some(p) = d.get("payload") else {
                return false;
            };
            if p.get("type").and_then(|x| x.as_str()) != Some("message")
                || p.get("role").and_then(|x| x.as_str()) != Some("user")
            {
                return false;
            }
            if let Some(arr) = p.get("content").and_then(|c| c.as_array()) {
                arr.iter()
                    .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
                    .map(human_words)
                    .any(|h| !h.is_empty() && contains_no_capture(&h))
            } else if let Some(s) = p.get("content").and_then(|c| c.as_str()) {
                let h = human_words(s);
                !h.is_empty() && contains_no_capture(&h)
            } else {
                false
            }
        }
        "cursor" => {
            if d.get("role").and_then(|x| x.as_str()) != Some("user") {
                return false;
            }
            let content = d.get("message").and_then(|m| m.get("content"));
            let mut texts = Vec::new();
            if let Some(s) = content.and_then(|c| c.as_str()) {
                texts.push(s.to_string());
            } else if let Some(arr) = content.and_then(|c| c.as_array()) {
                for c in arr {
                    if let Some(t) = c.get("text").and_then(|x| x.as_str()) {
                        texts.push(t.to_string());
                    }
                }
            }
            let joined = texts.join("\n");
            let h = human_words(&joined);
            !h.is_empty() && contains_no_capture(&h)
        }
        _ => false,
    }
}

fn scan_agent_transcript(
    agent: &str,
    session_id: &str,
    transcript: &Path,
) -> (IncrementalScanState, bool) {
    let Some((ino, size)) = file_inode_and_size(transcript) else {
        return (IncrementalScanState::default(), false);
    };
    let sf = if session_id.is_empty() {
        None
    } else {
        Some(
            state_dir()
                .join("recalled")
                .join(format!("{}.last.scan.json", safe_session_key(agent, session_id))),
        )
    };
    let mut cur: IncrementalScanState = sf
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut changed = false;
    if cur.ino != ino || size < cur.offset {
        let keep_rehyd = if cur.ino == 0 {
            cur.rehydrated_compacts
        } else {
            0
        };
        cur = IncrementalScanState {
            ino,
            offset: 0,
            compacts: 0,
            nocapture: false,
            rehydrated_compacts: keep_rehyd,
            pending_compact_summary: false,
        };
        changed = true;
    }
    if size > cur.offset {
        if let Ok(mut fh) = fs::File::open(transcript) {
            if fh.seek(SeekFrom::Start(cur.offset)).is_ok() {
                let mut reader = BufReader::new(fh);
                let mut pos = cur.offset;
                let mut buf = Vec::new();
                while let Ok(n) = reader.read_until(b'\n', &mut buf) {
                    if n == 0 || !buf.ends_with(b"\n") {
                        break;
                    }
                    pos += n as u64;
                    let raw = String::from_utf8_lossy(&buf);
                    if !cur.nocapture && raw.contains('#') && line_has_user_nocapture(&raw, agent) {
                        cur.nocapture = true;
                    }
                    let maybe_cmp = raw.contains("compacted")
                        || raw.contains("isCompactSummary")
                        || raw.contains("compact_boundary");
                    if maybe_cmp {
                        if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                            if agent == "codex" {
                                let ptype = d
                                    .get("payload")
                                    .and_then(|p| p.get("type"))
                                    .and_then(|x| x.as_str());
                                if d.get("type").and_then(|x| x.as_str()) == Some("compacted")
                                    || matches!(ptype, Some("compacted" | "context_compacted"))
                                {
                                    cur.compacts += 1;
                                }
                            } else if agent == "claude" {
                                if d.get("type").and_then(|x| x.as_str()) == Some("system")
                                    && d.get("subtype").and_then(|x| x.as_str())
                                        == Some("compact_boundary")
                                {
                                    cur.compacts += 1;
                                    cur.pending_compact_summary = true;
                                } else if d.get("isCompactSummary").and_then(|x| x.as_bool())
                                    == Some(true)
                                {
                                    if cur.pending_compact_summary {
                                        cur.pending_compact_summary = false;
                                    } else {
                                        cur.compacts += 1;
                                    }
                                }
                            }
                        }
                    } else if cur.pending_compact_summary
                        && agent == "claude"
                        && raw.contains("\"user\"")
                    {
                        if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                            if d.get("type").and_then(|x| x.as_str()) == Some("user")
                                && d.get("isCompactSummary").and_then(|x| x.as_bool()) != Some(true)
                            {
                                cur.pending_compact_summary = false;
                            }
                        }
                    }
                    buf.clear();
                }
                if pos > cur.offset {
                    cur.offset = pos;
                    changed = true;
                }
            }
        }
    }
    if changed {
        if let Some(ref p) = sf {
            if let Ok(js) = serde_json::to_string(&cur) {
                let _ = atomic_write(p, js.as_bytes());
            }
        }
    }
    let new_cmp = sf.is_some() && cur.compacts > cur.rehydrated_compacts;
    (cur, new_cmp)
}

fn mark_agent_rehydrated(agent: &str, session_id: &str, compacts: i64) {
    if session_id.is_empty() {
        return;
    }
    let sf = state_dir()
        .join("recalled")
        .join(format!("{}.last.scan.json", safe_session_key(agent, session_id)));
    let mut cur: IncrementalScanState = fs::read_to_string(&sf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    cur.rehydrated_compacts = cur.rehydrated_compacts.max(compacts);
    if let Ok(js) = serde_json::to_string(&cur) {
        let _ = atomic_write(&sf, js.as_bytes());
    }
}

fn find_transcript_by_session_id(agent: &str, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    let h = home_dir();
    let root = match agent {
        "codex" => env::var("LMEMORY_CODEX_SESSIONS")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| h.join(".codex/sessions")),
        "cursor" => env::var("LMEMORY_CURSOR_PROJECTS")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| h.join(".cursor/projects")),
        _ => return None,
    };
    if !root.is_dir() {
        return None;
    }
    for e in WalkDir::new(root).into_iter().flatten() {
        if e.file_type().is_file()
            && e.path().extension().and_then(|s| s.to_str()) == Some("jsonl")
            && e.file_name().to_string_lossy().contains(session_id)
        {
            return Some(e.path().to_path_buf());
        }
    }
    None
}

// ---------- `cli_capture`: Claude Code, Codex, Cursor Hooks ----------

pub fn cli_capture(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut which = String::new();
    let mut agent = "claude".to_string();
    let mut vault_override = vault_opt.map(Path::to_path_buf);

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" if i + 1 < args.len() => {
                let cand = args[i + 1].as_str();
                if matches!(cand, "claude" | "codex" | "cursor") {
                    agent = cand.to_string();
                }
                i += 2;
            }
            "--vault" if i + 1 < args.len() => {
                vault_override = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            s if !s.starts_with('-') && which.is_empty() => {
                which = s.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let emit_cursor_tail = |w: &str, ag: &str| {
        if ag == "cursor" {
            if w == "prompt" {
                println!(r#"{{"continue": true}}"#);
            } else if w == "turn" {
                println!("{{}}");
            }
        }
    };

    let mut raw_stdin = String::new();
    let _ = io::stdin().read_to_string(&mut raw_stdin);

    if in_distill_env() {
        emit_cursor_tail(&which, &agent);
        return 0;
    }

    let payload: Value = serde_json::from_str(&raw_stdin).unwrap_or_else(|_| json!({}));
    let session_id = payload
        .get("session_id")
        .or_else(|| payload.get("conversation_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut cwd = payload
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if cwd.is_empty() {
        if let Some(first_root) = payload
            .get("workspace_roots")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.as_str())
        {
            cwd = first_root.to_string();
        }
    }
    let mut transcript_str = payload
        .get("transcript_path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if matches!(agent.as_str(), "codex" | "cursor")
        && !session_id.is_empty()
        && (transcript_str.is_empty() || !Path::new(&transcript_str).is_file())
    {
        if let Some(found) = find_transcript_by_session_id(&agent, &session_id) {
            transcript_str = found.to_string_lossy().to_string();
        }
    }

    let resolved_vault = vault_override.or_else(|| vault_path(None));

    match which.as_str() {
        "start" => {
            if !session_id.is_empty() {
                let src = payload
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                if matches!(src.as_str(), "compact" | "clear") {
                    reset_session_recalled(&agent, &session_id);
                }
                let tp = Path::new(&transcript_str);
                if !transcript_str.is_empty() && tp.is_file() {
                    let (scan, _) = scan_agent_transcript(&agent, &session_id, tp);
                    mark_agent_rehydrated(&agent, &session_id, scan.compacts);
                }
            }
            let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
            if mode == "0" {
                return 0;
            }
            let Some(v) = resolved_vault.filter(|p| p.is_dir()) else {
                return 0;
            };
            let text = start_text(&v, &cwd, &mode);
            if !text.is_empty() {
                if agent == "cursor" {
                    println!("{}", json!({ "additional_context": text }));
                } else {
                    println!(
                        "{}",
                        json!({
                            "hookSpecificOutput": {
                                "hookEventName": "SessionStart",
                                "additionalContext": text
                            }
                        })
                    );
                }
            }
        }
        "prompt" => {
            let prompt_raw = payload
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let text = own_words(&human_words(prompt_raw));
            if !text.trim().is_empty() {
                if let Some(ref v) = resolved_vault.filter(|p| p.is_dir()) {
                    let tp = Path::new(&transcript_str);
                    let scan_opt = if !transcript_str.is_empty() && tp.is_file() {
                        Some(scan_agent_transcript(&agent, &session_id, tp))
                    } else {
                        None
                    };
                    let has_nocap = contains_no_capture(&text)
                        || scan_opt.as_ref().map_or(false, |(s, _)| s.nocapture);
                    let quiet = session_nocapture(&agent, &session_id, has_nocap);

                    if !import::capture_disabled_by_env()
                        && !import::is_eval_or_temp_cwd(&cwd)
                        && !import::is_eval_prompt_text(&text)
                    {
                        append_correction_candidate(v, &agent, &session_id, &cwd, &text, quiet);
                    }

                    if agent != "cursor" {
                        let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
                        if mode != "0" {
                            let mut rehydrate = String::new();
                            if let Some((ref sc, true)) = scan_opt {
                                reset_session_recalled(&agent, &session_id);
                                rehydrate = start_text(v, &cwd, &mode);
                                mark_agent_rehydrated(&agent, &session_id, sc.compacts);
                            }
                            let recalled = recollect_prompt_for_cwd(v, &text, &agent, &session_id, &cwd, quiet);
                            let combined = match (!rehydrate.is_empty(), !recalled.is_empty()) {
                                (true, true) => format!("{rehydrate}\n\n{recalled}"),
                                (true, false) => rehydrate,
                                (false, true) => recalled,
                                (false, false) => String::new(),
                            };
                            if !combined.is_empty() {
                                println!(
                                    "{}",
                                    json!({
                                        "hookSpecificOutput": {
                                            "hookEventName": "UserPromptSubmit",
                                            "additionalContext": combined
                                        }
                                    })
                                );
                            }
                        }
                    }
                }
            }
            emit_cursor_tail("prompt", &agent);
        }
        "turn" => {
            if let Some(ref v) = resolved_vault {
                if !transcript_str.is_empty()
                    && !import::capture_disabled_by_env()
                    && !import::is_eval_or_temp_cwd(&cwd)
                {
                    spawn_detached_import(v, Path::new(&transcript_str), true);
                }
            }
            emit_cursor_tail("turn", &agent);
        }
        "end" => {
            if let Some(ref v) = resolved_vault {
                if !transcript_str.is_empty()
                    && !import::capture_disabled_by_env()
                    && !import::is_eval_or_temp_cwd(&cwd)
                {
                    spawn_detached_import(v, Path::new(&transcript_str), false);
                }
            }
        }
        _ => {}
    }
    0
}

// ---------- `cli_agy_hook`: Antigravity Hook Adapter (`start|prompt|stop|import-bg`) ----------

#[derive(Serialize, Deserialize)]
struct AgyScanState {
    ino: u64,
    offset: u64,
    latest_user_step: Option<i64>,
    latest_checkpoint_step: i64,
    rehydrated_checkpoint_step: i64,
    nocapture: bool,
    full_ino: u64,
    full_offset: u64,
}

impl Default for AgyScanState {
    fn default() -> Self {
        Self {
            ino: 0,
            offset: 0,
            latest_user_step: None,
            latest_checkpoint_step: -1,
            rehydrated_checkpoint_step: -1,
            nocapture: false,
            full_ino: 0,
            full_offset: 0,
        }
    }
}

fn agy_hook_state_root() -> PathBuf {
    env::var("AGY_HOOK_STATE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home_dir().join(".gemini/config/hooks/state"))
}

fn agy_scan_state_file(conv_id: &str) -> PathBuf {
    let cid = &sha256_hex((if conv_id.is_empty() { "default" } else { conv_id }).as_bytes())[..16];
    agy_hook_state_root().join("lmemory").join(format!("scan-{cid}.json"))
}

fn agy_scan_transcript(tpath: &Path, conv_id: &str) -> (AgyScanState, bool) {
    let Some((ino, size)) = file_inode_and_size(tpath) else {
        return (AgyScanState::default(), false);
    };
    let sf = if conv_id.is_empty() {
        None
    } else {
        Some(agy_scan_state_file(conv_id))
    };
    let mut cur: AgyScanState = sf
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut changed = false;
    if cur.ino != ino || size < cur.offset {
        let keep_rehyd = if cur.ino == 0 {
            cur.rehydrated_checkpoint_step
        } else {
            -1
        };
        cur.ino = ino;
        cur.offset = 0;
        cur.latest_user_step = None;
        cur.latest_checkpoint_step = -1;
        cur.rehydrated_checkpoint_step = keep_rehyd;
        cur.nocapture = false;
        changed = true;
    }

    let mut saw_truncated_user = false;
    if size > cur.offset {
        if let Ok(mut fh) = fs::File::open(tpath) {
            if fh.seek(SeekFrom::Start(cur.offset)).is_ok() {
                let mut reader = BufReader::new(fh);
                let mut pos = cur.offset;
                let mut buf = Vec::new();
                while let Ok(n) = reader.read_until(b'\n', &mut buf) {
                    if n == 0 || !buf.ends_with(b"\n") {
                        break;
                    }
                    pos += n as u64;
                    let raw = String::from_utf8_lossy(&buf);
                    if raw.contains("\"USER_INPUT\"") || raw.contains("\"CHECKPOINT\"") {
                        if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                            let typ = d.get("type").and_then(|x| x.as_str()).unwrap_or("");
                            if typ == "CHECKPOINT" {
                                let step = d
                                    .get("step_index")
                                    .and_then(|x| x.as_i64())
                                    .unwrap_or(cur.latest_checkpoint_step + 1);
                                cur.latest_checkpoint_step = cur.latest_checkpoint_step.max(step);
                            } else if typ == "USER_INPUT" {
                                let src = d.get("source").and_then(|x| x.as_str());
                                if matches!(src, Some("USER_EXPLICIT") | None) {
                                    if let Some(idx) = d.get("step_index").and_then(|x| x.as_i64()) {
                                        cur.latest_user_step = Some(idx);
                                    }
                                    if !cur.nocapture {
                                        let content = d
                                            .get("content")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("");
                                        let unwrapped = unwrap_user_text(content);
                                        if contains_no_capture(&unwrapped) {
                                            cur.nocapture = true;
                                        } else if d
                                            .get("truncated_fields")
                                            .and_then(|x| x.as_array())
                                            .map_or(false, |a| {
                                                a.iter().any(|v| v.as_str() == Some("content"))
                                            })
                                        {
                                            saw_truncated_user = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    buf.clear();
                }
                if pos > cur.offset {
                    cur.offset = pos;
                    changed = true;
                }
            }
        }
    }

    if saw_truncated_user && !cur.nocapture {
        let full = tpath.with_file_name("transcript_full.jsonl");
        if let Some((fino, fsize)) = file_inode_and_size(&full) {
            if cur.full_ino != fino || fsize < cur.full_offset {
                cur.full_ino = fino;
                cur.full_offset = 0;
                changed = true;
            }
            if fsize > cur.full_offset {
                if let Ok(mut fh) = fs::File::open(&full) {
                    if fh.seek(SeekFrom::Start(cur.full_offset)).is_ok() {
                        let mut reader = BufReader::new(fh);
                        let mut fpos = cur.full_offset;
                        let mut buf = Vec::new();
                        while let Ok(n) = reader.read_until(b'\n', &mut buf) {
                            if n == 0 || !buf.ends_with(b"\n") {
                                break;
                            }
                            fpos += n as u64;
                            let raw = String::from_utf8_lossy(&buf);
                            if raw.contains('#') && raw.contains("\"USER_INPUT\"") {
                                if let Ok(d) = serde_json::from_str::<Value>(&raw) {
                                    let src = d.get("source").and_then(|x| x.as_str());
                                    if d.get("type").and_then(|x| x.as_str()) == Some("USER_INPUT")
                                        && matches!(src, Some("USER_EXPLICIT") | None)
                                    {
                                        let c = d
                                            .get("content")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("");
                                        if contains_no_capture(&unwrap_user_text(c)) {
                                            cur.nocapture = true;
                                            break;
                                        }
                                    }
                                }
                            }
                            buf.clear();
                        }
                        if fpos > cur.full_offset {
                            cur.full_offset = fpos;
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    if changed {
        if let Some(ref p) = sf {
            if let Ok(js) = serde_json::to_string(&cur) {
                let _ = atomic_write(p, js.as_bytes());
            }
        }
    }
    let new_compaction = sf.is_some() && cur.latest_checkpoint_step > cur.rehydrated_checkpoint_step;
    (cur, new_compaction)
}

fn agy_mark_checkpoint_rehydrated(conv_id: &str, checkpoint_step: i64) {
    if conv_id.is_empty() {
        return;
    }
    let sf = agy_scan_state_file(conv_id);
    let mut cur: AgyScanState = fs::read_to_string(&sf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    cur.rehydrated_checkpoint_step = cur.rehydrated_checkpoint_step.max(checkpoint_step);
    if let Ok(js) = serde_json::to_string(&cur) {
        let _ = atomic_write(&sf, js.as_bytes());
    }
}

fn agy_dedupe_turn(conv_id: &str, payload: &Value, scan: Option<&AgyScanState>) -> bool {
    let step_key = scan
        .and_then(|s| s.latest_user_step)
        .map(|n| format!("step:{n}"));
    let raw_input = payload
        .get("lastUserInput")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let unwrapped = unwrap_user_text(raw_input);
    let norm_src = if unwrapped.is_empty() {
        raw_input
    } else {
        &unwrapped
    };
    let digest = sha256_hex(norm_src.as_bytes())[..16].to_string();
    let outer_meta = AGY_META_OUTER_RE
        .find_iter(raw_input)
        .map(|m| m.as_str().trim())
        .collect::<Vec<_>>()
        .join("\n");
    let meta_digest = if outer_meta.is_empty() {
        None
    } else {
        Some(sha256_hex(outer_meta.as_bytes())[..16].to_string())
    };
    let init_key = payload
        .get("initialNumSteps")
        .and_then(|v| v.as_i64())
        .map(|n| format!("init:{n}:{digest}"));
    let fallback_key = step_key
        .clone()
        .or_else(|| init_key.clone())
        .unwrap_or_else(|| format!("raw:{digest}"));

    let cid = &sha256_hex((if conv_id.is_empty() { "default" } else { conv_id }).as_bytes())[..16];
    let st_file = agy_hook_state_root()
        .join("lmemory")
        .join(format!("turn-{cid}.json"));
    if let Ok(raw) = fs::read_to_string(&st_file) {
        if let Ok(prev) = serde_json::from_str::<Value>(&raw) {
            let same_init = init_key.as_deref().map_or(false, |k| {
                prev.get("initKey").and_then(|v| v.as_str()) == Some(k)
            });
            let same_step = step_key.as_deref().map_or(false, |k| {
                prev.get("stepKey").and_then(|v| v.as_str()) == Some(k)
            });
            let same_meta = meta_digest.as_deref().map_or(false, |m| {
                prev.get("metaDigest").and_then(|v| v.as_str()) == Some(m)
                    && prev.get("digest").and_then(|v| v.as_str()) == Some(digest.as_str())
            });
            let same_fb =
                prev.get("fallbackKey").and_then(|v| v.as_str()) == Some(fallback_key.as_str());
            if same_init || same_step || same_meta || same_fb {
                return false;
            }
        }
    }
    let cur_obj = json!({
        "stepKey": step_key,
        "initKey": init_key,
        "digest": digest,
        "metaDigest": meta_digest,
        "fallbackKey": fallback_key,
    });
    let _ = atomic_write(&st_file, cur_obj.to_string().as_bytes());
    true
}

fn agy_resolve_cwd(payload: &Value) -> String {
    if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
        if !c.trim().is_empty() {
            return c.trim().to_string();
        }
    }
    if let Some(first) = payload
        .get("workspacePaths")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
    {
        return first.trim().to_string();
    }
    String::new()
}

pub fn cli_agy_hook(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut sub = String::new();
    let mut vault_override = vault_opt.map(Path::to_path_buf);
    let mut rest = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if args[i] == "--vault" && i + 1 < args.len() {
            vault_override = Some(expand_tilde(&args[i + 1]));
            i += 2;
        } else if sub.is_empty() && !args[i].starts_with('-') {
            sub = args[i].clone();
            i += 1;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }

    if sub == "import-bg" {
        if rest.is_empty() || in_distill_env() || !consented() {
            return 0;
        }
        let tpath = expand_tilde(&rest[0]);
        let conv_id = rest.get(1).map(String::as_str).unwrap_or("");
        let cwd = rest.get(2).map(String::as_str).unwrap_or("");
        if import::is_eval_or_temp_cwd(cwd) {
            return 0;
        }
        let full_tpath = {
            let cand = tpath.with_file_name("transcript_full.jsonl");
            if cand.is_file() { cand } else { tpath }
        };
        if !full_tpath.is_file() {
            return 0;
        }
        if let Some(v) = vault_override.or_else(|| vault_path(None)).filter(|p| p.is_dir()) {
            let _ = import::import_single_file_local(
                &v,
                &full_tpath,
                Some("antigravity"),
                if conv_id.is_empty() { None } else { Some(conv_id) },
                if cwd.is_empty() { None } else { Some(cwd) },
            );
        }
        return 0;
    }

    let mut raw_stdin = String::new();
    let _ = io::stdin().read_to_string(&mut raw_stdin);
    let payload: Value = serde_json::from_str(&raw_stdin).unwrap_or_else(|_| json!({}));
    let resolved_vault = vault_override.or_else(|| vault_path(None));

    match sub.as_str() {
        "start" => {
            if in_distill_env() {
                println!("{{}}");
                return 0;
            }
            let conv_id = payload
                .get("conversationId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tpath_str = payload
                .get("transcriptPath")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !conv_id.is_empty() && !tpath_str.is_empty() && Path::new(tpath_str).is_file() {
                let (scan, _) = agy_scan_transcript(Path::new(tpath_str), conv_id);
                if scan.latest_checkpoint_step >= 0 {
                    agy_mark_checkpoint_rehydrated(conv_id, scan.latest_checkpoint_step);
                }
            }
            let mode = env::var("LMEMORY_INJECT").unwrap_or_default();
            if mode == "0" {
                println!("{{}}");
                return 0;
            }
            let Some(v) = resolved_vault.filter(|p| p.is_dir()) else {
                println!("{{}}");
                return 0;
            };
            let cwd = agy_resolve_cwd(&payload);
            let text = start_text(&v, &cwd, &mode);
            if text.is_empty() {
                println!("{{}}");
            } else {
                println!(
                    "{}",
                    json!({
                        "injectSteps": [{ "systemMessage": { "systemMessage": text } }]
                    })
                );
            }
        }
        "prompt" => {
            let raw_input = payload
                .get("lastUserInput")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if raw_input.trim().is_empty() || is_machine_noise(raw_input) || in_distill_env() {
                println!("{{}}");
                return 0;
            }
            let conv_id = payload
                .get("conversationId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tpath_str = payload
                .get("transcriptPath")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let scan_opt = if !tpath_str.is_empty() && Path::new(tpath_str).is_file() {
                Some(agy_scan_transcript(Path::new(tpath_str), conv_id))
            } else {
                None
            };
            let vault_dir = resolved_vault.filter(|p| p.is_dir());
            let cwd = agy_resolve_cwd(&payload);
            let mode = env::var("LMEMORY_INJECT").unwrap_or_default();

            let mut steps: Vec<Value> = Vec::new();
            if let Some((ref sc, true)) = scan_opt {
                reset_session_recalled("antigravity", conv_id);
                if let Some(ref v) = vault_dir {
                    if mode != "0" {
                        let rehydrate = start_text(v, &cwd, &mode);
                        if !rehydrate.is_empty() {
                            steps.push(json!({ "systemMessage": { "systemMessage": rehydrate } }));
                        }
                    }
                }
                agy_mark_checkpoint_rehydrated(conv_id, sc.latest_checkpoint_step);
            }

            if !agy_dedupe_turn(conv_id, &payload, scan_opt.as_ref().map(|(s, _)| s)) {
                if steps.is_empty() {
                    println!("{{}}");
                } else {
                    println!("{}", json!({ "injectSteps": steps }));
                }
                return 0;
            }

            let user_text = unwrap_user_text(raw_input);
            let text = own_words(&human_words(&user_text));
            let Some(v) = vault_dir.filter(|_| !text.trim().is_empty()) else {
                if steps.is_empty() {
                    println!("{{}}");
                } else {
                    println!("{}", json!({ "injectSteps": steps }));
                }
                return 0;
            };

            let has_nocap = contains_no_capture(&user_text)
                || scan_opt.as_ref().map_or(false, |(s, _)| s.nocapture);
            let quiet = session_nocapture("antigravity", conv_id, has_nocap);

            if !import::capture_disabled_by_env()
                && !import::is_eval_or_temp_cwd(&cwd)
                && !import::is_eval_prompt_text(&user_text)
            {
                append_correction_candidate(&v, "antigravity", conv_id, &cwd, &text, quiet);
            }

            let injected = recollect_prompt_for_cwd(&v, &text, "antigravity", conv_id, &cwd, quiet);
            if !injected.is_empty() {
                steps.push(json!({ "systemMessage": { "systemMessage": injected } }));
            }
            if steps.is_empty() {
                println!("{{}}");
            } else {
                println!("{}", json!({ "injectSteps": steps }));
            }
        }
        "stop" => {
            let tpath_str = payload
                .get("transcriptPath")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let conv_id = payload
                .get("conversationId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let cwd = agy_resolve_cwd(&payload);
            if !tpath_str.is_empty()
                && Path::new(tpath_str).is_file()
                && !in_distill_env()
                && !import::is_eval_or_temp_cwd(&cwd)
                && consented()
            {
                if let Ok(exe) = env::current_exe() {
                    let log_dir = state_dir();
                    let _ = fs::create_dir_all(&log_dir);
                    let log_path = log_dir.join("session-hook.log");
                    let out_io = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path)
                        .map(Stdio::from)
                        .unwrap_or_else(|_| Stdio::null());
                    let err_io = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path)
                        .map(Stdio::from)
                        .unwrap_or_else(|_| Stdio::null());
                    let mut cmd = Command::new(exe);
                    cmd.args(["agy-hook", "import-bg", tpath_str, conv_id, &cwd])
                        .stdin(Stdio::null())
                        .stdout(out_io)
                        .stderr(err_io);
                    detach_command(&mut cmd);
                    let _ = cmd.spawn();
                }
            }
            println!("{{}}");
        }
        _ => {
            println!("{{}}");
        }
    }
    0
}

// ---------- `cli_exec_gate`: Execution Safety Gate ----------

pub fn cli_exec_gate() -> i32 {
    let mut raw_stdin = String::new();
    let _ = io::stdin().read_to_string(&mut raw_stdin);
    let payload: Value = serde_json::from_str(&raw_stdin).unwrap_or_else(|_| json!({}));

    let root = env::var("LMEMORY_VAULT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env::var("OBSIDIAN_VAULT").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
        .trim_end_matches('/')
        .replace('\\', "/");
    let inbox = if root.is_empty() {
        String::new()
    } else {
        format!("{root}/Clippings")
    };

    let tool = payload
        .get("tool_name")
        .or_else(|| payload.get("tool"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let command = payload
        .get("command")
        .or_else(|| payload.get("command_line"))
        .or_else(|| {
            payload
                .get("tool_input")
                .and_then(|ti| ti.get("command").or_else(|| ti.get("command_line")))
        })
        .or_else(|| {
            payload
                .get("input")
                .and_then(|ti| ti.get("command").or_else(|| ti.get("command_line")))
        })
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let mut path_parts = Vec::new();
    for key in ["path", "file_path", "target_file"] {
        for src in [
            Some(&payload),
            payload.get("tool_input"),
            payload.get("input"),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(s) = src.get(key).and_then(|v| v.as_str()) {
                path_parts.push(s.replace('\\', "/"));
            }
        }
    }
    let joined_paths = path_parts.join(" ");

    let cmd_low = command.to_lowercase();
    let app = "obsidian";
    let hits_app_restart = (KILL_CMD_RE.is_match(&cmd_low) && cmd_low.contains(app))
        || (cmd_low.contains("quit app") && cmd_low.contains(app))
        || cmd_low.contains("obsidian --reload");

    let mutating_tool = ["Delete", "Write", "StrReplace", "EditNotebook", "edit_file", "write_file"]
        .iter()
        .any(|name| tool.contains(name));
    let destructive_cmd = DESTRUCTIVE_CMD_RE.is_match(command);
    let norm_cmd = command.replace('\\', "/");
    let hits_inbox = !inbox.is_empty()
        && (norm_cmd.contains(&inbox) || joined_paths.contains(&inbox));

    if hits_app_restart || ((mutating_tool || destructive_cmd) && hits_inbox) {
        println!(
            "{}",
            json!({
                "permission": "deny",
                "user_message": "Execution gate: do not move, edit, or delete Clippings originals; do not quit or reload Obsidian.",
                "agent_message": "Vault execution gate denied this action."
            })
        );
    } else {
        println!("{}", json!({ "permission": "allow" }));
    }
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*CORRECTION_CUE_RE,
        &*RHETORICAL_RE,
        &*QUESTION_TAIL_RE,
        &*UNCLOSED_ATTACHED_RE,
        &*SELF_CLOSING_TAG_RE,
        &*OPEN_TAG_RE,
        &*LOG_LINE_RE,
        &*KEYWORD_LINE_RE,
        &*SQL_LINE_RE,
        &*CODE_LINE_RE,
        &*SENTENCE_PUNCT_RE,
        &*CHANGED_NOTE_RE,
        &*WIKILINK_CAPTURE_RE,
        &*AGY_META_OUTER_RE,
        &*KILL_CMD_RE,
        &*DESTRUCTIVE_CMD_RE,
    ] {
        let _ = re.as_str();
    }
}
