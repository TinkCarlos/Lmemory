use crate::canonical;
use crate::config::{atomic_write, env_flag_on, expand_tilde, keys_file, state_dir, vault_path};
use crate::index;
use crate::kb;
use crate::llm;
use crate::markdown::{split_frontmatter, DEAD_STATUSES};
use crate::ops::{
    self, current_live_page, effective_today, experience_near_duplicates, hot_days_window,
    is_card_cold, is_idle_cold, load_card_usage, load_experience_cards, secret_like_text,
    set_frontmatter_fields, skill_report_lines,
};
use crate::recall;
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{compact_norm, has_cjk, is_cjk, tokens};
use crate::zones;
use chrono::{Duration as ChronoDuration, Local, NaiveDate, Utc};
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use sha1::{Digest as _, Sha1};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

pub const NIGHTLY_STEPS: &[&str] = &[
    "import_sessions", "import_claude_mem", "extract_guardrails", "compile_subconscious",
    "learn_mentions", "reconsolidate", "consolidate_topics", "answer_cards",
    "skills", "checkup", "cocite", "backup",
];

const REPORT_REL: &str = "90 系统文件/自动化/夜间维护.md";
const HEALTH_REL: &str = "90 系统文件/自动化/日更健康.md";
const MENTIONS_OUT_REL: &str = "90 系统文件/自动化/下意识触发词-待验证.psv";
const RECON_OUT_REL: &str = "90 系统文件/自动化/下意识触发词-自学习.psv";
const TOPIC_LIST_REL: &str = "90 系统文件/自动化/主题档案清单.psv";
const TOPIC_OUT_DIR: &str = "02 经验与方法/主题档案";
const ANSWER_CARDS_REL: &str = "90 系统文件/自动化/下意识问答.jsonl";
const ALIAS_CHECKLIST_REL: &str = "90 系统文件/自动化/别名候选.md";
const NOTIFY_TITLE: &str = "第二大脑 / Second Brain";

static CLAUSE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"[，。！？；：、,!?;:()（）\[\]「」『』"'“”‘’<>《》\n]+"#).unwrap());
static WORD_RUN_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\u3400-\u9fff]+|[A-Za-z0-9][A-Za-z0-9.+#_%-]*").unwrap());
static LOG_PATH_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^05 时间日志/(\d{4}-\d{2})/(\d{2})[|｜]").unwrap());
static WIKILINK_FULL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[\[([^\]|#\n]+)(#[^\]|\n]*)?(\|[^\]\n]*)?\]\]").unwrap());
static DAY_NOTE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(\d{2})[|｜](.+)\.md$").unwrap());
static CHECKLIST_ROW_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^- \[([ xX])\] (Q\d+\|[^|]*\|[^|]+\|.*)$").unwrap());
static TITLE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[｜|/、，,；;：:（）()\[\]【】「」—–]+|\s+-\s+").unwrap());
static DATE_ONLY_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{4}-\d{2}(-\d{2})?$").unwrap());

pub(crate) fn send_desktop_notification(text: &str, kind: &str) -> bool {
    let p = state_dir().join(format!("notified-{kind}"));
    let today = Local::now().format("%Y-%m-%d").to_string();
    if !env_flag_on("LMEMORY_NOTIFY", true) || fs::read_to_string(&p).is_ok_and(|s| s.trim() == today) { return false; }
    let _ = atomic_write(&p, today.as_bytes());
    if cfg!(target_os = "macos") {
        let esc = text.replace('\\', "\\\\").replace('"', "\\\"");
        Command::new("osascript").args(["-e", &format!("display notification \"{esc}\" with title \"{NOTIFY_TITLE}\"")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    } else if cfg!(target_os = "windows") {
        let ps = "Add-Type -AssemblyName System.Windows.Forms; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.BalloonTipTitle = $env:LMEMORY_NOTE_TITLE; $n.BalloonTipText = $env:LMEMORY_NOTE_TEXT; $n.Visible = $true; $n.ShowBalloonTip(10000); Start-Sleep 11; $n.Dispose()";
        Command::new("powershell").args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", ps]).env("LMEMORY_NOTE_TITLE", NOTIFY_TITLE).env("LMEMORY_NOTE_TEXT", text).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
    } else {
        Command::new("notify-send").args([NOTIFY_TITLE, text]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }
}

fn patch_health_frontmatter(health_path: &Path, fields: &[(&str, String)]) {
    let Ok(raw) = fs::read_to_string(health_path) else { return; };
    let (meta, _) = split_frontmatter(&raw);
    let adj: Vec<(&str, String)> = fields.iter().map(|(k, v)| {
        let val = if matches!(*k, "daily_seal_last_ok" | "nightly_last_ok_at") {
            meta.get(*k).map(|p| p.trim()).filter(|p| *p > v.as_str()).map(String::from).unwrap_or_else(|| v.clone())
        } else { v.clone() };
        (*k, val)
    }).collect();
    let _ = atomic_write(health_path, set_frontmatter_fields(&raw, &adj).as_bytes());
}

fn mention_word_weight(w: &str) -> i32 {
    let cnt = w.chars().count();
    if cnt < 2 { 0 } else if w.chars().filter(|c| c.is_ascii_digit()).count() >= 2 || w.contains(&['-', '_', '.', '+', '#'][..]) { 2 } else if w.is_ascii() && cnt < 4 { 0 } else { 1 }
}

fn mention_candidates(sentence: &str) -> Vec<(String, i32)> {
    let mut out = Vec::new();
    for clause in CLAUSE_SPLIT_RE.split(sentence) {
        let mut toks: Vec<(String, bool)> = Vec::new();
        for m in WORD_RUN_RE.find_iter(clause) {
            let s = m.as_str();
            if s.chars().next().is_some_and(is_cjk) { toks.extend(tokens(s).into_iter().map(|t| (t, true))); }
            else { toks.push((s.into(), false)); }
        }
        for i in 0..toks.len() {
            for len in [2usize, 3] {
                if i + len > toks.len() { continue; }
                let sp = &toks[i..i + len];
                if sp.iter().any(|(w, z)| *z && w.chars().count() == 1) || (!sp[0].1 && sp[0].0.chars().count() < 3) || (!sp.last().unwrap().1 && sp.last().unwrap().0.chars().count() < 3) || (sp.iter().all(|(_, z)| *z) && len != 2) { continue; }
                let weight: i32 = sp.iter().map(|(w, _)| mention_word_weight(w)).sum();
                if sp.iter().all(|(_, z)| *z) && sp.iter().any(|(w, _)| mention_word_weight(w) == 0) { continue; }
                let mut joined = String::new();
                for (w, _) in sp {
                    if !joined.is_empty() && !(joined.chars().next_back().is_some_and(is_cjk) && w.chars().next().is_some_and(is_cjk)) { joined.push(' '); }
                    joined.push_str(w);
                }
                if compact_norm(&joined).chars().count() >= 4 && weight >= 2 { out.push((joined, weight)); }
            }
        }
    }
    out
}

fn collect_all_trigger_entries(vault: &Path) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for r in canonical::load_rows(vault) {
        for a in r.aliases { let n = compact_norm(&a); if !n.is_empty() { out.push(("alias".into(), n, r.rel.clone())); } }
    }
    let sys_dir = zones::path(vault, "90 系统文件");
    for e in WalkDir::new(sys_dir).into_iter().flatten().filter(|e| e.file_type().is_file()) {
        let fn_ = e.file_name().to_string_lossy();
        if !fn_.starts_with("下意识触发词") || !fn_.ends_with(".psv") { continue; }
        let kind = if fn_.contains("自学习") { "recon" } else { "trigger" };
        for ln in fs::read_to_string(e.path()).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            if let Some((rp, ws)) = ln.split_once('|') {
                let real_r = zones::real(vault, rp.trim());
                for w in ws.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    let n = compact_norm(w); if !n.is_empty() { out.push((kind.into(), n, real_r.clone())); }
                }
            }
        }
    }
    out
}

fn scan_vault_md_files(vault: &Path) -> Vec<(PathBuf, String)> {
    let mut out: Vec<_> = WalkDir::new(vault).into_iter().filter_entry(|d| d.depth() == 0 || !d.file_name().to_string_lossy().starts_with('.')).flatten()
        .filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .filter_map(|e| e.path().strip_prefix(vault).ok().map(|r| (e.path().to_path_buf(), r.to_string_lossy().replace('\\', "/"))))
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1)); out
}

fn sha1_hex(bytes: &[u8], chars: usize) -> String { let mut h = Sha1::new(); h.update(bytes); hex::encode(h.finalize())[..chars].into() }
fn llm_err_state(e: &str) -> &'static str { if e.starts_with("skipped:") { "skipped" } else if e.starts_with("deferred:") { "deferred" } else { "failed" } }
fn extract_json_obj(s: &str) -> Value { s.find('{').zip(s.rfind('}')).filter(|(a, b)| a <= b).and_then(|(a, b)| serde_json::from_str(&s[a..=b]).ok()).unwrap_or(Value::Null) }

fn run_learn_mentions(vault: &Path, dry_run: bool) -> Value {
    let (sdir, out_p) = (state_dir(), zones::path(vault, MENTIONS_OUT_REL));
    let off_p = sdir.join("learn-mentions.offset");
    let mut start = fs::read_to_string(&off_p).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    let (mut events, mut end_pos) = (Vec::new(), start);
    if let Ok(mut f) = File::open(sdir.join("recall-learn.jsonl")) {
        if let Ok(len) = f.seek(SeekFrom::End(0)) {
            if start > len { start = 0; } end_pos = len;
            if f.seek(SeekFrom::Start(start)).is_ok() {
                let mut buf = String::new();
                if f.read_to_string(&mut buf).is_ok() { events.extend(buf.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())); }
            }
        }
    }
    let mut keep: Vec<String> = fs::read_to_string(&out_p).unwrap_or_default().lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).map(String::from).collect();
    let (mut have, mut added, mut removed): (HashSet<String>, _, _) = (keep.iter().cloned().collect(), Vec::new(), Vec::new());
    for ev in events.iter().filter(|e| e["kind"].as_str() == Some("contradict")) {
        let (pg, ph) = (ev["page"].as_str().unwrap_or(""), ev["phrase"].as_str().unwrap_or(""));
        let line = format!("{}|{ph}", zones::real(vault, pg));
        if have.remove(&line) { keep.retain(|x| x != &line); removed.push(json!({"page": pg, "phrase": ph, "instead": ev["instead"].as_str().unwrap_or("")})); }
    }
    let today_s = effective_today().format("%Y-%m-%d").to_string();
    let (mut vnorms, mut taken_e) = (None, None);
    for ev in events.iter().filter(|e| e["kind"].as_str() == Some("learn")) {
        let (sent, pg) = (ev["sentence"].as_str().unwrap_or(""), ev["page"].as_str().unwrap_or(""));
        if sent.is_empty() || pg.is_empty() { continue; }
        let real_r = zones::real(vault, pg);
        if current_live_page(vault, &real_r, &today_s).is_none() { continue; }
        let texts = vnorms.get_or_insert_with(|| scan_vault_md_files(vault).into_iter().filter_map(|(p, r)| fs::read_to_string(p).ok().map(|t| (zones::canon(vault, &r), compact_norm(&t)))).collect::<Vec<_>>());
        let taken = taken_e.get_or_insert_with(|| collect_all_trigger_entries(vault));
        let canon_p = zones::canon(vault, pg);
        let best = mention_candidates(sent).into_iter().filter_map(|(cand, w)| {
            let nc = compact_norm(&cand);
            if nc.is_empty() || taken.iter().any(|(_, on, or)| or != &real_r && or != pg && (nc == *on || on.contains(&nc) || (on.chars().count() >= 2 && nc.contains(on.as_str())))) || texts.iter().filter(|(r, t)| r != &canon_p && t.contains(&nc)).count() >= 2 { return None; }
            Some((w, -(nc.chars().count() as isize), cand))
        }).max();
        if let Some((_, _, bp)) = best {
            let line = format!("{real_r}|{bp}");
            if have.insert(line.clone()) { keep.push(line); added.push(json!({"page": pg, "phrase": bp})); }
        }
    }
    if !dry_run && (!added.is_empty() || !removed.is_empty()) {
        let h = "# 夜间从「钩子没递、宿主自己取了这一页并用上了」学到的说法（learn_mentions）。待验证：只参与召回，从不锁定；格式 rel|说法\n";
        let _ = atomic_write(&out_p, (if keep.is_empty() { h.into() } else { format!("{h}{}\n", keep.join("\n")) }).as_bytes());
    }
    if !dry_run { let _ = atomic_write(&off_p, end_pos.to_string().as_bytes()); }
    json!({"learning": if env_flag_on("LMEMORY_RECALL_LEARN", false) { "on" } else { "off" }, "events": events.len(), "added": added, "removed": removed, "writes": if !added.is_empty() || !removed.is_empty() { vec![MENTIONS_OUT_REL] } else { Vec::<&str>::new() }})
}

fn run_reconsolidate(vault: &Path, dry_run: bool, cli_opt: Option<&str>, model_opt: Option<&str>) -> Value {
    let (sdir, out_p) = (state_dir(), zones::path(vault, RECON_OUT_REL));
    let cursor_p = sdir.join("reconsolidate.cursor");
    let since = fs::read_to_string(&cursor_p).unwrap_or_default().trim().to_string();
    let (mut seen, mut ordered) = (BTreeMap::new(), Vec::new());
    for ln in fs::read_to_string(sdir.join("queries.jsonl")).unwrap_or_default().lines() {
        let Ok(row) = serde_json::from_str::<Value>(ln) else { continue; };
        if row["ts"].as_str().unwrap_or("") <= since.as_str() { continue; }
        let weak = row["status"].as_str() == Some("bounded-literal-search-complete") || row["confidence"].as_str() == Some("low");
        let q = row["q"].as_str().unwrap_or("").trim().to_string();
        if weak && !q.is_empty() && !seen.contains_key(&q) { ordered.push(q.clone()); seen.insert(q, row); if ordered.len() >= 40 { break; } }
    }
    let have: HashSet<(String, String)> = fs::read_to_string(&out_p).unwrap_or_default().lines().filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| l.split_once('|')).flat_map(|(r, ws)| ws.split(';').map(move |w| (r.into(), w.into()))).collect();
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else { return json!({"misses": 0, "asked": 0, "learned": 0, "none": 0}); };
    let _ = index::refresh(vault, &mut con, false);
    struct Item { id: String, q: String, ts: String, cands: Vec<(String, String)> }
    let mut items = Vec::new();
    for q in &ordered {
        let res = recall::recall(vault, &mut con, q, "", 8, 1, false, false);
        let mut cands = Vec::new();
        for h in res.hits.into_iter().filter(|h| h.tier != "dead" && !zones::canon(vault, &h.rel).starts_with("03 资料与证据/")) {
            let Ok(raw_p) = fs::read_to_string(vault.join(&h.rel)) else { continue; };
            let red = redact(&raw_p); let (meta, body) = split_frontmatter(&red);
            if is_secret_page(&zones::canon(vault, &h.rel), &meta) { continue; }
            let cb = body.split_whitespace().collect::<Vec<_>>().join(" ");
            if !cb.is_empty() { cands.push((h.rel, cb)); if cands.len() >= 4 { break; } }
        }
        if !cands.is_empty() && !cands.iter().any(|(r, _)| have.contains(&(r.clone(), q.clone()))) {
            items.push(Item { id: items.len().to_string(), q: q.clone(), ts: seen[q]["ts"].as_str().unwrap_or("").into(), cands });
        }
    }
    let base_p = "下面是一个个人知识库路由器没答好的查询。判断哪一个候选页原文里有一句话直接回答了该查询，原样抄出那句话；候选都不对就写 none。只输出 JSON：{\"<id>\": {\"page\": \"<候选路径>\", \"quote\": \"<原文句子>\"}, ...} 或 \"<id>\": \"none\"。\n\n";
    let fmt = |it: &Item| format!("### id={} 查询：{}\n候选：\n{}\n", it.id, redact(&it.q).chars().take(1000).collect::<String>(),
        it.cands.iter().map(|(r, b)| format!("  - {r} ｜ {}", b.chars().take(600).collect::<String>())).collect::<Vec<_>>().join("\n"));
    let (mut batches, mut cur, mut clen) = (Vec::new(), Vec::new(), base_p.chars().count());
    for (idx, it) in items.iter().enumerate() {
        let bl = fmt(it).chars().count() + 1;
        if !cur.is_empty() && clen + bl > 24_000 { batches.push(std::mem::take(&mut cur)); clen = base_p.chars().count(); }
        cur.push(idx); clen += bl;
    }
    if !cur.is_empty() { batches.push(cur); }
    if dry_run {
        let tc: usize = batches.iter().map(|b| base_p.chars().count() + b.iter().map(|&i| fmt(&items[i]).chars().count()).sum::<usize>()).sum();
        return json!({"misses": ordered.len(), "asked": items.len(), "batches": batches.len(), "chars": tc, "writes": if items.is_empty() { Vec::<&str>::new() } else { vec![RECON_OUT_REL] }});
    }
    let (mut learned_n, mut none_n, mut new_lines, mut last_ts, mut early) = (0usize, 0usize, Vec::new(), String::new(), None);
    for b in &batches {
        let mut pt = String::from(base_p);
        for &idx in b { pt.push_str(&fmt(&items[idx])); pt.push('\n'); }
        let reply = match llm::complete(Some(vault), &pt, "reconsolidate", cli_opt, model_opt) {
            Ok(r) => r, Err(e) => { early = Some((llm_err_state(&e), e)); break; }
        };
        let verdict = extract_json_obj(&reply);
        for &idx in b {
            let it = &items[idx];
            let mut acc = String::new();
            if let Some(pk) = verdict.get(&it.id).and_then(|v| v.as_object()) {
                let rel = pk.get("page").and_then(|x| x.as_str()).unwrap_or("").trim();
                let qt = pk.get("quote").and_then(|x| x.as_str()).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").trim_matches(&['。', '.', '"', '\'', '「', '」', ' '][..]).to_string();
                if let Some((_, body)) = it.cands.iter().find(|(r, _)| r == rel) {
                    if !qt.is_empty() && body.contains(&qt) {
                        let qw: HashSet<String> = tokens(&qt).into_iter().collect();
                        let qc: HashSet<String> = tokens(&it.q).into_iter().filter(|t| t.chars().count() >= 2).collect();
                        if qw.len() >= 4 && !qw.is_disjoint(&qc) { acc = rel.into(); }
                    }
                }
            }
            if !acc.is_empty() { new_lines.push(format!("{acc}|{}", it.q.replace('|', "／").replace(';', "，"))); learned_n += 1; } else { none_n += 1; }
            if it.ts > last_ts { last_ts = it.ts.clone(); }
        }
    }
    if !new_lines.is_empty() {
        if let Some(par) = out_p.parent() { let _ = fs::create_dir_all(par); }
        let h = if out_p.is_file() { "" } else { "# 夜间自学习触发词（reconsolidate）：来自路由器没答好的真实查询，经模型从召回候选中确认。\n# 只参与召回，不参与锁定；status: provisional。rel|查询原文\n" };
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&out_p) { let _ = write!(fh, "{h}{}\n", new_lines.join("\n")); }
    }
    if early.is_none() { for r in seen.values() { if let Some(ts) = r["ts"].as_str().filter(|t| *t > last_ts.as_str()) { last_ts = ts.into(); } } }
    if !last_ts.is_empty() { let _ = atomic_write(&cursor_p, last_ts.as_bytes()); }
    let mut o = json!({"misses": ordered.len(), "asked": items.len(), "learned": learned_n, "none": none_n});
    if let Some((st, w)) = early { o["status"] = json!(st); o["why"] = json!(w.chars().take(160).collect::<String>()); }
    o
}

fn run_consolidate_topics(vault: &Path, dry_run: bool, cli_opt: Option<&str>, model_opt: Option<&str>) -> Value {
    let topics: Vec<(String, String, Vec<String>, Vec<String>)> = fs::read_to_string(zones::path(vault, TOPIC_LIST_REL)).unwrap_or_default().lines()
        .map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut p: Vec<&str> = l.split('|').map(str::trim).collect(); while p.len() < 4 { p.push(""); }
            let split_sc = |s: &str| s.split(';').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect::<Vec<_>>();
            let terms = split_sc(p[2]);
            (!p[0].is_empty() && !p[1].is_empty() && !terms.is_empty()).then(|| (p[0].into(), p[1].into(), terms, split_sc(p[3])))
        }).collect();
    if topics.is_empty() { return json!({"topics": 0, "written": 0}); }
    let (all_files, mut dry_chars, mut dry_writes, mut written_cnt, mut st_ov) = (scan_vault_md_files(vault), 0usize, Vec::new(), 0usize, None);
    let (_, lane_lbl) = llm::has_model_lane(Some(vault));

    for (_, title, terms, auth) in &topics {
        let terms_low: Vec<String> = terms.iter().map(|x| x.to_lowercase()).collect();
        let (mut auth_b, mut page_b, mut log_b, mut latest_day) = (Vec::new(), Vec::new(), Vec::new(), String::new());
        for (p, real_rel) in &all_files {
            let canon_r = zones::canon(vault, real_rel);
            if canon_r.starts_with(&format!("{TOPIC_OUT_DIR}/")) || canon_r.starts_with("90 系统文件/自动化/下意识") { continue; }
            let Ok(raw_t) = fs::read_to_string(p) else { continue; };
            if is_secret_page(&canon_r, &split_frontmatter(&raw_t).0) { continue; }
            let text = redact(&raw_t);
            let no_md = real_rel.strip_suffix(".md").unwrap_or(real_rel);
            if auth.iter().any(|a| a == real_rel || a == no_md) { auth_b.push((format!("### [权威页] {real_rel}\n{}", text.chars().take(3500).collect::<String>()), real_rel.clone())); continue; }
            let lines: Vec<&str> = text.lines().collect();
            let hits: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| { let ll = l.to_lowercase(); terms_low.iter().any(|t| ll.contains(t)) }).map(|(i, _)| i).collect();
            if hits.is_empty() { continue; }
            let (mut kept, mut last_end) = (Vec::new(), -9isize);
            for &i in hits.iter().take(12) {
                let (lo, hi) = ((i.saturating_sub(1) as isize).max(last_end + 1), (i + 2).min(lines.len()) as isize);
                for k in lo..hi { if k >= 0 && !lines[k as usize].trim().is_empty() { kept.push(lines[k as usize]); } }
                last_end = hi - 1;
            }
            let snip: String = kept.join("\n").chars().take(1800).collect();
            if let Some(c) = LOG_PATH_RE.captures(&canon_r) {
                let d = format!("{}-{}", &c[1], &c[2]); if d > latest_day { latest_day = d.clone(); }
                log_b.push((d, real_rel.clone(), snip));
            } else { page_b.push((hits.len(), real_rel.clone(), snip)); }
        }
        log_b.sort_by(|a, b| b.cmp(a)); page_b.sort_by(|a, b| b.cmp(a));
        let mut parts: Vec<(String, String)> = auth_b;
        parts.extend(page_b.into_iter().map(|(_, r, b)| (format!("### [页面] {r}\n{b}"), r)));
        parts.extend(log_b.into_iter().map(|(d, r, b)| (format!("### [时间日志 {d}] {r}\n{b}"), r)));
        if parts.is_empty() { continue; }
        let (mut ev, mut srcs) = (String::new(), Vec::new());
        for (blk, s) in parts { if ev.len() + blk.len() > 30_000 { break; } ev.push_str(&blk); ev.push_str("\n\n"); srcs.push(s); }
        let sha16 = sha1_hex(ev.as_bytes(), 16);
        let page_name = format!("主题｜{title}");
        let dest = zones::path(vault, &format!("{TOPIC_OUT_DIR}/{page_name}.md"));
        if dest.is_file() && fs::read_to_string(&dest).is_ok_and(|s| s.contains(&format!("evidence_sha: {sha16}"))) { continue; }
        let prompt = format!("你在为个人知识库写一页「主题档案」。只用下面关于「{title}」的库内证据，每条事实末尾用 [[来源路径去掉.md]] 标出处。从「## 一句话」开始，依次写二级标题：一句话、当前状态、关键事实、用户纠错与踩过的坑、时间线、未决与不确定、相关页面。最后单独一行：TRIGGERS: 6–10 个口语短语，用 ; 分隔。\n\n证据：\n{ev}");
        if dry_run {
            dry_chars += prompt.chars().count();
            if let Ok(rd) = dest.strip_prefix(vault) { dry_writes.push(rd.to_string_lossy().replace('\\', "/")); }
            continue;
        }
        let reply = match llm::complete(Some(vault), &prompt, "consolidate_topics", cli_opt, model_opt) {
            Ok(r) => r, Err(e) => { st_ov = Some((llm_err_state(&e), e)); break; }
        };
        let Some(sp) = reply.find("## 一句话") else { st_ov = Some(("failed", "missing ## 一句话 section".into())); continue; };
        let mut body = reply[sp..].trim().to_string();
        let mut extra_tr = Vec::new();
        if let Some(tp) = body.rfind("\nTRIGGERS:") {
            extra_tr.extend(body[tp + "\nTRIGGERS:".len()..].split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            body.truncate(tp); body = body.trim_end().into();
        }
        let clean_b = WIKILINK_FULL_RE.replace_all(&body, |c: &Captures| {
            let t = c[1].trim();
            if vault.join(t).is_file() || vault.join(format!("{t}.md")).is_file() { c[0].into() } else { format!("`{t}`（未找到此页）") }
        }).into_owned();
        let mut all_tr = terms.clone();
        for et in extra_tr { if !all_tr.contains(&et) { all_tr.push(et); } }
        let thru = if latest_day.is_empty() { "无日志" } else { latest_day.as_str() };
        let doc = format!("---\ntitle: \"{page_name}\"\ntype: topic\nstatus: provisional\nmemory_class: result\ntriggers: {}\ntopic_terms: {}\nevidence_through: {thru}\nevidence_sha: {sha16}\nevidence_sources: {}\ngenerated_at: {}\ngenerated_by: consolidate_topics ({lane_lbl})\nlast_change_writer: lmemory-topic-consolidator\nsource_kind: vault-evidence-merge\n---\n\n# {page_name}\n\n> 机器整合的主题档案（provisional），只用库内证据，每条带出处；证据截至 {thru}。\n\n{clean_b}\n",
            all_tr.join(";").replace(':', "："), terms.join(";"), srcs.len(), Local::now().format("%Y-%m-%dT%H:%M:%S"));
        let _ = atomic_write(&dest, doc.as_bytes());
        written_cnt += 1;
    }
    if dry_run { return json!({"topics": topics.len(), "chars": dry_chars, "writes": dry_writes}); }
    let mut o = json!({"topics": topics.len(), "written": written_cnt});
    if let Some((st, why)) = st_ov { o["status"] = json!(st); o["error"] = json!(why.chars().take(180).collect::<String>()); }
    o
}

fn validate_answer_card(q: &str, alts: &[String], a: &str, page_text: &str) -> bool {
    if q.trim().is_empty() || a.trim().is_empty() { return false; }
    let comb = if alts.is_empty() { format!("{q} {a}") } else { format!("{q} {} {a}", alts.join(" ")) };
    if secret_like_text(&comb) || !ops::unsupported_figures_in_text(a, page_text).is_empty() { return false; }
    let ptoks: HashSet<String> = tokens(page_text).into_iter().collect();
    let qtoks: Vec<String> = tokens(q).into_iter().filter(|t| t.chars().count() >= 2).collect();
    qtoks.len() >= 2 && qtoks.iter().any(|t| ptoks.contains(t))
}

fn run_answer_cards(vault: &Path, dry_run: bool, cli_opt: Option<&str>, model_opt: Option<&str>) -> Value {
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else { return json!({"pages": 0, "cards_written": 0}); };
    let _ = index::refresh(vault, &mut con, false);
    let mut targets = Vec::new();
    if let Ok(mut st) = con.prepare("SELECT rel FROM docs_meta WHERE tier IN ('rule', 'topic') AND kb_kind = '' ORDER BY rel") {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) { targets.extend(rows.flatten()); }
    }
    let (mut sha_map, mut valid_map) = (HashMap::new(), HashMap::new());
    targets.retain(|rel| {
        let Ok(bytes) = fs::read(vault.join(rel)) else { return false; };
        let txt = String::from_utf8_lossy(&bytes); let (meta, body) = split_frontmatter(&txt);
        if is_secret_page(&zones::canon(vault, rel), &meta) { return false; }
        let bsha = sha1_hex(body.trim().as_bytes(), 16);
        let fsha = sha1_hex(&bytes, 40);
        let mut v = HashSet::from([bsha.clone(), fsha[..16].into(), fsha[..12].into()]);
        sha_map.insert(rel.clone(), bsha); valid_map.insert(rel.clone(), std::mem::take(&mut v));
        true
    });
    let out_p = zones::path(vault, ANSWER_CARDS_REL);
    let (mut keep, mut fresh) = (Vec::new(), HashSet::<String>::new());
    for ln in fs::read_to_string(&out_p).unwrap_or_default().lines() {
        let Ok(c) = serde_json::from_str::<Value>(ln) else { continue; };
        let (rel, csha) = (c["rel"].as_str().unwrap_or(""), c["sha"].as_str().unwrap_or(""));
        if valid_map.get(rel).is_some_and(|s| s.contains(csha)) { fresh.insert(rel.into()); keep.push(c); }
    }
    let recheck: HashSet<String> = fs::read_to_string(state_dir().join("queries.jsonl")).unwrap_or_default().lines().rev().take(200)
        .filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|r| r["status"].as_str() == Some("bounded-literal-search-complete"))
        .filter_map(|r| r["top"].as_str().filter(|t| fresh.contains(*t)).map(String::from)).collect();
    if !recheck.is_empty() { keep.retain(|c| !c["rel"].as_str().is_some_and(|r| recheck.contains(r))); for r in &recheck { fresh.remove(r); } }
    let stale: Vec<String> = targets.iter().filter(|r| !fresh.contains(*r)).cloned().collect();
    let fmt_blk = |rel: &str| {
        let raw = redact(&fs::read_to_string(vault.join(rel)).unwrap_or_default());
        format!("### 页面路径: {rel}\n{}\n", split_frontmatter(&raw).1.trim().chars().take(3500).collect::<String>())
    };
    let head_p = "为下面每一页写 3–5 张「问答卡」（主问题 q 与答案 a 使用页面主要语言，带页面特有主语；可选 alts 数组放 1–3 条等价或跨语种同义问法；数字路径原样照抄；导航页给空数组）。只输出 JSON：{\"<页面路径>\": [{\"q\": \"...\", \"alts\": [\"...\"], \"a\": \"...\"}, ...]}\n\n";
    if dry_run {
        let ch: usize = stale.chunks(6).map(|ck| head_p.chars().count() + ck.iter().map(|r| fmt_blk(r).chars().count()).sum::<usize>()).sum();
        return json!({"would_send_pages": stale, "rechecked_pages": recheck.len(), "chars": ch, "writes": if stale.is_empty() { Vec::<&str>::new() } else { vec![ANSWER_CARDS_REL] }});
    }
    let (mut made, mut empty_cnt, mut st_ov) = (0usize, 0usize, None);
    for ck in stale.chunks(6) {
        let mut p = String::from(head_p); for r in ck { p.push_str(&fmt_blk(r)); p.push('\n'); }
        let reply = match llm::complete(Some(vault), &p, "answer_cards", cli_opt, model_opt) {
            Ok(r) => r, Err(e) => { st_ov = Some((llm_err_state(&e), e)); break; }
        };
        let parsed = extract_json_obj(&reply);
        for rel in ck {
            let Some(sha) = sha_map.get(rel) else { continue; };
            let ptxt = fs::read_to_string(vault.join(rel)).unwrap_or_default();
            let mut good = Vec::new();
            for item in parsed.get(rel).and_then(|v| v.as_array()).into_iter().flatten() {
                let (q, a) = (item["q"].as_str().unwrap_or("").trim(), item["a"].as_str().unwrap_or("").trim().chars().take(160).collect::<String>());
                let alts: Vec<String> = item["alts"].as_array().map(|ar| ar.iter().filter_map(|v| v.as_str().map(str::trim)).filter(|s| !s.is_empty() && !secret_like_text(s)).take(3).map(String::from).collect()).unwrap_or_default();
                if validate_answer_card(q, &alts, &a, &ptxt) {
                    let mut card = json!({"rel": rel, "sha": sha, "q": q, "a": a, "v": 1});
                    if !alts.is_empty() { card["alts"] = json!(alts); }
                    good.push(card); if good.len() >= 5 { break; }
                }
            }
            if good.is_empty() { keep.push(json!({"rel": rel, "sha": sha, "empty": true})); empty_cnt += 1; } else { made += good.len(); keep.extend(good); }
        }
    }
    if !stale.is_empty() && st_ov.as_ref().is_none_or(|(st, _)| *st == "failed" && made > 0) {
        let _ = atomic_write(&out_p, keep.iter().map(|c| format!("{c}\n")).collect::<String>().as_bytes());
    }
    if let Some((st, why)) = st_ov { json!({"status": st, "why": why.chars().take(160).collect::<String>(), "pages": targets.len(), "stale": stale.len(), "cards_written": made}) }
    else { json!({"pages": targets.len(), "stale": stale.len(), "rechecked_pages": recheck.len(), "cards_written": made, "pages_without_cards": empty_cnt}) }
}

fn run_hot_pass(vault: &Path, write_state: bool) -> Value {
    let (window, now) = (hot_days_window(Some(vault)), effective_today());
    let now_s = now.format("%Y-%m-%d").to_string();
    let ledger_p = state_dir().join(format!("hot-{}.json", index::legacy_vault_sha12(vault)));
    let mut data: Value = fs::read_to_string(&ledger_p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({}));
    let mut first_seen: BTreeMap<String, String> = data.get("first_seen").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let mut used_trigs: BTreeMap<String, String> = data.get("used").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let str_set = |k: &str| data[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<BTreeSet<_>>()).unwrap_or_default();
    let (before_t, before_c) = (str_set("cold"), str_set("cards_cold"));

    for row in fs::read_to_string(state_dir().join("recalled.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if row["route"].as_str() != Some("trigger") { continue; }
        let Some(pg) = row["page"].as_str() else { continue; };
        let k = format!("{}|{}", compact_norm(row["word"].as_str().unwrap_or("")), zones::canon(vault, pg));
        let ts10: String = row["ts"].as_str().unwrap_or("").chars().take(10).collect();
        let e = used_trigs.entry(k).or_default(); if ts10 > *e { *e = ts10; }
    }
    let mut live_trigs = BTreeSet::new();
    for (kind, nw, real_r) in collect_all_trigger_entries(vault) {
        if kind != "trigger" { continue; }
        let k = format!("{nw}|{}", zones::canon(vault, &real_r));
        live_trigs.insert(k.clone()); first_seen.entry(k).or_insert_with(|| now_s.clone());
    }
    first_seen.retain(|k, _| live_trigs.contains(k));
    let t_cold: Vec<String> = live_trigs.iter().filter(|k| is_idle_cold(used_trigs.get(*k).map(String::as_str).unwrap_or(""), first_seen.get(*k).map(String::as_str).unwrap_or(""), window, now)).cloned().collect();
    let (cards, cu) = (load_experience_cards(vault), load_card_usage(vault));
    let mut c_cold: Vec<String> = cards.iter().filter(|c| is_card_cold(c, &cu, window, now)).map(|c| c.id.clone()).collect();
    c_cold.sort();
    let (cs, ts): (BTreeSet<String>, BTreeSet<String>) = (c_cold.iter().cloned().collect(), t_cold.iter().cloned().collect());
    let diff = |a: &BTreeSet<String>, b: &BTreeSet<String>| a.difference(b).cloned().collect::<Vec<_>>();
    if write_state {
        data["first_seen"] = json!(&first_seen); data["used"] = json!(&used_trigs); data["cold"] = json!(&t_cold); data["cards_cold"] = json!(&c_cold); data["at"] = json!(&now_s);
        let _ = atomic_write(&ledger_p, data.to_string().as_bytes());
    }
    json!({"window": window, "cards_total": cards.len(), "triggers_total": live_trigs.len(), "cards_cold": c_cold,
        "cards_new_cold": diff(&cs, &before_c), "cards_restored": diff(&before_c, &cs),
        "triggers_cold": t_cold, "triggers_new_cold": diff(&ts, &before_t), "triggers_restored": diff(&before_t, &ts)})
}

pub fn cli_hot(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut dry, mut i) = (vault_opt.map(Path::to_path_buf), false, 0);
    while i < args.len() { match args[i].as_str() { "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; } "--dry-run" => { dry = true; i += 1; } _ => i += 1 } }
    let Some(v) = vault.or_else(|| vault_path(None)) else { eprintln!("set LMEMORY_VAULT or pass --vault"); return 2; };
    println!("{}", serde_json::to_string_pretty(&run_hot_pass(&v, !dry)).unwrap_or_default()); 0
}

fn execute_nightly_step(step: &str, vault: &Path, cli_opt: Option<&str>, model_opt: Option<&str>, dry_run: bool) -> Value {
    if !NIGHTLY_STEPS.contains(&step) { return json!({"step": step, "state": "missing", "reason": "unknown step", "seconds": 0, "model_calls": 0, "chars_sent": 0}); }
    if dry_run {
        let dry_v = |v: Value| { let ch = v["chars"].as_u64().unwrap_or(0) as usize; json!({"step": step, "state": "dry-run", "chars": ch, "est_tokens": (ch as f64 / 1.6).round() as usize, "writes": v.get("writes").cloned().unwrap_or_else(|| json!([]))}) };
        return match step {
            "import_sessions" => { let c = crate::import::load_import_state().consent; json!({"step": step, "state": "dry-run", "chars": 0, "est_tokens": 0, "writes": if c { vec!["05 时间日志/会话摘录/…"] } else { Vec::<&str>::new() }, "detail": if c { "import consented" } else { "import off" }}) }
            "import_claude_mem" => json!({"step": step, "state": "dry-run", "chars": 0, "est_tokens": 0, "writes": []}),
            "extract_guardrails" => json!({"step": step, "state": "dry-run", "chars": 0, "est_tokens": 0, "writes": ["02 经验与方法/防错规则/…"], "detail": ops::extract_guardrails_from_vault(vault, false, true, false, 0, cli_opt, model_opt)}),
            "compile_subconscious" => { let v = ops::compile_subconscious_vault(vault, true).unwrap_or_else(|_| json!({})); json!({"step": step, "state": "dry-run", "sends": "nothing (no model)", "writes": v.get("writes").cloned().unwrap_or_else(|| json!(["90 系统文件/自动化/下意识.md"]))}) }
            "learn_mentions" => json!({"step": step, "state": "dry-run", "sends": "nothing (no model)", "writes": [MENTIONS_OUT_REL]}),
            "reconsolidate" => dry_v(run_reconsolidate(vault, true, cli_opt, model_opt)),
            "consolidate_topics" => dry_v(run_consolidate_topics(vault, true, cli_opt, model_opt)),
            "answer_cards" => dry_v(run_answer_cards(vault, true, cli_opt, model_opt)),
            "skills" => dry_v(ops::run_skills_nightly(vault, true, false, cli_opt, model_opt)),
            "checkup" => json!({"step": step, "state": "dry-run", "sends": "nothing (no model)", "writes": ["90 系统文件/自动化/下意识体检.md"]}),
            "cocite" => json!({"step": step, "state": "dry-run", "sends": "nothing (no model)", "writes": ["co-citation weights in the state directory (outside the vault)"]}),
            "backup" => json!({"step": step, "state": "dry-run", "sends": "nothing (no model)", "writes": ["an encrypted archive in the backup folder, if one is set"]}),
            _ => json!({"step": step, "state": "dry-run"}),
        };
    }

    let usage_p = env::temp_dir().join(format!("lmemory-usage-{step}-{}-{}.jsonl", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    let prev = env::var("LMEMORY_USAGE_LOG").ok(); env::set_var("LMEMORY_USAGE_LOG", &usage_p);
    let t0 = Instant::now();
    let map_llm_status = |v: &Value, err_k: &str| match v["status"].as_str() {
        Some(s @ ("skipped" | "deferred")) => (s.to_string(), v[err_k].as_str().unwrap_or("").into(), None),
        Some("failed") => ("partial".into(), v[err_k].as_str().unwrap_or("").into(), None),
        _ => ("ok".into(), String::new(), None),
    };
    let (state, reason, extra_skill) = match step {
        "import_sessions" => if !crate::import::load_import_state().consent { ("off".into(), "会话导入没开（lmemory import --consent 开启）".into(), None) } else {
            let mut a = vec!["--nightly".to_string()];
            if let Some(c) = cli_opt { a.extend(["--cli".into(), c.into()]); }
            if let Some(m) = model_opt { a.extend(["--model".into(), m.into()]); }
            let rc = crate::import::cli_import(Some(vault), &a);
            if rc != 0 { ("failed".into(), format!("rc={rc}"), None) } else { ("ok".into(), String::new(), None) }
        },
        "import_claude_mem" => {
            let cons = fs::read_to_string(state_dir().join("import-claude-mem.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v["consent"].as_bool()).unwrap_or(false);
            let db_p = env::var("LMEMORY_CLAUDE_MEM_DB").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| crate::config::home_dir().join(".claude-mem/claude-mem.db"));
            if !cons || !db_p.is_file() { ("off".into(), "claude-mem 导入没开，或本机没有 claude-mem".into(), None) }
            else { let rc = crate::import::cli_import_claude_mem(Some(vault), &["--nightly".into()]); if rc != 0 { ("failed".into(), format!("rc={rc}"), None) } else { ("ok".into(), String::new(), None) } }
        }
        "extract_guardrails" => {
            let r = ops::extract_guardrails_from_vault(vault, false, false, true, 0, cli_opt, model_opt);
            let (c, m, s, fb, cd) = (r["created"].as_u64().unwrap_or(0), r["merged"].as_u64().unwrap_or(0), r["superseded"].as_u64().unwrap_or(0), r["llm_failed_batches"].as_u64().unwrap_or(0), r["candidates"].as_u64().unwrap_or(0));
            let st = if fb == 0 || c + m + s > 0 { if fb == 0 { "ok" } else { "partial" } } else if cd > 0 { "failed" } else { "ok" };
            (st.into(), if fb > 0 { format!("created={c}, merged={m}, superseded={s}, failed_batches={fb}") } else { format!("created={c}, merged={m}, superseded={s}") }, None)
        }
        "compile_subconscious" => match ops::compile_subconscious_vault(vault, false) { Ok(_) => ("ok".into(), String::new(), None), Err(e) => ("failed".into(), e, None) },
        "learn_mentions" => { let v = run_learn_mentions(vault, false); if v["learning"].as_str() == Some("off") && v["events"].as_u64() == Some(0) { ("off".into(), "学说法没开（LMEMORY_RECALL_LEARN=1 开启）".into(), None) } else { ("ok".into(), String::new(), None) } }
        "reconsolidate" => map_llm_status(&run_reconsolidate(vault, false, cli_opt, model_opt), "why"),
        "consolidate_topics" => map_llm_status(&run_consolidate_topics(vault, false, cli_opt, model_opt), "error"),
        "answer_cards" => map_llm_status(&run_answer_cards(vault, false, cli_opt, model_opt), "why"),
        "skills" => {
            let row = ops::run_skills_nightly(vault, false, false, cli_opt, model_opt);
            if row["skills"].as_str() == Some("off") { ("off".into(), "技能没开（LMEMORY_SKILLS=1 开启）".into(), Some(row)) }
            else {
                let (d, w) = (row["drafting"].as_str().unwrap_or(""), row["why"].as_str().unwrap_or(""));
                match d { "failed" => ("partial".into(), format!("技能起草的模型调用失败：{w}"), Some(row)), "deferred" | "skipped" => (d.into(), format!("技能起草：{w}"), Some(row)), _ => ("ok".into(), String::new(), Some(row)) }
            }
        }
        "checkup" => { let rc = ops::cli_checkup(Some(vault), &[]); if rc != 0 { ("failed".into(), format!("rc={rc}"), None) } else { ("ok".into(), String::new(), None) } }
        "cocite" => { let rc = ops::cli_cocite(Some(vault), &[]); if rc != 0 { ("failed".into(), format!("rc={rc}"), None) } else { ("ok".into(), String::new(), None) } }
        "backup" => if ops::backup_status_summary() == "off" { ("off".into(), "备份没开（lmemory backup init --dir <文件夹> 开启）".into(), None) }
            else if ops::cli_backup(Some(vault), &["run".into()]) != 0 { ("failed".into(), "备份执行失败".into(), None) } else { ("ok".into(), String::new(), None) },
        _ => ("ok".into(), String::new(), None),
    };
    let secs = t0.elapsed().as_secs();
    match prev { Some(v) => env::set_var("LMEMORY_USAGE_LOG", v), None => env::remove_var("LMEMORY_USAGE_LOG") }
    let (mut calls, mut chars_s, mut tok_tot, mut has_tok) = (0usize, 0usize, 0u64, false);
    for row in fs::read_to_string(&usage_p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        calls += 1; chars_s += row["chars_in"].as_u64().unwrap_or(0) as usize;
        if let Some(ti) = row["tokens_in"].as_u64() { has_tok = true; tok_tot += ti + row["tokens_out"].as_u64().unwrap_or(0); }
    }
    let _ = fs::remove_file(&usage_p);
    let mut o = serde_json::Map::from_iter([("step".into(), json!(step)), ("state".into(), json!(state)), ("reason".into(), json!(reason)), ("seconds".into(), json!(secs)), ("model_calls".into(), json!(calls)), ("chars_sent".into(), json!(chars_s))]);
    if has_tok { o.insert("tokens".into(), json!(tok_tot)); }
    if let Some(sk) = extra_skill { o.insert("skills".into(), sk); }
    Value::Object(o)
}

fn write_nightly_report(vault: &Path, results: &[Value], state: &str, lane_name: &str, at: &str) {
    let mut lines = vec![
        "---".into(), "title: 夜间维护".into(), "status: generated".into(), format!("nightly_at: {at}"), format!("nightly: {state}"), format!("lane: {lane_name}"), "---".into(), String::new(),
        "# 夜间维护".into(), String::new(), "机器生成，每晚覆盖。只记元数据（步骤、结果、调用次数、发出的字数），不记内容。".into(), String::new(),
        format!("结果：**{state}**（通道：{lane_name}）"), String::new(),
        format!("借用已登录的 agent 命令行（订阅额度）：{}，今天 {} / {} 次，每次见 `{}`。", if llm::host_cli_on() { "on" } else { "off (LMEMORY_HOST_CLI=0)" }, llm::host_calls_today(), llm::host_cli_max(), llm::HOST_LOG_PAGE),
        String::new(),
    ];
    if lane_name == "none" { lines.extend([format!("没有可用的模型通道（没有 API key，也没找到已登录的 agent 命令行），这些功能没开：{}。召回、纠错捕获、经验摘要、agent 自己写卡和笔记照常。", llm::NEEDS_MODEL.join("、")), String::new()]); }
    let dups = experience_near_duplicates(vault);
    if !dups.is_empty() {
        lines.extend(["经验卡可能重复（通用说法用词大半相同；要合并就留一张、另一张标 `status: retired`，这里不自动删）：".into(), String::new()]);
        lines.extend(dups.into_iter().take(10).map(|(ia, ra, ib, rb, s)| format!("- 〔{ia}〕[[{}]] ≈ 〔{ib}〕[[{}]]（{s}）", ra.trim_end_matches(".md"), rb.trim_end_matches(".md"))));
        lines.push(String::new());
    }
    if let Some(sk) = results.iter().find(|r| r["step"].as_str() == Some("skills")).and_then(|r| r.get("skills")) { lines.extend(skill_report_lines(sk)); }
    if kb::kb_auto_on(vault) {
        if let Ok(con) = index::connect(&index::cache_path(vault)) {
            let ac: i64 = con.query_row("SELECT COUNT(*) FROM docs_meta WHERE kb_kind = 'auto'", [], |r| r.get(0)).unwrap_or(0);
            if ac > 0 { lines.extend([format!("自动认出的参考资料（别人写的文章、剪藏、译稿，不算你定过的事）：共 {ac} 页。认错了就 `lmemory kb mine 页面或文件夹`。"), String::new()]); }
        }
    }
    let hr = run_hot_pass(vault, true);
    if let Some(w) = hr["window"].as_i64() {
        let al = |k: &str| hr[k].as_array().map_or(0, Vec::len);
        lines.extend([format!("冷热（{w} 天没被用到就排到同类后面，不删、不改页面；规则页、纠错页、别名表不受影响）：经验卡 {}/{} 张是冷的（本次新降 {}、恢复 {}），钩子触发词 {}/{} 条是冷的（本次新降 {}、恢复 {}）。",
            al("cards_cold"), hr["cards_total"].as_u64().unwrap_or(0), al("cards_new_cold"), al("cards_restored"),
            al("triggers_cold"), hr["triggers_total"].as_u64().unwrap_or(0), al("triggers_new_cold"), al("triggers_restored")), String::new()]);
    } else { lines.extend(["冷热：关着（`lmemory-settings.psv` 里 `hot_days|off`）。".into(), String::new()]); }
    lines.extend(["| 步骤 | 结果 | 模型调用 / 发出 | 秒 | 原因 |".into(), "|---|---|---|---|---|".into()]);
    for r in results {
        let tok_s = r["tokens"].as_u64().map(|t| format!(" / {t} tokens")).unwrap_or_default();
        lines.push(format!("| {} | {} | {} 次 / {} 字{tok_s} | {} | {} |", r["step"].as_str().unwrap_or(""), r["state"].as_str().unwrap_or(""),
            r["model_calls"].as_u64().unwrap_or(0), r["chars_sent"].as_u64().unwrap_or(0), r["seconds"].as_u64().unwrap_or(0), r["reason"].as_str().unwrap_or("").replace('|', "／")));
    }
    lines.extend([String::new(), "发出的内容：规则页 / 主题页全文（问答卡）、主题证据（主题档案）、路由器没答好的查询原文（夜间学习）；开了会话导入并选了提炼时，还有昨天会话的脱敏摘录。`LMEMORY_NIGHTLY=0` 关掉；`lmemory nightly --dry-run` 先看会发什么。".into(), String::new()]);
    let _ = atomic_write(&zones::path(vault, REPORT_REL), lines.join("\n").as_bytes());
}

pub fn cli_nightly(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut cli_o, mut mod_o, mut steps_a, mut dry, mut i) = (vault_opt.map(Path::to_path_buf), None, None, None, false, 0);
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--cli" if i + 1 < args.len() => { cli_o = Some(args[i + 1].clone()); i += 2; }
            "--model" if i + 1 < args.len() => { mod_o = Some(args[i + 1].clone()); i += 2; }
            "--steps" if i + 1 < args.len() => { steps_a = Some(args[i + 1].clone()); i += 2; }
            s if s.starts_with("--steps=") => { steps_a = Some(s["--steps=".len()..].into()); i += 1; }
            "--dry-run" => { dry = true; i += 1; }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else { eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault"); return 2; };
    if let Some(ref c) = cli_o { env::set_var("LMEMORY_LEARN_CLI", c); }
    if let Some(ref m) = mod_o { env::set_var("LMEMORY_LEARN_MODEL", m); }
    let (_, lane_name) = llm::has_model_lane(Some(&v));
    let req: Vec<String> = steps_a.as_ref().map(|r| r.split(',').map(|s| s.trim().to_lowercase().replace('-', "_")).filter(|s| !s.is_empty()).collect()).unwrap_or_else(|| NIGHTLY_STEPS.iter().map(|s| s.to_string()).collect());
    let hp = zones::path(&v, HEALTH_REL);
    if !dry { patch_health_frontmatter(&hp, &[("nightly", "running".into()), ("nightly_at", Local::now().format("%Y-%m-%dT%H:%M:%S").to_string())]); }
    let results: Vec<Value> = req.iter().map(|s| execute_nightly_step(s, &v, cli_o.as_deref(), mod_o.as_deref(), dry)).collect();
    if dry {
        let tc: usize = results.iter().map(|r| r["chars"].as_u64().unwrap_or(0) as usize).sum();
        println!("{}", serde_json::to_string_pretty(&json!({"lane": lane_name, "est_tokens_total": (tc as f64 / 1.6).round() as usize, "steps": results})).unwrap_or_default());
        return 0;
    }
    let (mut has_fail, mut has_deg, mut has_skip) = (false, false, false);
    for r in &results { match r["state"].as_str().unwrap_or("ok") { "failed" | "missing" => has_fail = true, "ok" | "off" => {} "skipped" | "deferred" => has_skip = true, _ => has_deg = true } }
    let state = if has_fail { "failed" } else if has_deg { "degraded" } else if has_skip { "skipped" } else { "ok" };
    let at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    write_nightly_report(&v, &results, state, &lane_name, &at);
    let mut hf = vec![("nightly", state.into()), ("nightly_at", at.clone())];
    if state == "ok" && req.len() == NIGHTLY_STEPS.len() && req.iter().zip(NIGHTLY_STEPS).all(|(a, b)| a == b) { hf.push(("nightly_last_ok_at", at)); }
    patch_health_frontmatter(&hp, &hf);
    let msg = match state {
        "skipped" => Some("夜间整理有步骤跳过或延期，原因见知识库「夜间维护」。 / Some nightly steps were skipped or deferred. See 夜间维护 in the vault."),
        "failed" => Some("今晚的夜间整理出错了，原因在知识库「90 系统文件/自动化/夜间维护」。 / Nightly upkeep failed; see 夜间维护 in the vault."),
        "degraded" => Some("夜间整理有步骤部分失败，原因见知识库「夜间维护」。 / Nightly upkeep partially failed. See 夜间维护 in the vault."),
        _ => None,
    };
    if let Some(m) = msg { send_desktop_notification(m, &format!("nightly-{state}")); }
    println!("{}", json!({"nightly": state, "lane": lane_name, "steps": results}));
    if matches!(state, "failed" | "degraded") { 1 } else { 0 }
}

fn is_day_sealed(vault: &Path, day: NaiveDate) -> bool {
    let mdir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string());
    let dd = day.format("%d").to_string();
    fs::read_dir(mdir).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file()).any(|p| {
        let fn_ = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let low = fn_.to_lowercase();
        DAY_NOTE_RE.captures(&fn_).is_some_and(|c| &c[1] == dd) && !low.contains("待总结") && !low.contains("to-summarize") && !low.contains("to_summarize")
            && fs::read_to_string(&p).ok().is_some_and(|r| { let (m, b) = split_frontmatter(&r); m.get("status").map(|s| s.to_lowercase().replace('_', "-")).as_deref() != Some("to-summarize") && !b.trim().is_empty() })
    })
}

fn write_pending_daily_stub(vault: &Path, day: NaiveDate, reason: &str) {
    if is_day_sealed(vault, day) { return; }
    let mdir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string()); let _ = fs::create_dir_all(&mdir);
    let (dd, ymd) = (day.format("%d").to_string(), day.format("%Y-%m-%d").to_string());
    let _ = atomic_write(&mdir.join(format!("{dd}｜待总结.md")), format!("---\ntitle: \"{ymd} 待总结\"\nstatus: to-summarize\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 待总结\n\n- 封账暂未完成：{reason}\n").as_bytes());
}

fn try_seal_day_with_model(vault: &Path, day: NaiveDate, cli_opt: Option<&str>, model_opt: Option<&str>) -> Result<(), String> {
    if is_day_sealed(vault, day) { return Ok(()); }
    let (ymd, dd) = (day.format("%Y-%m-%d").to_string(), day.format("%d").to_string());
    let mut files: Vec<PathBuf> = fs::read_dir(zones::path(vault, "05 时间日志/会话摘录")).ok().into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.file_name().is_some_and(|n| { let s = n.to_string_lossy(); s.starts_with(&ymd) && s.ends_with(".md") })).collect();
    files.sort();
    let snips: Vec<String> = files.into_iter().take(12).filter_map(|f| {
        let raw = fs::read_to_string(&f).ok()?;
        let rel = f.strip_prefix(vault).ok()?.to_string_lossy().replace('\\', "/");
        let cut: String = split_frontmatter(&redact(&raw)).1.trim().chars().take(1800).collect();
        (!cut.is_empty()).then(|| format!("### {rel}\n{cut}"))
    }).collect();
    let mdir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string()); let _ = fs::create_dir_all(&mdir);
    if snips.is_empty() {
        atomic_write(&mdir.join(format!("{dd}｜每日记录.md")), format!("---\ntitle: \"{ymd} 每日记录\"\ntype: daily-log\nstatus: active\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 每日记录\n\n- 当日无新增会话摘录或变更记录。\n").as_bytes()).map_err(|e| e.to_string())?;
        return Ok(());
    }
    let summary = llm::complete(Some(vault), &format!("请根据以下 {ymd} 的真实会话摘录与笔记，写一份简明准确的每日封账总结（Markdown 正文，包含「## 今日定下的事」与「## 进展与记录」，每条带 [[来源路径去掉.md]]，不编造未出现的内容）：\n\n{}", snips.join("\n\n")), "daily_evolution", cli_opt, model_opt)?;
    atomic_write(&mdir.join(format!("{dd}｜每日总结.md")), format!("---\ntitle: \"{ymd} 每日总结\"\ntype: daily-log\nstatus: active\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 每日总结\n\n{}\n", summary.trim()).as_bytes()).map_err(|e| e.to_string())?;
    let stub = mdir.join(format!("{dd}｜待总结.md")); if stub.is_file() { let _ = fs::remove_file(stub); }
    Ok(())
}

pub fn cli_daily_evolution(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut dry, mut cli_o, mut mod_o, mut i) = (vault_opt.map(Path::to_path_buf), false, None, None, 0);
    while i < args.len() {
        match args[i].as_str() { "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; } "--cli" if i + 1 < args.len() => { cli_o = Some(args[i + 1].clone()); i += 2; } "--model" if i + 1 < args.len() => { mod_o = Some(args[i + 1].clone()); i += 2; } "--dry-run" => { dry = true; i += 1; } _ => i += 1 }
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else { eprintln!("Lmemory: LMEMORY_VAULT (or OBSIDIAN_VAULT) is not set. Timer on; distill skipped."); return 0; };
    if !v.is_dir() { eprintln!("Lmemory: vault directory does not exist: {}", v.display()); return 1; }
    llm::move_page_keys(&v);
    let ((has_lane, lane_desc), tday) = (llm::has_model_lane(Some(&v)), effective_today() - ChronoDuration::days(1));
    if dry {
        println!("{}", json!({"key_page": zones::path(&v, "90 系统文件/自动化/自进化钥匙.md").display().to_string(), "key": if has_lane { "present" } else { "missing" }, "writer": if has_lane { "present" } else { "missing" }, "lane": lane_desc, "target_day": tday.format("%Y-%m-%d").to_string(), "already_sealed": is_day_sealed(&v, tday)}));
        let mut na = vec!["--dry-run".into()];
        if let Some(ref c) = cli_o { na.extend(["--cli".into(), c.clone()]); }
        if let Some(ref m) = mod_o { na.extend(["--model".into(), m.clone()]); }
        let _ = cli_nightly(Some(&v), &na); return 0;
    }
    let hp = zones::path(&v, HEALTH_REL);
    let st_v = if has_lane { "present" } else { "missing" }.to_string();
    patch_health_frontmatter(&hp, &[("self_evolution_key", st_v.clone()), ("lmemory_writer", st_v)]);
    let mut rc = 0;
    if !is_day_sealed(&v, tday) {
        if !has_lane {
            let pk = llm::pending_key_names();
            send_desktop_notification(&if pk.is_empty() { "昨天没有封账：没有可用的模型。登录一个 AI 编程工具（如 Claude Code），或把 API key 贴到知识库的「自进化钥匙」页。".into() } else { format!("你贴的 key 认不出是哪家服务，还没生效：打开 {}，把 {} 改成对应的名字。", keys_file().display(), pk[0]) }, "no-writer");
            write_pending_daily_stub(&v, tday, "no callable model lane configured");
        } else if let Err(e) = try_seal_day_with_model(&v, tday, cli_o.as_deref(), mod_o.as_deref()) {
            write_pending_daily_stub(&v, tday, &e); if !e.starts_with("skipped:") && !e.starts_with("deferred:") { rc = 1; }
        }
    }
    let sealed = is_day_sealed(&v, tday);
    let sst = if sealed { "sealed" } else if rc != 0 { "failed" } else { "deferred" };
    let ymd = tday.format("%Y-%m-%d").to_string();
    let mut sf = vec![("daily_seal_status", sst.into()), ("daily_seal_target", ymd.clone()), ("daily_seal_at", Local::now().format("%Y-%m-%dT%H:%M:%S").to_string())];
    if sealed { sf.push(("daily_seal_last_ok", ymd.clone())); }
    patch_health_frontmatter(&hp, &sf);
    eprintln!("Lmemory: daily seal {sst} for {ymd}.");
    if env_flag_on("LMEMORY_NIGHTLY", true) {
        let mut na = Vec::new();
        if let Some(c) = cli_o { na.extend(["--cli".into(), c]); }
        if let Some(m) = mod_o { na.extend(["--model".into(), m]); }
        let nrc = cli_nightly(Some(&v), &na);
        if nrc != 0 { eprintln!("Lmemory: nightly runner failed (rc={nrc})"); if rc == 0 { rc = nrc; } }
    }
    rc
}

fn alias_words_of(title: &str, meta_terms: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in std::iter::once(title).chain(TITLE_SPLIT_RE.split(title)).chain(meta_terms.split(&[';', '；', ',', '，'][..])) {
        let w = raw.nfkc().collect::<String>().trim().trim_matches(&['#', '*', '`', '"', '\''][..]).to_string();
        let (cnt, cap) = (w.chars().count(), if has_cjk(&w) { 12 } else { 24 });
        if (2..=cap).contains(&cnt) && !w.chars().all(|c| c.is_ascii_digit()) && !DATE_ONLY_RE.is_match(&w) && !matches!(w.to_lowercase().as_str(), "md" | "readme" | "index") && !out.contains(&w) { out.push(w); }
    }
    out
}

fn filter_free_aliases(cands: &[String], rel: &str, rows: &[canonical::AliasRow], taken: &HashSet<String>, vault: &Path) -> Vec<String> {
    cands.iter().filter(|a| {
        let n = compact_norm(a);
        !n.is_empty() && !taken.contains(&n) && matches!(canonical::try_lock(vault, a, rows), Ok(None) | Ok(Some(_)) if !matches!(canonical::try_lock(vault, a, rows), Ok(Some(ref h)) if h.rel != rel))
    }).cloned().collect()
}

pub fn cli_propose_aliases(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut limit, mut use_model, mut apply_flag, mut out_ov, mut i) = (vault_opt.map(Path::to_path_buf), 40usize, false, false, None, 0);
    while i < args.len() {
        match args[i].as_str() { "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; } "--limit" if i + 1 < args.len() => { limit = args[i + 1].parse().unwrap_or(40); i += 2; } "--model" => { use_model = true; i += 1; } "--apply" => { apply_flag = true; i += 1; } "--out" if i + 1 < args.len() => { out_ov = Some(expand_tilde(&args[i + 1])); i += 2; } _ => i += 1 }
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else { eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault"); return 2; };
    let ((table_p, table_exists), chk_p) = (canonical::map_path_for(&v), out_ov.unwrap_or_else(|| zones::path(&v, ALIAS_CHECKLIST_REL)));
    if apply_flag {
        if !chk_p.is_file() || !table_exists || !table_p.is_file() { println!("{}", serde_json::to_string_pretty(&json!({"applied": 0, "reason": "no checklist or no alias table"})).unwrap_or_default()); return 0; }
        let lock_p = table_p.parent().unwrap_or(&v).join("canonical_sources.lock.json");
        if lock_p.is_file() { println!("{}", serde_json::to_string_pretty(&json!({"applied": 0, "reason": format!("alias table is locked by another writer: {}", lock_p.display())})).unwrap_or_default()); return 0; }
        let mut rows = canonical::load_rows(&v);
        let (mut taken, mut uids): (HashSet<String>, HashSet<String>) = (rows.iter().flat_map(|r| r.aliases.iter().map(|a| compact_norm(a))).collect(), rows.iter().map(|r| r.id.clone()).collect());
        let (mut added, mut refused, mut rest) = (Vec::new(), Vec::new(), Vec::new());
        for line in fs::read_to_string(&chk_p).unwrap_or_default().lines() {
            let Some(c) = CHECKLIST_ROW_RE.captures(line).filter(|c| &c[1] != " ") else { rest.push(line.to_string()); continue; };
            let parts: Vec<&str> = c[2].splitn(4, '|').collect();
            if parts.len() < 4 { rest.push(line.to_string()); continue; }
            let (cid, aliases, rel, anc) = (parts[0].trim().to_string(), parts[1].split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>(), parts[2].trim().to_string(), parts[3].trim().to_string());
            let real_r = zones::real(&v, &rel);
            let why = if !v.join(&real_r).is_file() && !v.join(&rel).is_file() { "page missing".into() }
                else if uids.contains(&cid) { format!("id {cid} taken") }
                else { let free = filter_free_aliases(&aliases, &real_r, &rows, &taken, &v); if free == aliases { String::new() } else { format!("alias taken or would lock another page: {}", aliases.iter().filter(|a| !free.contains(a)).cloned().collect::<Vec<_>>().join(";")) } };
            if !why.is_empty() { refused.push(json!({"row": &c[2], "why": why})); rest.push(line.to_string()); continue; }
            added.push(format!("{cid}|{}|{rel}|{anc}", aliases.join(";")));
            taken.extend(aliases.iter().map(|a| compact_norm(a))); uids.insert(cid.clone());
            rows.push(canonical::AliasRow { id: cid, aliases, rel: real_r, anchor: anc });
        }
        if !added.is_empty() {
            let cur = fs::read_to_string(&table_p).unwrap_or_default();
            let _ = atomic_write(&table_p, format!("{cur}{}{}\n", if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" }, added.join("\n")).as_bytes());
            let _ = atomic_write(&chk_p, format!("{}\n", rest.join("\n")).as_bytes());
        }
        println!("{}", serde_json::to_string_pretty(&json!({"applied": added.len(), "rows": added, "refused": refused, "table": table_p.display().to_string()})).unwrap_or_default());
        return 0;
    }

    let rows = if table_exists { canonical::load_rows(&v) } else { Vec::new() };
    let (locked, taken): (HashSet<String>, HashSet<String>) = (rows.iter().map(|r| r.rel.clone()).collect(), rows.iter().flat_map(|r| r.aliases.iter().map(|a| compact_norm(a))).collect());
    let mut demand = HashMap::new();
    for row in fs::read_to_string(state_dir().join("queries.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if row["status"].as_str() != Some("canonical-match") { if let Some(t) = row["top"].as_str() { *demand.entry(t.to_string()).or_insert(0usize) += 1; } }
    }
    let Ok(mut con) = index::connect(&index::cache_path(&v)) else { eprintln!("failed to open recall index"); return 1; };
    let _ = index::refresh(&v, &mut con, false);
    let mut pages = Vec::new();
    if let Ok(mut st) = con.prepare("SELECT rel, tier, status, how FROM docs_meta WHERE tier IN ('rule', 'topic') AND kb_kind = ''") {
        if let Ok(qrows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))) {
            for (rel, tier, status, how) in qrows.flatten() {
                if !locked.contains(&rel) && !DEAD_STATUSES.contains(&status.as_str()) && fs::read_to_string(v.join(&rel)).ok().is_some_and(|raw| !is_secret_page(&zones::canon(&v, &rel), &split_frontmatter(&raw).0)) {
                    pages.push((rel, tier, status, how));
                }
            }
        }
    }
    pages.sort_by(|a, b| demand.get(&b.0).copied().unwrap_or(0).cmp(&demand.get(&a.0).copied().unwrap_or(0)).then_with(|| (a.1 != "rule").cmp(&(b.1 != "rule"))).then_with(|| a.0.cmp(&b.0)));
    pages.truncate(limit);
    let mut model_map: HashMap<String, Vec<String>> = HashMap::new();
    if use_model && !pages.is_empty() {
        for ck in pages.chunks(20) {
            let mut pr = String::from("给下面每一页想 2–4 个「锁名词」（2–8 个字的短名词，不要句子和泛词）。只输出 JSON：{\"<页面路径>\": [\"名词\", ...]}\n\n");
            for (rel, _, _, _) in ck { if let Ok(r) = fs::read_to_string(v.join(rel)) { pr.push_str(&format!("### {rel}\n{}\n", split_frontmatter(&redact(&r)).1.trim().chars().take(600).collect::<String>())); } }
            if let Ok(rep) = llm::complete(Some(&v), &pr, "propose_aliases", None, None) {
                if let Some(obj) = extract_json_obj(&rep).as_object() {
                    for (k, av) in obj { if let Some(arr) = av.as_array() { model_map.insert(k.clone(), arr.iter().filter_map(|x| x.as_str().map(String::from)).collect()); } }
                }
            }
        }
    }
    let max_qid: usize = rows.iter().filter_map(|r| r.id.strip_prefix('Q').and_then(|n| n.parse().ok())).max().unwrap_or(0);
    let (mut pnorms, mut drafts) = (HashSet::new(), Vec::new());
    for (rel, tier, _, how) in &pages {
        let meta = split_frontmatter(&fs::read_to_string(v.join(rel)).unwrap_or_default()).0;
        let title = meta.get("title").cloned().unwrap_or_else(|| Path::new(rel).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        let terms = meta.get("topic_terms").or_else(|| meta.get("aliases")).cloned().unwrap_or_default();
        let mut raw_c = model_map.remove(rel).unwrap_or_default();
        for w in alias_words_of(&title, &terms) { if !raw_c.contains(&w) { raw_c.push(w); } }
        let filt: Vec<String> = filter_free_aliases(&raw_c, rel, &rows, &taken, &v).into_iter().filter(|c| { let n = compact_norm(c); !n.is_empty() && pnorms.insert(n) }).take(5).collect();
        if !filt.is_empty() { drafts.push((rel.clone(), tier.clone(), demand.get(rel).copied().unwrap_or(0), filt, (if how.is_empty() { &title } else { how }).replace('|', "／").chars().take(40).collect::<String>())); }
    }
    let mut lines = vec!["---".into(), "title: 别名候选".into(), "status: generated".into(), format!("table: {}", table_p.display()), "---".into(), String::new(), "# 别名候选".into(), String::new(), "机器起草，**不会自动进别名表**。把要的行改成 `- [x]`，可以先删改名词，然后运行 `lmemory propose-aliases --apply`：勾过的行再核一遍后追加进别名表。".into(), String::new()];
    for (idx, (rel, tier, n, cands, anc)) in drafts.iter().enumerate() { lines.push(format!("<!-- {tier}，需求 {n} 次 -->")); lines.push(format!("- [ ] Q{:02}|{}|{rel}|{anc}", max_qid + idx + 1, cands.join(";"))); }
    lines.push(String::new());
    let _ = atomic_write(&chk_p, lines.join("\n").as_bytes());
    println!("{}", json!({"checklist": chk_p.display().to_string(), "pages": drafts.len()})); 0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*CLAUSE_SPLIT_RE, &*WORD_RUN_RE, &*LOG_PATH_RE, &*WIKILINK_FULL_RE, &*DAY_NOTE_RE, &*CHECKLIST_ROW_RE, &*TITLE_SPLIT_RE, &*DATE_ONLY_RE] { let _ = re.as_str(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_card_rejects_secret_in_alts_and_allows_multilingual_aliases() {
        let page = "每天 00:05 自动执行日志封账与状态校验。";
        assert!(!validate_answer_card("什么时候日志封账？", &["sk-1234567890abcdef".to_string()], "每天 00:05。", page));
        assert!(validate_answer_card("什么时候日志封账？", &["When does daily sealing run?".to_string()], "每天 00:05。", page));
        let aliases = alias_words_of("데이터베이스백업규칙｜Café-München-Setup", "");
        assert!(aliases.iter().any(|a| a == "Café-München-Setup"));
        assert!(aliases.iter().any(|a| a == "데이터베이스백업규칙"));
    }
}
