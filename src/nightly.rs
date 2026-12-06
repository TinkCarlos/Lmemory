use crate::canonical;
use crate::config::{
    atomic_write, env_flag_on, expand_tilde, keys_file, state_dir, vault_path,
};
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
use crate::tokenize::{
    compact_norm, has_cjk, is_cjk, tokens, EN_STOP, LEXICON_CONTENT_ZH, LEXICON_GENERIC_ZH,
    ZH_QUERY_STOP,
};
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
    "import_sessions",
    "import_claude_mem",
    "extract_guardrails",
    "compile_subconscious",
    "learn_mentions",
    "reconsolidate",
    "consolidate_topics",
    "answer_cards",
    "skills",
    "checkup",
    "cocite",
    "backup",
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

static CLAUSE_SPLIT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"[，。！？；：、,!?;:()（）\[\]「」『』"'“”‘’<>《》\n]+"#).unwrap());
static WORD_RUN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[\u3400-\u9fff]+|[A-Za-z0-9][A-Za-z0-9.+#_%-]*").unwrap());
static LOG_PATH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^05 时间日志/(\d{4}-\d{2})/(\d{2})[|｜]").unwrap());
static WIKILINK_FULL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[\[([^\]|#\n]+)(#[^\]|\n]*)?(\|[^\]\n]*)?\]\]").unwrap());
static DAY_NOTE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(\d{2})[|｜](.+)\.md$").unwrap());
static CHECKLIST_ROW_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^- \[([ xX])\] (Q\d+\|[^|]*\|[^|]+\|.*)$").unwrap());
static TITLE_SPLIT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[｜|/、，,；;：:（）()\[\]【】「」—–]+|\s+-\s+").unwrap());
static DATE_ONLY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\d{4}-\d{2}(-\d{2})?$").unwrap());

// ============================================================================
// Desktop Notifications (`notify.py`)
// ============================================================================

fn notify_once_today(kind: &str) -> bool {
    let p = state_dir().join(format!("notified-{kind}"));
    let today = Local::now().format("%Y-%m-%d").to_string();
    if fs::read_to_string(&p)
        .ok()
        .map_or(false, |s| s.trim() == today)
    {
        return false;
    }
    let _ = atomic_write(&p, today.as_bytes());
    true
}

pub(crate) fn send_desktop_notification(text: &str, kind: &str) -> bool {
    if !env_flag_on("LMEMORY_NOTIFY", true) || !notify_once_today(kind) {
        return false;
    }
    if cfg!(target_os = "macos") {
        let esc = text.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!("display notification \"{esc}\" with title \"{NOTIFY_TITLE}\"");
        return Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_or(false, |s| s.success());
    }
    if cfg!(target_os = "windows") {
        let ps = "Add-Type -AssemblyName System.Windows.Forms; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.BalloonTipTitle = $env:LMEMORY_NOTE_TITLE; $n.BalloonTipText = $env:LMEMORY_NOTE_TEXT; $n.Visible = $true; $n.ShowBalloonTip(10000); Start-Sleep 11; $n.Dispose()";
        return Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", ps])
            .env("LMEMORY_NOTE_TITLE", NOTIFY_TITLE)
            .env("LMEMORY_NOTE_TEXT", text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
    }
    Command::new("notify-send")
        .arg(NOTIFY_TITLE)
        .arg(text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(false, |s| s.success())
}

fn patch_health_frontmatter(health_path: &Path, fields: &[(&str, String)]) {
    if !health_path.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(health_path) else {
        return;
    };
    let (existing_meta, _) = split_frontmatter(&raw);
    let mut adjusted: Vec<(&str, String)> = Vec::with_capacity(fields.len());
    for (k, v) in fields {
        let mut val = v.clone();
        if matches!(*k, "daily_seal_last_ok" | "nightly_last_ok_at") {
            if let Some(prev) = existing_meta.get(*k) {
                if prev.trim() > val.as_str() {
                    val = prev.trim().to_string();
                }
            }
        }
        adjusted.push((*k, val));
    }
    let updated = set_frontmatter_fields(&raw, &adjusted);
    let _ = atomic_write(health_path, updated.as_bytes());
}

// ============================================================================
// Step 4: `learn_mentions` (`learn_mentions.py`)
// ============================================================================

fn mention_word_weight(w: &str) -> i32 {
    let fn_zh: &[char] = &[
        '的', '了', '着', '过', '地', '得', '吗', '呢', '吧', '啊', '么', '呀', '嘛', '我', '你',
        '他', '她', '它', '们', '是', '在', '有', '和', '与', '及', '就', '都', '也', '还', '又',
        '要', '会', '能', '可', '把', '被', '给', '让', '对', '这', '那', '哪', '个', '些', '一',
        '不', '没', '很', '太', '再', '才',
    ];
    if w.chars().all(is_cjk) {
        let cnt = w.chars().count();
        if cnt < 2 || w.chars().any(|c| fn_zh.contains(&c)) || ZH_QUERY_STOP.contains(w) {
            return 0;
        }
        if cnt == 2 {
            if LEXICON_GENERIC_ZH.contains(w) {
                return 0;
            }
            if LEXICON_CONTENT_ZH.contains(w) {
                return 1;
            }
        }
        return 2;
    }
    let low = w.to_lowercase();
    let digit_cnt = low.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_cnt >= 2 {
        return 2;
    }
    if w.len() >= 2
        && (w.chars().all(|c| !c.is_ascii_lowercase())
            || w.contains(&['-', '_', '.', '+', '#'][..]))
    {
        return 2;
    }
    if EN_STOP.contains(low.as_str()) || low.len() < 4 {
        0
    } else {
        1
    }
}

fn segment_zh_run(run: &str) -> Vec<String> {
    let fn_zh: &[char] = &[
        '的', '了', '着', '过', '地', '得', '吗', '呢', '吧', '啊', '么', '呀', '嘛', '我', '你',
        '他', '她', '它', '们', '是', '在', '有', '和', '与', '及', '就', '都', '也', '还', '又',
        '要', '会', '能', '可', '把', '被', '给', '让', '对', '这', '那', '哪', '个', '些', '一',
        '不', '没', '很', '太', '再', '才',
    ];
    let chars: Vec<char> = run.chars().collect();
    let mut out = Vec::new();
    let mut loose = String::new();
    let flush = |out: &mut Vec<String>, loose: &mut String| {
        let lcnt = loose.chars().count();
        if (2..=4).contains(&lcnt) && !loose.chars().any(|c| fn_zh.contains(&c)) {
            out.push(std::mem::take(loose));
        } else {
            for c in loose.chars() {
                out.push(c.to_string());
            }
            loose.clear();
        }
    };
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len() {
            let mut bg = String::with_capacity(6);
            bg.push(chars[i]);
            bg.push(chars[i + 1]);
            if LEXICON_GENERIC_ZH.contains(&bg) || LEXICON_CONTENT_ZH.contains(&bg) {
                flush(&mut out, &mut loose);
                out.push(bg);
                i += 2;
                continue;
            }
        }
        if fn_zh.contains(&chars[i]) {
            flush(&mut out, &mut loose);
            out.push(chars[i].to_string());
            i += 1;
        } else {
            loose.push(chars[i]);
            i += 1;
        }
    }
    flush(&mut out, &mut loose);
    out
}

fn mention_candidates(sentence: &str) -> Vec<(String, i32)> {
    let mut out = Vec::new();
    for clause in CLAUSE_SPLIT_RE.split(sentence) {
        let mut toks: Vec<(String, bool)> = Vec::new();
        for m in WORD_RUN_RE.find_iter(clause) {
            let s = m.as_str();
            if s.chars().next().map_or(false, is_cjk) {
                for seg in segment_zh_run(s) {
                    toks.push((seg, true));
                }
            } else {
                toks.push((s.to_string(), false));
            }
        }
        for i in 0..toks.len() {
            for span_len in [2usize, 3usize] {
                if i + span_len > toks.len() {
                    continue;
                }
                let span = &toks[i..i + span_len];
                if span.iter().any(|(w, zh)| *zh && w.chars().count() == 1) {
                    continue;
                }
                if !span[0].1 && EN_STOP.contains(span[0].0.to_lowercase().as_str()) {
                    continue;
                }
                if !span.last().unwrap().1
                    && EN_STOP.contains(span.last().unwrap().0.to_lowercase().as_str())
                {
                    continue;
                }
                if span.iter().all(|(_, zh)| *zh) && span_len != 2 {
                    continue;
                }
                let weight: i32 = span.iter().map(|(w, _)| mention_word_weight(w)).sum();
                if span.iter().all(|(_, zh)| *zh)
                    && span.iter().any(|(w, _)| mention_word_weight(w) == 0)
                {
                    continue;
                }
                let mut joined = String::new();
                for (w, _) in span {
                    if !joined.is_empty() {
                        let prev_cjk = joined.chars().next_back().map_or(false, is_cjk);
                        let cur_cjk = w.chars().next().map_or(false, is_cjk);
                        if !(prev_cjk && cur_cjk) {
                            joined.push(' ');
                        }
                    }
                    joined.push_str(w);
                }
                if compact_norm(&joined).chars().count() >= 4 && weight >= 2 {
                    out.push((joined, weight));
                }
            }
        }
    }
    out
}

fn collect_all_trigger_entries(vault: &Path) -> Vec<(String, String, String)> {
    // Returns Vec<(kind, norm_phrase, real_rel)>
    let mut out = Vec::new();
    for r in canonical::load_rows(vault) {
        for a in r.aliases {
            let n = compact_norm(&a);
            if !n.is_empty() {
                out.push(("alias".to_string(), n, r.rel.clone()));
            }
        }
    }
    let sys_dir = zones::path(vault, "90 系统文件");
    if sys_dir.is_dir() {
        for e in WalkDir::new(&sys_dir).into_iter().flatten() {
            let p = e.path();
            let fname = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if p.is_file() && fname.starts_with("下意识触发词") && fname.ends_with(".psv") {
                if let Ok(raw) = fs::read_to_string(p) {
                    for line in raw.lines() {
                        if line.is_empty() || line.starts_with('#') {
                            continue;
                        }
                        if let Some((rel_s, words_s)) = line.split_once('|') {
                            let real_r = zones::real(vault, rel_s.trim());
                            for w in words_s.split(';') {
                                let n = compact_norm(w);
                                if !n.is_empty() {
                                    out.push(("trigger".to_string(), n, real_r.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn scan_vault_md_files(vault: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for e in WalkDir::new(vault).follow_links(false).into_iter().flatten() {
        let p = e.path();
        if !e.file_type().is_file() || p.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Ok(rel_p) = p.strip_prefix(vault) else {
            continue;
        };
        let rel = rel_p.to_string_lossy().replace('\\', "/");
        if rel.split('/').any(|seg| {
            seg.starts_with('.') || matches!(seg, "Clippings" | "node_modules" | "target")
        }) {
            continue;
        }
        out.push((p.to_path_buf(), rel));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn run_learn_mentions(vault: &Path, dry_run: bool) -> Value {
    let sdir = state_dir();
    let offset_p = sdir.join("recall-learn.offset");
    let log_p = sdir.join("recall-learn.jsonl");
    let mut start = fs::read_to_string(&offset_p)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let mut events: Vec<Value> = Vec::new();
    let mut end_pos = start;
    if let Ok(mut f) = File::open(&log_p) {
        if let Ok(len) = f.seek(SeekFrom::End(0)) {
            if start > len {
                start = 0;
            }
            end_pos = len;
            if f.seek(SeekFrom::Start(start)).is_ok() {
                let mut buf = String::new();
                if f.read_to_string(&mut buf).is_ok() {
                    for ln in buf.lines() {
                        if let Ok(v) = serde_json::from_str::<Value>(ln) {
                            events.push(v);
                        }
                    }
                }
            }
        }
    }

    let out_p = zones::path(vault, MENTIONS_OUT_REL);
    let existing_lines: Vec<String> = fs::read_to_string(&out_p)
        .map(|s| {
            s.lines()
                .filter(|ln| !ln.trim().is_empty() && !ln.starts_with('#'))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut keep = existing_lines;
    let mut have: HashSet<String> = keep.iter().cloned().collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();

    for ev in &events {
        if ev.get("kind").and_then(|v| v.as_str()) == Some("contradict") {
            let pg = ev.get("page").and_then(|v| v.as_str()).unwrap_or("");
            let ph = ev.get("phrase").and_then(|v| v.as_str()).unwrap_or("");
            let real_r = zones::real(vault, pg);
            let line = format!("{real_r}|{ph}");
            if have.remove(&line) {
                keep.retain(|x| x != &line);
                removed.push(json!({
                    "page": pg,
                    "phrase": ph,
                    "instead": ev.get("instead").and_then(|v| v.as_str()).unwrap_or(""),
                }));
            }
        }
    }

    let today_s = effective_today().format("%Y-%m-%d").to_string();
    let mut vault_norms: Option<Vec<(String, String)>> = None;
    let mut taken_entries: Option<Vec<(String, String, String)>> = None;

    for ev in &events {
        if ev.get("kind").and_then(|v| v.as_str()) != Some("learn") {
            continue;
        }
        let sentence = ev.get("sentence").and_then(|v| v.as_str()).unwrap_or("");
        let page = ev.get("page").and_then(|v| v.as_str()).unwrap_or("");
        if sentence.is_empty() || page.is_empty() {
            continue;
        }
        let real_r = zones::real(vault, page);
        if current_live_page(vault, &real_r, &today_s).is_none() {
            continue;
        }
        let texts = vault_norms.get_or_insert_with(|| {
            scan_vault_md_files(vault)
                .into_iter()
                .filter_map(|(p, r)| {
                    fs::read_to_string(p)
                        .ok()
                        .map(|txt| (zones::canon(vault, &r), compact_norm(&txt)))
                })
                .collect()
        });
        let taken = taken_entries.get_or_insert_with(|| collect_all_trigger_entries(vault));
        let canon_page = zones::canon(vault, page);

        let mut scored: Vec<(i32, isize, String)> = Vec::new();
        for (cand, w) in mention_candidates(sentence) {
            let norm_c = compact_norm(&cand);
            if norm_c.is_empty() {
                continue;
            }
            let clash = taken.iter().any(|(_, other_n, other_r)| {
                other_r != &real_r
                    && other_r != page
                    && (norm_c == *other_n
                        || other_n.contains(&norm_c)
                        || (other_n.chars().count() >= 2 && norm_c.contains(other_n)))
            });
            if clash {
                continue;
            }
            let elsewhere = texts
                .iter()
                .filter(|(r, txt)| r != &canon_page && txt.contains(&norm_c))
                .count();
            if elsewhere >= 2 {
                continue;
            }
            scored.push((w, -(norm_c.chars().count() as isize), cand));
        }
        scored.sort_by(|a, b| b.cmp(a));
        if let Some((_, _, best_phrase)) = scored.into_iter().next() {
            let line = format!("{real_r}|{best_phrase}");
            if have.insert(line.clone()) {
                keep.push(line);
                added.push(json!({"page": page, "phrase": best_phrase}));
            }
        }
    }

    if !dry_run && (!added.is_empty() || !removed.is_empty()) {
        let header = "# 夜间从「钩子没递、宿主自己取了这一页并用上了」学到的说法（learn_mentions）。待验证：只参与召回，从不锁定；格式 rel|说法\n";
        let body = if keep.is_empty() {
            header.to_string()
        } else {
            format!("{header}{}\n", keep.join("\n"))
        };
        let _ = atomic_write(&out_p, body.as_bytes());
    }
    if !dry_run {
        let _ = atomic_write(&offset_p, end_pos.to_string().as_bytes());
    }

    let learning_on = env_flag_on("LMEMORY_RECALL_LEARN", false);
    json!({
        "learning": if learning_on { "on" } else { "off" },
        "events": events.len(),
        "added": added,
        "removed": removed,
        "writes": if !added.is_empty() || !removed.is_empty() { vec![MENTIONS_OUT_REL] } else { Vec::<&str>::new() },
    })
}

// ============================================================================
// Step 5: `reconsolidate` (`reconsolidate.py`)
// ============================================================================

fn run_reconsolidate(
    vault: &Path,
    dry_run: bool,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    let sdir = state_dir();
    let cursor_p = sdir.join("reconsolidate.cursor");
    let since = fs::read_to_string(&cursor_p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let mut seen_misses: BTreeMap<String, Value> = BTreeMap::new();
    let mut ordered_qs: Vec<String> = Vec::new();
    if let Ok(raw) = fs::read_to_string(sdir.join("queries.jsonl")) {
        for line in raw.lines() {
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let ts = row.get("ts").and_then(|x| x.as_str()).unwrap_or("");
            if ts <= since.as_str() {
                continue;
            }
            let weak = row.get("status").and_then(|x| x.as_str())
                == Some("bounded-literal-search-complete")
                || row.get("confidence").and_then(|x| x.as_str()) == Some("low");
            let q = row
                .get("q")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if weak && !q.is_empty() && !seen_misses.contains_key(&q) {
                ordered_qs.push(q.clone());
                seen_misses.insert(q, row);
                if ordered_qs.len() >= 40 {
                    break;
                }
            }
        }
    }

    let out_p = zones::path(vault, RECON_OUT_REL);
    let mut have: HashSet<(String, String)> = HashSet::new();
    if let Ok(raw) = fs::read_to_string(&out_p) {
        for ln in raw.lines() {
            if !ln.is_empty() && !ln.starts_with('#') {
                if let Some((r, ws)) = ln.split_once('|') {
                    for w in ws.split(';') {
                        have.insert((r.to_string(), w.to_string()));
                    }
                }
            }
        }
    }

    let Ok(mut con) = index::connect(&index::cache_path(vault)) else {
        return json!({"misses": 0, "asked": 0, "learned": 0, "none": 0});
    };
    let _ = index::refresh(vault, &mut con, false);

    struct ReconItem {
        id: String,
        q: String,
        ts: String,
        cands: Vec<(String, String)>,
    }

    let mut items: Vec<ReconItem> = Vec::new();
    for q in &ordered_qs {
        let row = &seen_misses[q];
        let res = recall::recall(vault, &mut con, q, "", 8, 1, false, false);
        let mut cands: Vec<(String, String)> = Vec::new();
        for h in res.hits {
            if cands.len() >= 4 {
                break;
            }
            let canon_r = zones::canon(vault, &h.rel);
            if h.tier == "dead" || canon_r.starts_with("03 资料与证据/") {
                continue;
            }
            let Ok(raw_p) = fs::read_to_string(vault.join(&h.rel)) else {
                continue;
            };
            let red = redact(&raw_p);
            let (meta, body) = split_frontmatter(&red);
            if is_secret_page(&canon_r, &meta) {
                continue;
            }
            let clean_b = body.split_whitespace().collect::<Vec<_>>().join(" ");
            if !clean_b.is_empty() {
                cands.push((h.rel, clean_b));
            }
        }
        if !cands.is_empty() && !cands.iter().any(|(r, _)| have.contains(&(r.clone(), q.clone()))) {
            items.push(ReconItem {
                id: items.len().to_string(),
                q: q.clone(),
                ts: row
                    .get("ts")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                cands,
            });
        }
    }

    let base_prompt = "下面是一个个人知识库路由器没答好的查询。判断哪一个候选页原文里有一句话直接回答了该查询，原样抄出那句话；候选都不对就写 none。只输出 JSON：{\"<id>\": {\"page\": \"<候选路径>\", \"quote\": \"<原文句子>\"}, ...} 或 \"<id>\": \"none\"。\n\n";

    // Batch within 24,000 chars
    let mut batches: Vec<Vec<usize>> = Vec::new();
    let mut cur_batch: Vec<usize> = Vec::new();
    let mut cur_len = base_prompt.chars().count();
    let fmt_item = |it: &ReconItem| -> String {
        let clines: String = it
            .cands
            .iter()
            .map(|(r, b)| {
                let snip: String = b.chars().take(600).collect();
                format!("  - {r} ｜ {snip}")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let q1k: String = redact(&it.q).chars().take(1000).collect();
        format!("### id={} 查询：{q1k}\n候选：\n{clines}\n", it.id)
    };
    for (idx, it) in items.iter().enumerate() {
        let blk_len = fmt_item(it).chars().count() + 1;
        if !cur_batch.is_empty() && cur_len + blk_len > 24_000 {
            batches.push(std::mem::take(&mut cur_batch));
            cur_len = base_prompt.chars().count();
        }
        cur_batch.push(idx);
        cur_len += blk_len;
    }
    if !cur_batch.is_empty() {
        batches.push(cur_batch);
    }

    if dry_run {
        let total_chars: usize = batches
            .iter()
            .map(|b| {
                base_prompt.chars().count()
                    + b.iter().map(|&i| fmt_item(&items[i]).chars().count()).sum::<usize>()
            })
            .sum();
        return json!({
            "misses": ordered_qs.len(),
            "asked": items.len(),
            "batches": batches.len(),
            "chars": total_chars,
            "writes": if items.is_empty() { Vec::<&str>::new() } else { vec![RECON_OUT_REL] },
        });
    }

    let mut learned_n = 0usize;
    let mut none_n = 0usize;
    let mut new_lines = Vec::new();
    let mut last_ts = String::new();
    let mut early_status: Option<(&str, String)> = None;

    for b in &batches {
        let mut ptxt = String::from(base_prompt);
        for &idx in b {
            ptxt.push_str(&fmt_item(&items[idx]));
            ptxt.push('\n');
        }
        let reply = match llm::complete(Some(vault), &ptxt, "reconsolidate", cli_opt, model_opt) {
            Ok(r) => r,
            Err(e) => {
                let st = if e.starts_with("skipped:") {
                    "skipped"
                } else if e.starts_with("deferred:") {
                    "deferred"
                } else {
                    "failed"
                };
                early_status = Some((st, e));
                break;
            }
        };
        let jslice = if let (Some(s), Some(e)) = (reply.find('{'), reply.rfind('}')) {
            if s <= e {
                &reply[s..=e]
            } else {
                "{}"
            }
        } else {
            "{}"
        };
        let verdict: Value = serde_json::from_str(jslice).unwrap_or(Value::Null);
        for &idx in b {
            let it = &items[idx];
            let mut accepted_rel = String::new();
            if let Some(pick) = verdict.get(&it.id).and_then(|v| v.as_object()) {
                let rel = pick
                    .get("page")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let quote = pick
                    .get("quote")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim_matches(&['。', '.', '"', '\'', '「', '」', ' '][..])
                    .to_string();
                if let Some((_, body)) = it.cands.iter().find(|(r, _)| r == rel) {
                    if !quote.is_empty() && body.contains(&quote) {
                        let q_words: HashSet<String> = tokens(&quote).into_iter().collect();
                        let q_content: HashSet<String> = tokens(&it.q)
                            .into_iter()
                            .filter(|t| {
                                !EN_STOP.contains(t.as_str()) && !ZH_QUERY_STOP.contains(t.as_str())
                            })
                            .collect();
                        if q_words.len() >= 4 && !q_words.is_disjoint(&q_content) {
                            accepted_rel = rel.to_string();
                        }
                    }
                }
            }
            if !accepted_rel.is_empty() {
                let safe_q = it.q.replace('|', "／").replace(';', "，");
                new_lines.push(format!("{accepted_rel}|{safe_q}"));
                learned_n += 1;
            } else {
                none_n += 1;
            }
            if it.ts > last_ts {
                last_ts = it.ts.clone();
            }
        }
    }

    if !new_lines.is_empty() {
        if let Some(par) = out_p.parent() {
            let _ = fs::create_dir_all(par);
        }
        let head = if out_p.is_file() {
            ""
        } else {
            "# 夜间自学习触发词（reconsolidate）：来自路由器没答好的真实查询，经模型从召回候选中确认。\n# 只参与召回，不参与锁定；status: provisional。rel|查询原文\n"
        };
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&out_p) {
            let _ = write!(fh, "{head}{}\n", new_lines.join("\n"));
        }
    }

    if early_status.is_none() {
        for r in seen_misses.values() {
            if let Some(ts) = r.get("ts").and_then(|x| x.as_str()) {
                if ts > last_ts.as_str() {
                    last_ts = ts.to_string();
                }
            }
        }
    }
    if !last_ts.is_empty() {
        let _ = atomic_write(&cursor_p, last_ts.as_bytes());
    }

    if let Some((st, why)) = early_status {
        json!({
            "status": st,
            "why": why.chars().take(160).collect::<String>(),
            "misses": ordered_qs.len(),
            "asked": items.len(),
            "learned": learned_n,
            "none": none_n,
        })
    } else {
        json!({
            "misses": ordered_qs.len(),
            "asked": items.len(),
            "learned": learned_n,
            "none": none_n,
        })
    }
}

// ============================================================================
// Step 6: `consolidate_topics` (`consolidate_topics.py`)
// ============================================================================

fn run_consolidate_topics(
    vault: &Path,
    dry_run: bool,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    let list_p = zones::path(vault, TOPIC_LIST_REL);
    let Ok(list_raw) = fs::read_to_string(list_p) else {
        return json!({"topics": 0, "written": 0});
    };

    struct TopicSpec {
        #[allow(dead_code)]
        slug: String,
        title: String,
        terms: Vec<String>,
        auth: Vec<String>,
    }

    let mut topics = Vec::new();
    for line in list_raw.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let mut parts: Vec<&str> = s.split('|').map(str::trim).collect();
        while parts.len() < 4 {
            parts.push("");
        }
        if !parts[0].is_empty() && !parts[1].is_empty() {
            let terms: Vec<String> = parts[2]
                .split(';')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect();
            let auth: Vec<String> = parts[3]
                .split(';')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect();
            if !terms.is_empty() {
                topics.push(TopicSpec {
                    slug: parts[0].to_string(),
                    title: parts[1].to_string(),
                    terms,
                    auth,
                });
            }
        }
    }

    if topics.is_empty() {
        return json!({"topics": 0, "written": 0});
    }

    let all_files = scan_vault_md_files(vault);
    let mut dry_chars = 0usize;
    let mut dry_writes: Vec<String> = Vec::new();
    let mut written_cnt = 0usize;
    let mut status_override: Option<(&str, String)> = None;
    let (_, lane_lbl) = llm::has_model_lane(Some(vault));

    for t in &topics {
        let terms_low: Vec<String> = t.terms.iter().map(|x| x.to_lowercase()).collect();
        let mut auth_blocks = Vec::new();
        let mut page_blocks: Vec<(usize, String, String)> = Vec::new();
        let mut log_blocks: Vec<(String, String, String)> = Vec::new();
        let mut latest_day = String::new();

        for (p, real_rel) in &all_files {
            let canon_r = zones::canon(vault, real_rel);
            if canon_r.starts_with(&format!("{TOPIC_OUT_DIR}/"))
                || canon_r.starts_with("90 系统文件/自动化/下意识")
            {
                continue;
            }
            let Ok(raw_txt) = fs::read_to_string(p) else {
                continue;
            };
            let (meta, _) = split_frontmatter(&raw_txt);
            if is_secret_page(&canon_r, &meta) {
                continue;
            }
            let text = redact(&raw_txt);
            let no_md = real_rel.strip_suffix(".md").unwrap_or(real_rel);
            if t.auth.iter().any(|a| a == real_rel || a == no_md) {
                let snip: String = text.chars().take(3500).collect();
                auth_blocks.push((real_rel.clone(), snip));
                continue;
            }
            let lines: Vec<&str> = text.lines().collect();
            let mut hit_idxs = Vec::new();
            for (idx, &ln) in lines.iter().enumerate() {
                let llow = ln.to_lowercase();
                if terms_low.iter().any(|term| llow.contains(term)) {
                    hit_idxs.push(idx);
                }
            }
            if hit_idxs.is_empty() {
                continue;
            }
            let mut kept_lines = Vec::new();
            let mut last_end: isize = -9;
            for &i in hit_idxs.iter().take(12) {
                let mut lo = i.saturating_sub(1) as isize;
                let hi = (i + 2).min(lines.len()) as isize;
                if lo <= last_end {
                    lo = last_end + 1;
                }
                for k in lo..hi {
                    if k >= 0 && (k as usize) < lines.len() && !lines[k as usize].trim().is_empty() {
                        kept_lines.push(lines[k as usize]);
                    }
                }
                last_end = hi - 1;
            }
            let snippet: String = kept_lines.join("\n").chars().take(1800).collect();
            if let Some(caps) = LOG_PATH_RE.captures(&canon_r) {
                let day = format!("{}-{}", &caps[1], &caps[2]);
                if day > latest_day {
                    latest_day = day.clone();
                }
                log_blocks.push((day, real_rel.clone(), snippet));
            } else {
                page_blocks.push((hit_idxs.len(), real_rel.clone(), snippet));
            }
        }

        log_blocks.sort_by(|a, b| b.cmp(a));
        page_blocks.sort_by(|a, b| b.cmp(a));

        let mut parts: Vec<(String, String)> = Vec::new();
        for (r, b) in auth_blocks {
            parts.push((format!("### [权威页] {r}\n{b}"), r));
        }
        for (_, r, b) in page_blocks {
            parts.push((format!("### [页面] {r}\n{b}"), r));
        }
        for (d, r, b) in log_blocks {
            parts.push((format!("### [时间日志 {d}] {r}\n{b}"), r));
        }
        if parts.is_empty() {
            continue;
        }

        let mut evidence = String::new();
        let mut used_srcs = Vec::new();
        for (blk, src) in parts {
            if evidence.len() + blk.len() > 30_000 {
                break;
            }
            evidence.push_str(&blk);
            evidence.push_str("\n\n");
            used_srcs.push(src);
        }

        let mut h = Sha1::new();
        h.update(evidence.as_bytes());
        let sha16 = hex::encode(h.finalize())[..16].to_string();

        let page_name = format!("主题｜{}", t.title);
        let dest = zones::path(vault, &format!("{TOPIC_OUT_DIR}/{page_name}.md"));
        let unchanged = dest.is_file()
            && fs::read_to_string(&dest)
                .ok()
                .map_or(false, |s| s.contains(&format!("evidence_sha: {sha16}")));
        if unchanged {
            continue;
        }

        let prompt = format!(
            "你在为个人知识库写一页「主题档案」。只用下面关于「{}」的库内证据，每条事实末尾用 [[来源路径去掉.md]] 标出处。从「## 一句话」开始，依次写二级标题：一句话、当前状态、关键事实、用户纠错与踩过的坑、时间线、未决与不确定、相关页面。最后单独一行：TRIGGERS: 6–10 个口语短语，用 ; 分隔。\n\n证据：\n{evidence}",
            t.title
        );

        if dry_run {
            dry_chars += prompt.chars().count();
            if let Ok(rel_d) = dest.strip_prefix(vault) {
                dry_writes.push(rel_d.to_string_lossy().replace('\\', "/"));
            }
            continue;
        }

        let reply =
            match llm::complete(Some(vault), &prompt, "consolidate_topics", cli_opt, model_opt) {
                Ok(r) => r,
                Err(e) => {
                    let st = if e.starts_with("skipped:") {
                        "skipped"
                    } else if e.starts_with("deferred:") {
                        "deferred"
                    } else {
                        "failed"
                    };
                    status_override = Some((st, e));
                    break;
                }
            };

        let Some(sec_pos) = reply.find("## 一句话") else {
            status_override = Some(("failed", "missing ## 一句话 section".to_string()));
            continue;
        };
        let mut body = reply[sec_pos..].trim().to_string();
        let mut extra_trigs = Vec::new();
        if let Some(tpos) = body.rfind("\nTRIGGERS:") {
            let tline = body[tpos + "\nTRIGGERS:".len()..].trim().to_string();
            for item in tline.split(';') {
                let it = item.trim();
                if !it.is_empty() {
                    extra_trigs.push(it.to_string());
                }
            }
            body.truncate(tpos);
            body = body.trim_end().to_string();
        }

        let cleaned_body = WIKILINK_FULL_RE
            .replace_all(&body, |caps: &Captures| {
                let target = caps[1].trim();
                if vault.join(target).is_file() || vault.join(format!("{target}.md")).is_file() {
                    caps[0].to_string()
                } else {
                    format!("`{target}`（未找到此页）")
                }
            })
            .into_owned();

        let mut all_trigs = t.terms.clone();
        for et in extra_trigs {
            if !all_trigs.contains(&et) {
                all_trigs.push(et);
            }
        }
        let trig_str = all_trigs.join(";").replace(':', "：");
        let gen_at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let through_lbl = if latest_day.is_empty() {
            "无日志"
        } else {
            latest_day.as_str()
        };

        let full_doc = format!(
            "---\ntitle: \"{page_name}\"\ntype: topic\nstatus: provisional\nmemory_class: result\ntriggers: {trig_str}\ntopic_terms: {}\nevidence_through: {through_lbl}\nevidence_sha: {sha16}\nevidence_sources: {}\ngenerated_at: {gen_at}\ngenerated_by: consolidate_topics ({lane_lbl})\nlast_change_writer: lmemory-topic-consolidator\nsource_kind: vault-evidence-merge\n---\n\n# {page_name}\n\n> 机器整合的主题档案（provisional），只用库内证据，每条带出处；证据截至 {through_lbl}。\n\n{cleaned_body}\n",
            t.terms.join(";"),
            used_srcs.len()
        );
        let _ = atomic_write(&dest, full_doc.as_bytes());
        written_cnt += 1;
    }

    if dry_run {
        return json!({
            "topics": topics.len(),
            "chars": dry_chars,
            "writes": dry_writes,
        });
    }

    if let Some((st, why)) = status_override {
        json!({
            "status": st,
            "error": why.chars().take(180).collect::<String>(),
            "topics": topics.len(),
            "written": written_cnt,
        })
    } else {
        json!({
            "topics": topics.len(),
            "written": written_cnt,
        })
    }
}

// ============================================================================
// Step 7: `answer_cards` (`answer_cards.py`)
// ============================================================================

fn page_body_sha16(raw_bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw_bytes);
    let (_, body) = split_frontmatter(&text);
    let mut h = Sha1::new();
    h.update(body.trim().as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

fn page_valid_hashes(raw_bytes: &[u8]) -> HashSet<String> {
    let mut set = HashSet::new();
    set.insert(page_body_sha16(raw_bytes));
    let mut h_full = Sha1::new();
    h_full.update(raw_bytes);
    let full_hex = hex::encode(h_full.finalize());
    set.insert(full_hex[..16].to_string());
    set.insert(full_hex[..12].to_string());
    set
}

fn validate_answer_card(q: &str, alts: &[String], a: &str, page_text: &str) -> bool {
    if q.trim().is_empty() || a.trim().is_empty() {
        return false;
    }
    let qa_comb = if alts.is_empty() {
        format!("{q} {a}")
    } else {
        format!("{q} {} {a}", alts.join(" "))
    };
    if secret_like_text(&qa_comb) {
        return false;
    }
    if !ops::unsupported_figures_in_text(a, page_text).is_empty() {
        return false;
    }
    let page_toks: HashSet<String> = tokens(page_text).into_iter().collect();
    let q_toks: Vec<String> = tokens(q)
        .into_iter()
        .filter(|t| !EN_STOP.contains(t.as_str()) && !ZH_QUERY_STOP.contains(t.as_str()))
        .collect();
    if q_toks.len() < 2 || !q_toks.iter().any(|t| page_toks.contains(t)) {
        return false;
    }
    true
}

fn run_answer_cards(
    vault: &Path,
    dry_run: bool,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    let Ok(mut con) = index::connect(&index::cache_path(vault)) else {
        return json!({"pages": 0, "cards_written": 0});
    };
    let _ = index::refresh(vault, &mut con, false);

    let mut target_pages: Vec<String> = Vec::new();
    if let Ok(mut stmt) = con.prepare(
        "SELECT rel FROM docs_meta WHERE tier IN ('rule', 'topic') AND kb_kind = '' ORDER BY rel",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for rel in rows.flatten() {
                let canon_r = zones::canon(vault, &rel);
                if canon_r == HEALTH_REL {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(vault.join(&rel)) {
                    let (meta, _) = split_frontmatter(&raw);
                    if !is_secret_page(&canon_r, &meta) {
                        target_pages.push(rel);
                    }
                }
            }
        }
    }

    let out_p = zones::path(vault, ANSWER_CARDS_REL);
    let existing: Vec<Value> = fs::read_to_string(&out_p)
        .map(|s| {
            s.lines()
                .filter_map(|ln| serde_json::from_str::<Value>(ln).ok())
                .collect()
        })
        .unwrap_or_default();

    let mut sha_map: HashMap<String, String> = HashMap::new();
    let mut valid_map: HashMap<String, HashSet<String>> = HashMap::new();
    for rel in &target_pages {
        if let Ok(bytes) = fs::read(vault.join(rel)) {
            sha_map.insert(rel.clone(), page_body_sha16(&bytes));
            valid_map.insert(rel.clone(), page_valid_hashes(&bytes));
        }
    }

    let mut fresh_rels: HashSet<String> = HashSet::new();
    let mut recheck_rels: HashSet<String> = HashSet::new();
    let mut keep: Vec<Value> = Vec::new();

    for c in existing {
        let Some(rel) = c.get("rel").and_then(|x| x.as_str()).map(String::from) else {
            continue;
        };
        let Some(sha) = c.get("sha").and_then(|x| x.as_str()) else {
            continue;
        };
        let is_fresh = valid_map.get(&rel).map_or(false, |set| set.contains(sha));
        if !is_fresh {
            continue;
        }
        if c.get("empty").and_then(|x| x.as_bool()) != Some(true) {
            let q = c.get("q").and_then(|x| x.as_str()).unwrap_or("");
            let a = c.get("a").and_then(|x| x.as_str()).unwrap_or("");
            let alts: Vec<String> = c
                .get("alts")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let ptxt = fs::read_to_string(vault.join(&rel)).unwrap_or_default();
            if !validate_answer_card(q, &alts, a, &ptxt) {
                recheck_rels.insert(rel);
                continue;
            }
        }
        fresh_rels.insert(rel.clone());
        keep.push(c);
    }

    if !recheck_rels.is_empty() {
        keep.retain(|c| {
            c.get("rel")
                .and_then(|x| x.as_str())
                .map_or(false, |r| !recheck_rels.contains(r))
        });
        for r in &recheck_rels {
            fresh_rels.remove(r);
        }
    }

    let stale: Vec<String> = target_pages
        .iter()
        .filter(|r| !fresh_rels.contains(*r))
        .cloned()
        .collect();

    let fmt_page_block = |rel: &str| -> String {
        let raw = fs::read_to_string(vault.join(rel)).unwrap_or_default();
        let red = redact(&raw);
        let (_, body) = split_frontmatter(&red);
        let snip: String = body.trim().chars().take(3500).collect();
        format!("### 页面路径: {rel}\n{snip}\n")
    };

    let gen_prompt_head = "为下面每一页写 3–5 张「问答卡」（主问题 q 与答案 a 使用页面主要语言，带页面特有主语；可选 alts 数组放 1–3 条等价或跨语种同义问法；数字路径原样照抄；导航页给空数组）。只输出 JSON：{\"<页面路径>\": [{\"q\": \"...\", \"alts\": [\"...\"], \"a\": \"...\"}, ...]}\n\n";

    if dry_run {
        let mut chars = 0usize;
        for chunk in stale.chunks(6) {
            chars += gen_prompt_head.chars().count()
                + chunk.iter().map(|r| fmt_page_block(r).chars().count()).sum::<usize>();
        }
        return json!({
            "would_send_pages": stale,
            "rechecked_pages": recheck_rels.len(),
            "chars": chars,
            "writes": if stale.is_empty() { Vec::<&str>::new() } else { vec![ANSWER_CARDS_REL] },
        });
    }

    let mut made = 0usize;
    let mut empty_cnt = 0usize;
    let mut status_override: Option<(&str, String)> = None;

    for chunk in stale.chunks(6) {
        let mut prompt = String::from(gen_prompt_head);
        for rel in chunk {
            prompt.push_str(&fmt_page_block(rel));
            prompt.push('\n');
        }
        let reply = match llm::complete(Some(vault), &prompt, "answer_cards", cli_opt, model_opt) {
            Ok(r) => r,
            Err(e) => {
                let st = if e.starts_with("skipped:") {
                    "skipped"
                } else if e.starts_with("deferred:") {
                    "deferred"
                } else {
                    "failed"
                };
                status_override = Some((st, e));
                break;
            }
        };
        let jslice = if let (Some(s), Some(e)) = (reply.find('{'), reply.rfind('}')) {
            if s <= e {
                &reply[s..=e]
            } else {
                "{}"
            }
        } else {
            "{}"
        };
        let parsed: Value = serde_json::from_str(jslice).unwrap_or(Value::Null);
        for rel in chunk {
            let Some(sha) = sha_map.get(rel) else {
                continue;
            };
            let ptxt = fs::read_to_string(vault.join(rel)).unwrap_or_default();
            let mut good: Vec<Value> = Vec::new();
            if let Some(arr) = parsed.get(rel).and_then(|v| v.as_array()) {
                for item in arr {
                    let q = item
                        .get("q")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim();
                    let a: String = item
                        .get("a")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(160)
                        .collect();
                    let alts: Vec<String> = item
                        .get("alts")
                        .and_then(|x| x.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty() && !secret_like_text(s))
                                .take(3)
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    if validate_answer_card(q, &alts, &a, &ptxt) {
                        let mut card = json!({
                            "rel": rel,
                            "sha": sha,
                            "q": q,
                            "a": a,
                            "v": 1,
                        });
                        if !alts.is_empty() {
                            card["alts"] = json!(alts);
                        }
                        good.push(card);
                        if good.len() >= 5 {
                            break;
                        }
                    }
                }
            }
            if good.is_empty() {
                keep.push(json!({"rel": rel, "sha": sha, "empty": true}));
                empty_cnt += 1;
            } else {
                made += good.len();
                keep.extend(good);
            }
        }
    }

    if !stale.is_empty() && status_override.as_ref().map_or(true, |(st, _)| *st == "failed" && made > 0) {
        let mut out_txt = String::new();
        for c in &keep {
            out_txt.push_str(&format!("{c}\n"));
        }
        let _ = atomic_write(&out_p, out_txt.as_bytes());
    }

    if let Some((st, why)) = status_override {
        json!({
            "status": st,
            "why": why.chars().take(160).collect::<String>(),
            "pages": target_pages.len(),
            "stale": stale.len(),
            "cards_written": made,
        })
    } else {
        json!({
            "pages": target_pages.len(),
            "stale": stale.len(),
            "rechecked_pages": recheck_rels.len(),
            "cards_written": made,
            "pages_without_cards": empty_cnt,
        })
    }
}

// ============================================================================
// Hot / Cold Decay (`hot.py`)
// ============================================================================

fn run_hot_pass(vault: &Path, write_state: bool) -> Value {
    let window = hot_days_window(Some(vault));
    let now = effective_today();
    let now_s = now.format("%Y-%m-%d").to_string();
    let vhash = index::legacy_vault_sha12(vault);
    let ledger_p = state_dir().join(format!("hot-{vhash}.json"));

    let mut data: Value = fs::read_to_string(&ledger_p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let mut first_seen: BTreeMap<String, String> = data
        .get("first_seen")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let mut used_trigs: BTreeMap<String, String> = data
        .get("used")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let before_t: BTreeSet<String> = data
        .get("cold")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let before_c: BTreeSet<String> = data
        .get("cards_cold")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    if let Ok(rec_raw) = fs::read_to_string(state_dir().join("recalled.jsonl")) {
        for ln in rec_raw.lines() {
            let Ok(row) = serde_json::from_str::<Value>(ln) else {
                continue;
            };
            if row.get("route").and_then(|v| v.as_str()) != Some("trigger") {
                continue;
            }
            let Some(pg) = row.get("page").and_then(|v| v.as_str()) else {
                continue;
            };
            let word = row.get("word").and_then(|v| v.as_str()).unwrap_or("");
            let ts10: String = row
                .get("ts")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(10)
                .collect();
            let k = format!("{}|{}", compact_norm(word), zones::canon(vault, pg));
            let entry = used_trigs.entry(k).or_default();
            if ts10 > *entry {
                *entry = ts10;
            }
        }
    }

    let mut live_trigs = BTreeSet::new();
    for (kind, norm_w, real_r) in collect_all_trigger_entries(vault) {
        if kind != "trigger" {
            continue;
        }
        let k = format!("{norm_w}|{}", zones::canon(vault, &real_r));
        live_trigs.insert(k.clone());
        first_seen.entry(k).or_insert_with(|| now_s.clone());
    }
    first_seen.retain(|k, _| live_trigs.contains(k));

    let t_cold: Vec<String> = live_trigs
        .iter()
        .filter(|k| {
            let u = used_trigs.get(*k).map(String::as_str).unwrap_or("");
            let f = first_seen.get(*k).map(String::as_str).unwrap_or("");
            is_idle_cold(u, f, window, now)
        })
        .cloned()
        .collect();

    let cards = load_experience_cards(vault);
    let card_use = load_card_usage(vault);
    let mut c_cold: Vec<String> = cards
        .iter()
        .filter(|c| is_card_cold(c, &card_use, window, now))
        .map(|c| c.id.clone())
        .collect();
    c_cold.sort();

    let c_cold_set: BTreeSet<String> = c_cold.iter().cloned().collect();
    let t_cold_set: BTreeSet<String> = t_cold.iter().cloned().collect();

    let cards_new_cold: Vec<String> = c_cold
        .iter()
        .filter(|c| !before_c.contains(*c))
        .cloned()
        .collect();
    let cards_restored: Vec<String> = before_c
        .iter()
        .filter(|c| !c_cold_set.contains(*c))
        .cloned()
        .collect();
    let triggers_new_cold: Vec<String> = t_cold
        .iter()
        .filter(|t| !before_t.contains(*t))
        .cloned()
        .collect();
    let triggers_restored: Vec<String> = before_t
        .iter()
        .filter(|t| !t_cold_set.contains(*t))
        .cloned()
        .collect();

    if write_state {
        data["first_seen"] = json!(&first_seen);
        data["used"] = json!(&used_trigs);
        data["cold"] = json!(&t_cold);
        data["cards_cold"] = json!(&c_cold);
        data["at"] = json!(&now_s);
        let _ = atomic_write(&ledger_p, data.to_string().as_bytes());
    }

    json!({
        "window": window,
        "cards_total": cards.len(),
        "triggers_total": live_trigs.len(),
        "cards_cold": c_cold,
        "cards_new_cold": cards_new_cold,
        "cards_restored": cards_restored,
        "triggers_cold": t_cold,
        "triggers_new_cold": triggers_new_cold,
        "triggers_restored": triggers_restored,
    })
}

fn hot_report_lines(rep: &Value) -> Vec<String> {
    let Some(w) = rep.get("window").and_then(|v| v.as_i64()) else {
        return vec![
            "冷热：关着（`lmemory-settings.psv` 里 `hot_days|off`）。".to_string(),
            String::new(),
        ];
    };
    let arr_len = |k: &str| rep.get(k).and_then(|v| v.as_array()).map_or(0, Vec::len);
    let c_tot = rep.get("cards_total").and_then(|v| v.as_u64()).unwrap_or(0);
    let t_tot = rep
        .get("triggers_total")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    vec![
        format!(
            "冷热（{w} 天没被用到就排到同类后面，不删、不改页面；规则页、纠错页、别名表不受影响）：经验卡 {}/{c_tot} 张是冷的（本次新降 {}、恢复 {}），钩子触发词 {}/{t_tot} 条是冷的（本次新降 {}、恢复 {}）。",
            arr_len("cards_cold"),
            arr_len("cards_new_cold"),
            arr_len("cards_restored"),
            arr_len("triggers_cold"),
            arr_len("triggers_new_cold"),
            arr_len("triggers_restored")
        ),
        String::new(),
    ]
}

pub fn cli_hot(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut dry_run = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };
    let rep = run_hot_pass(&v, !dry_run);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    0
}

// ============================================================================
// 11-Step Nightly Runner (`nightly.py`)
// ============================================================================

fn normalize_step_name(raw: &str) -> String {
    raw.trim().to_lowercase().replace('-', "_")
}

fn capture_usage_during<F: FnOnce() -> (String, String, Option<Value>)>(
    step: &str,
    f: F,
) -> Value {
    let usage_p = env::temp_dir().join(format!(
        "lmemory-usage-{}-{}-{}.jsonl",
        step,
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let prev_log = env::var("LMEMORY_USAGE_LOG").ok();
    env::set_var("LMEMORY_USAGE_LOG", &usage_p);

    let t0 = Instant::now();
    let (state, reason, extra_skill) = f();
    let secs = t0.elapsed().as_secs();

    match prev_log {
        Some(v) => env::set_var("LMEMORY_USAGE_LOG", v),
        None => env::remove_var("LMEMORY_USAGE_LOG"),
    }

    let mut calls = 0usize;
    let mut chars_sent = 0usize;
    let mut tok_total = 0u64;
    let mut has_tok = false;
    if let Ok(raw) = fs::read_to_string(&usage_p) {
        for ln in raw.lines() {
            if let Ok(row) = serde_json::from_str::<Value>(ln) {
                calls += 1;
                chars_sent += row.get("chars_in").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                if let Some(ti) = row.get("tokens_in").and_then(|x| x.as_u64()) {
                    has_tok = true;
                    tok_total += ti + row.get("tokens_out").and_then(|x| x.as_u64()).unwrap_or(0);
                }
            }
        }
    }
    let _ = fs::remove_file(&usage_p);

    let mut obj = serde_json::Map::new();
    obj.insert("step".to_string(), json!(step));
    obj.insert("state".to_string(), json!(state));
    obj.insert("reason".to_string(), json!(reason));
    obj.insert("seconds".to_string(), json!(secs));
    obj.insert("model_calls".to_string(), json!(calls));
    obj.insert("chars_sent".to_string(), json!(chars_sent));
    if has_tok {
        obj.insert("tokens".to_string(), json!(tok_total));
    }
    if let Some(sk) = extra_skill {
        obj.insert("skills".to_string(), sk);
    }
    Value::Object(obj)
}

fn execute_nightly_step(
    step: &str,
    vault: &Path,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
    dry_run: bool,
) -> Value {
    if !NIGHTLY_STEPS.contains(&step) {
        return json!({
            "step": step,
            "state": "missing",
            "reason": "unknown step",
            "seconds": 0,
            "model_calls": 0,
            "chars_sent": 0,
        });
    }

    if dry_run {
        return match step {
            "import_sessions" => {
                let st = crate::import::load_import_state();
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": 0,
                    "est_tokens": 0,
                    "writes": if st.consent { vec!["05 时间日志/会话摘录/…"] } else { Vec::<&str>::new() },
                    "detail": if st.consent { "import consented" } else { "import off" },
                })
            }
            "import_claude_mem" => {
                json!({"step": step, "state": "dry-run", "chars": 0, "est_tokens": 0, "writes": []})
            }
            "extract_guardrails" => {
                let v = ops::extract_guardrails_from_vault(vault, false, true, false, 0, cli_opt, model_opt);
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": 0,
                    "est_tokens": 0,
                    "writes": ["02 经验与方法/防错规则/…"],
                    "detail": v,
                })
            }
            "compile_subconscious" => {
                let v = ops::compile_subconscious_vault(vault, true).unwrap_or_else(|_| json!({}));
                json!({
                    "step": step,
                    "state": "dry-run",
                    "sends": "nothing (no model)",
                    "writes": v.get("writes").cloned().unwrap_or_else(|| json!([ "90 系统文件/自动化/下意识.md" ])),
                })
            }
            "learn_mentions" => json!({
                "step": step,
                "state": "dry-run",
                "sends": "nothing (no model)",
                "writes": [MENTIONS_OUT_REL],
            }),
            "reconsolidate" => {
                let v = run_reconsolidate(vault, true, cli_opt, model_opt);
                let ch = v.get("chars").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": ch,
                    "est_tokens": ((ch as f64) / 1.6).round() as usize,
                    "writes": v.get("writes").cloned().unwrap_or_else(|| json!([])),
                })
            }
            "consolidate_topics" => {
                let v = run_consolidate_topics(vault, true, cli_opt, model_opt);
                let ch = v.get("chars").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": ch,
                    "est_tokens": ((ch as f64) / 1.6).round() as usize,
                    "writes": v.get("writes").cloned().unwrap_or_else(|| json!([])),
                })
            }
            "answer_cards" => {
                let v = run_answer_cards(vault, true, cli_opt, model_opt);
                let ch = v.get("chars").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": ch,
                    "est_tokens": ((ch as f64) / 1.6).round() as usize,
                    "writes": v.get("writes").cloned().unwrap_or_else(|| json!([])),
                })
            }
            "skills" => {
                let v = ops::run_skills_nightly(vault, true, false, cli_opt, model_opt);
                let ch = v.get("chars").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                json!({
                    "step": step,
                    "state": "dry-run",
                    "chars": ch,
                    "est_tokens": ((ch as f64) / 1.6).round() as usize,
                    "writes": v.get("writes").cloned().unwrap_or_else(|| json!([])),
                })
            }
            "checkup" => json!({
                "step": step,
                "state": "dry-run",
                "sends": "nothing (no model)",
                "writes": ["90 系统文件/自动化/下意识体检.md"],
            }),
            "cocite" => json!({
                "step": step,
                "state": "dry-run",
                "sends": "nothing (no model)",
                "writes": ["co-citation weights in the state directory (outside the vault)"],
            }),
            "backup" => json!({
                "step": step,
                "state": "dry-run",
                "sends": "nothing (no model)",
                "writes": ["an encrypted archive in the backup folder, if one is set"],
            }),
            _ => json!({"step": step, "state": "dry-run"}),
        };
    }

    capture_usage_during(step, || match step {
        "import_sessions" => {
            let st = crate::import::load_import_state();
            if !st.consent {
                return (
                    "off".to_string(),
                    "会话导入没开（lmemory import --consent 开启）".to_string(),
                    None,
                );
            }
            let mut sub_args = vec!["--nightly".to_string()];
            if let Some(c) = cli_opt {
                sub_args.push("--cli".to_string());
                sub_args.push(c.to_string());
            }
            if let Some(m) = model_opt {
                sub_args.push("--model".to_string());
                sub_args.push(m.to_string());
            }
            let rc = crate::import::cli_import(Some(vault), &sub_args);
            if rc != 0 {
                ("failed".to_string(), format!("rc={rc}"), None)
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        "import_claude_mem" => {
            let st_p = state_dir().join("import-claude-mem.json");
            let consented = fs::read_to_string(st_p)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("consent").and_then(|b| b.as_bool()))
                .unwrap_or(false);
            let db_p = env::var("LMEMORY_CLAUDE_MEM_DB")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| expand_tilde(&s))
                .unwrap_or_else(|| crate::config::home_dir().join(".claude-mem/claude-mem.db"));
            if !consented || !db_p.is_file() {
                return (
                    "off".to_string(),
                    "claude-mem 导入没开，或本机没有 claude-mem".to_string(),
                    None,
                );
            }
            let rc = crate::import::cli_import_claude_mem(
                Some(vault),
                &["--nightly".to_string()],
            );
            if rc != 0 {
                ("failed".to_string(), format!("rc={rc}"), None)
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        "extract_guardrails" => {
            let rep = ops::extract_guardrails_from_vault(vault, false, false, true, 0, cli_opt, model_opt);
            let c = rep.get("created").and_then(|v| v.as_u64()).unwrap_or(0);
            let m = rep.get("merged").and_then(|v| v.as_u64()).unwrap_or(0);
            let s = rep.get("superseded").and_then(|v| v.as_u64()).unwrap_or(0);
            let fail_b = rep.get("llm_failed_batches").and_then(|v| v.as_u64()).unwrap_or(0);
            let cands = rep.get("candidates").and_then(|v| v.as_u64()).unwrap_or(0);
            let st = if fail_b == 0 {
                "ok"
            } else if c + m + s > 0 {
                "partial"
            } else if cands > 0 {
                "failed"
            } else {
                "ok"
            };
            let detail = if fail_b > 0 {
                format!("created={c}, merged={m}, superseded={s}, failed_batches={fail_b}")
            } else {
                format!("created={c}, merged={m}, superseded={s}")
            };
            (st.to_string(), detail, None)
        }
        "compile_subconscious" => match ops::compile_subconscious_vault(vault, false) {
            Ok(_) => ("ok".to_string(), String::new(), None),
            Err(e) => ("failed".to_string(), e, None),
        },
        "learn_mentions" => {
            let v = run_learn_mentions(vault, false);
            if v.get("learning").and_then(|x| x.as_str()) == Some("off")
                && v.get("events").and_then(|x| x.as_u64()) == Some(0)
            {
                (
                    "off".to_string(),
                    "学说法没开（LMEMORY_RECALL_LEARN=1 开启）".to_string(),
                    None,
                )
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        "reconsolidate" => {
            let v = run_reconsolidate(vault, false, cli_opt, model_opt);
            match v.get("status").and_then(|x| x.as_str()) {
                Some("skipped") => (
                    "skipped".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("deferred") => (
                    "deferred".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("failed") => (
                    "partial".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                _ => ("ok".to_string(), String::new(), None),
            }
        }
        "consolidate_topics" => {
            let v = run_consolidate_topics(vault, false, cli_opt, model_opt);
            match v.get("status").and_then(|x| x.as_str()) {
                Some("skipped") => (
                    "skipped".to_string(),
                    v.get("error")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("deferred") => (
                    "deferred".to_string(),
                    v.get("error")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("failed") => (
                    "partial".to_string(),
                    v.get("error")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                _ => ("ok".to_string(), String::new(), None),
            }
        }
        "answer_cards" => {
            let v = run_answer_cards(vault, false, cli_opt, model_opt);
            match v.get("status").and_then(|x| x.as_str()) {
                Some("skipped") => (
                    "skipped".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("deferred") => (
                    "deferred".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                Some("failed") => (
                    "partial".to_string(),
                    v.get("why")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    None,
                ),
                _ => ("ok".to_string(), String::new(), None),
            }
        }
        "skills" => {
            let row = ops::run_skills_nightly(vault, false, false, cli_opt, model_opt);
            if row.get("skills").and_then(|x| x.as_str()) == Some("off") {
                return (
                    "off".to_string(),
                    "技能没开（LMEMORY_SKILLS=1 开启）".to_string(),
                    Some(row),
                );
            }
            let drafting = row.get("drafting").and_then(|x| x.as_str()).unwrap_or("");
            let why = row.get("why").and_then(|x| x.as_str()).unwrap_or("");
            match drafting {
                "failed" => (
                    "partial".to_string(),
                    format!("技能起草的模型调用失败：{why}"),
                    Some(row),
                ),
                "deferred" | "skipped" => (
                    drafting.to_string(),
                    format!("技能起草：{why}"),
                    Some(row),
                ),
                _ => ("ok".to_string(), String::new(), Some(row)),
            }
        }
        "checkup" => {
            let rc = ops::cli_checkup(Some(vault), &[]);
            if rc != 0 {
                ("failed".to_string(), format!("rc={rc}"), None)
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        "cocite" => {
            let rc = ops::cli_cocite(Some(vault), &[]);
            if rc != 0 {
                ("failed".to_string(), format!("rc={rc}"), None)
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        "backup" => {
            let bstat = ops::backup_status_summary();
            if bstat == "off" {
                return (
                    "off".to_string(),
                    "备份没开（lmemory backup init --dir <文件夹> 开启）".to_string(),
                    None,
                );
            }
            let rc = ops::cli_backup(Some(vault), &["run".to_string()]);
            if rc != 0 {
                ("failed".to_string(), "备份执行失败".to_string(), None)
            } else {
                ("ok".to_string(), String::new(), None)
            }
        }
        _ => ("ok".to_string(), String::new(), None),
    })
}

fn overall_nightly_state(results: &[Value]) -> &'static str {
    let mut has_failed = false;
    let mut has_degraded = false;
    let mut has_skipped = false;
    for r in results {
        match r.get("state").and_then(|x| x.as_str()).unwrap_or("ok") {
            "failed" | "missing" => has_failed = true,
            "ok" | "off" => {}
            "skipped" | "deferred" => has_skipped = true,
            _ => has_degraded = true,
        }
    }
    if has_failed {
        "failed"
    } else if has_degraded {
        "degraded"
    } else if has_skipped {
        "skipped"
    } else {
        "ok"
    }
}

fn write_nightly_report(
    vault: &Path,
    results: &[Value],
    state: &str,
    lane_name: &str,
    at: &str,
) {
    let mut lines = vec![
        "---".to_string(),
        "title: 夜间维护".to_string(),
        "status: generated".to_string(),
        format!("nightly_at: {at}"),
        format!("nightly: {state}"),
        format!("lane: {lane_name}"),
        "---".to_string(),
        String::new(),
        "# 夜间维护".to_string(),
        String::new(),
        "机器生成，每晚覆盖。只记元数据（步骤、结果、调用次数、发出的字数），不记内容。".to_string(),
        String::new(),
        format!("结果：**{state}**（通道：{lane_name}）"),
        String::new(),
    ];

    // Channel info
    let h_on = if llm::host_cli_on() {
        "on"
    } else {
        "off (LMEMORY_HOST_CLI=0)"
    };
    lines.push(format!(
        "借用已登录的 agent 命令行（订阅额度）：{h_on}，今天 {} / {} 次，每次见 `{}`。",
        llm::host_calls_today(),
        llm::host_cli_max(),
        llm::HOST_LOG_PAGE
    ));
    lines.push(String::new());
    if lane_name == "none" {
        lines.push(format!(
            "没有可用的模型通道（没有 API key，也没找到已登录的 agent 命令行），这些功能没开：{}。召回、纠错捕获、经验摘要、agent 自己写卡和笔记照常。",
            llm::NEEDS_MODEL.join("、")
        ));
        lines.push(String::new());
    }

    // Duplicate experience cards
    let dups = experience_near_duplicates(vault);
    if !dups.is_empty() {
        lines.push(
            "经验卡可能重复（通用说法用词大半相同；要合并就留一张、另一张标 `status: retired`，这里不自动删）："
                .to_string(),
        );
        lines.push(String::new());
        for (ida, rela, idb, relb, sim) in dups.into_iter().take(10) {
            lines.push(format!(
                "- 〔{ida}〕[[{}]] ≈ 〔{idb}〕[[{}]]（{sim}）",
                rela.trim_end_matches(".md"),
                relb.trim_end_matches(".md")
            ));
        }
        lines.push(String::new());
    }

    // Skill lines
    if let Some(sk_row) = results
        .iter()
        .find(|r| r.get("step").and_then(|x| x.as_str()) == Some("skills"))
        .and_then(|r| r.get("skills"))
    {
        lines.extend(skill_report_lines(sk_row));
    }

    // KB auto summary
    if kb::kb_auto_on(vault) {
        if let Ok(con) = index::connect(&index::cache_path(vault)) {
            let auto_cnt: i64 = con
                .query_row(
                    "SELECT COUNT(*) FROM docs_meta WHERE kb_kind = 'auto'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if auto_cnt > 0 {
                lines.push(format!(
                    "自动认出的参考资料（别人写的文章、剪藏、译稿，不算你定过的事）：共 {auto_cnt} 页。认错了就 `lmemory kb mine 页面或文件夹`。"
                ));
                lines.push(String::new());
            }
        }
    }

    // Hot / cold decay
    let hot_rep = run_hot_pass(vault, true);
    lines.extend(hot_report_lines(&hot_rep));

    lines.push("| 步骤 | 结果 | 模型调用 / 发出 | 秒 | 原因 |".to_string());
    lines.push("|---|---|---|---|---|".to_string());
    for r in results {
        let step_s = r.get("step").and_then(|x| x.as_str()).unwrap_or("");
        let st_s = r.get("state").and_then(|x| x.as_str()).unwrap_or("");
        let mc = r.get("model_calls").and_then(|x| x.as_u64()).unwrap_or(0);
        let cs = r.get("chars_sent").and_then(|x| x.as_u64()).unwrap_or(0);
        let mut cost = format!("{mc} 次 / {cs} 字");
        if let Some(tok) = r.get("tokens").and_then(|x| x.as_u64()) {
            cost.push_str(&format!(" / {tok} tokens"));
        }
        let secs = r.get("seconds").and_then(|x| x.as_u64()).unwrap_or(0);
        let reason = r
            .get("reason")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .replace('|', "／");
        lines.push(format!("| {step_s} | {st_s} | {cost} | {secs} | {reason} |"));
    }
    lines.push(String::new());
    lines.push(
        "发出的内容：规则页 / 主题页全文（问答卡）、主题证据（主题档案）、路由器没答好的查询原文（夜间学习）；开了会话导入并选了提炼时，还有昨天会话的脱敏摘录。`LMEMORY_NIGHTLY=0` 关掉；`lmemory nightly --dry-run` 先看会发什么。"
            .to_string(),
    );
    lines.push(String::new());

    let out_p = zones::path(vault, REPORT_REL);
    let _ = atomic_write(&out_p, lines.join("\n").as_bytes());
}

pub fn cli_nightly(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut cli_ov: Option<String> = None;
    let mut model_ov: Option<String> = None;
    let mut steps_arg: Option<String> = None;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--cli" if i + 1 < args.len() => {
                cli_ov = Some(args[i + 1].clone());
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_ov = Some(args[i + 1].clone());
                i += 2;
            }
            "--steps" if i + 1 < args.len() => {
                steps_arg = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--steps=") => {
                steps_arg = Some(s["--steps=".len()..].to_string());
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault");
        return 2;
    };

    if let Some(ref c) = cli_ov {
        env::set_var("LMEMORY_LEARN_CLI", c);
    }
    if let Some(ref m) = model_ov {
        env::set_var("LMEMORY_LEARN_MODEL", m);
    }

    let (_, lane_name) = llm::has_model_lane(Some(&v));
    let requested: Vec<String> = match steps_arg {
        Some(ref raw) => raw
            .split(',')
            .map(normalize_step_name)
            .filter(|s| !s.is_empty())
            .collect(),
        None => NIGHTLY_STEPS.iter().map(|s| s.to_string()).collect(),
    };

    let health_p = zones::path(&v, HEALTH_REL);
    if !dry_run {
        let now_s = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        patch_health_frontmatter(
            &health_p,
            &[("nightly", "running".to_string()), ("nightly_at", now_s)],
        );
    }

    let mut results = Vec::with_capacity(requested.len());
    for step in &requested {
        results.push(execute_nightly_step(
            step,
            &v,
            cli_ov.as_deref(),
            model_ov.as_deref(),
            dry_run,
        ));
    }

    if dry_run {
        let total_chars: usize = results
            .iter()
            .map(|r| r.get("chars").and_then(|x| x.as_u64()).unwrap_or(0) as usize)
            .sum();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "lane": lane_name,
                "est_tokens_total": ((total_chars as f64) / 1.6).round() as usize,
                "steps": results,
            }))
            .unwrap_or_default()
        );
        return 0;
    }

    let state = overall_nightly_state(&results);
    let at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    write_nightly_report(&v, &results, state, &lane_name, &at);

    let is_full_steps = requested.len() == NIGHTLY_STEPS.len()
        && requested
            .iter()
            .zip(NIGHTLY_STEPS.iter())
            .all(|(a, b)| a == b);
    let mut h_fields = vec![
        ("nightly", state.to_string()),
        ("nightly_at", at.clone()),
    ];
    if state == "ok" && is_full_steps {
        h_fields.push(("nightly_last_ok_at", at));
    }
    patch_health_frontmatter(&health_p, &h_fields);

    let notify_msg = match state {
        "skipped" => Some(
            "夜间整理有步骤跳过或延期，原因见知识库「夜间维护」。 / Some nightly steps were skipped or deferred. See 夜间维护 in the vault.",
        ),
        "failed" => Some(
            "今晚的夜间整理出错了，原因在知识库「90 系统文件/自动化/夜间维护」。 / Nightly upkeep failed; see 夜间维护 in the vault.",
        ),
        "degraded" => Some(
            "夜间整理有步骤部分失败，原因见知识库「夜间维护」。 / Nightly upkeep partially failed. See 夜间维护 in the vault.",
        ),
        _ => None,
    };
    if let Some(msg) = notify_msg {
        send_desktop_notification(msg, &format!("nightly-{state}"));
    }

    println!(
        "{}",
        json!({
            "nightly": state,
            "lane": lane_name,
            "steps": results,
        })
    );
    if matches!(state, "failed" | "degraded") {
        1
    } else {
        0
    }
}

// ============================================================================
// Daily Evolution (`extras/host-daily-evolution/run.sh` + `daily_seal.py`)
// ============================================================================

fn is_day_sealed(vault: &Path, day: NaiveDate) -> bool {
    let month_dir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string());
    if !month_dir.is_dir() {
        return false;
    }
    let dd = day.format("%d").to_string();
    for entry in fs::read_dir(month_dir).ok().into_iter().flatten().flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Some(caps) = DAY_NOTE_RE.captures(&fname) else {
            continue;
        };
        if &caps[1] != dd {
            continue;
        }
        let fname_low = fname.to_lowercase();
        if fname_low.contains("待总结")
            || fname_low.contains("to-summarize")
            || fname_low.contains("to_summarize")
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let (meta, body) = split_frontmatter(&raw);
        let st = meta
            .get("status")
            .map(|s| s.to_lowercase().replace('_', "-"))
            .unwrap_or_default();
        if st != "to-summarize" && !body.trim().is_empty() {
            return true;
        }
    }
    false
}

fn write_pending_daily_stub(vault: &Path, day: NaiveDate, reason: &str) {
    if is_day_sealed(vault, day) {
        return;
    }
    let month_dir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string());
    let _ = fs::create_dir_all(&month_dir);
    let dd = day.format("%d").to_string();
    let ymd = day.format("%Y-%m-%d").to_string();
    let stub = month_dir.join(format!("{dd}｜待总结.md"));
    let body = format!(
        "---\ntitle: \"{ymd} 待总结\"\nstatus: to-summarize\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 待总结\n\n- 封账暂未完成：{reason}\n"
    );
    let _ = atomic_write(&stub, body.as_bytes());
}

fn try_seal_day_with_model(
    vault: &Path,
    day: NaiveDate,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Result<(), String> {
    if is_day_sealed(vault, day) {
        return Ok(());
    }
    let ymd = day.format("%Y-%m-%d").to_string();
    let excerpt_dir = zones::path(vault, "05 时间日志/会话摘录");
    let mut snippets = Vec::new();
    if excerpt_dir.is_dir() {
        let mut files: Vec<PathBuf> = fs::read_dir(&excerpt_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.is_file()
                    && p.file_name().map_or(false, |n| {
                        let s = n.to_string_lossy();
                        s.starts_with(&ymd) && s.ends_with(".md")
                    })
            })
            .collect();
        files.sort();
        for f in files.into_iter().take(12) {
            if let Ok(raw) = fs::read_to_string(&f) {
                let rel = f
                    .strip_prefix(vault)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let red_raw = redact(&raw);
                let (_, b) = split_frontmatter(&red_raw);
                let cut: String = b.trim().chars().take(1800).collect();
                if !cut.is_empty() {
                    snippets.push(format!("### {rel}\n{cut}"));
                }
            }
        }
    }

    if snippets.is_empty() {
        // Seal quiet day deterministically without hallucinating events
        let month_dir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string());
        let _ = fs::create_dir_all(&month_dir);
        let dd = day.format("%d").to_string();
        let dst = month_dir.join(format!("{dd}｜每日记录.md"));
        let doc = format!(
            "---\ntitle: \"{ymd} 每日记录\"\ntype: daily-log\nstatus: active\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 每日记录\n\n- 当日无新增会话摘录或变更记录。\n"
        );
        atomic_write(&dst, doc.as_bytes()).map_err(|e| e.to_string())?;
        return Ok(());
    }

    let prompt = format!(
        "请根据以下 {ymd} 的真实会话摘录与笔记，写一份简明准确的每日封账总结（Markdown 正文，包含「## 今日定下的事」与「## 进展与记录」，每条带 [[来源路径去掉.md]]，不编造未出现的内容）：\n\n{}",
        snippets.join("\n\n")
    );
    let summary_md = llm::complete(Some(vault), &prompt, "daily_evolution", cli_opt, model_opt)?;
    let month_dir = zones::path(vault, "05 时间日志").join(day.format("%Y-%m").to_string());
    let _ = fs::create_dir_all(&month_dir);
    let dd = day.format("%d").to_string();
    let dst = month_dir.join(format!("{dd}｜每日总结.md"));
    let doc = format!(
        "---\ntitle: \"{ymd} 每日总结\"\ntype: daily-log\nstatus: active\ndate: {ymd}\nsource: lmemory-daily-evolution\n---\n\n# {ymd} 每日总结\n\n{}\n",
        summary_md.trim()
    );
    atomic_write(&dst, doc.as_bytes()).map_err(|e| e.to_string())?;
    let stub = month_dir.join(format!("{dd}｜待总结.md"));
    if stub.is_file() {
        let _ = fs::remove_file(&stub);
    }
    Ok(())
}

pub fn cli_daily_evolution(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut dry_run = false;
    let mut cli_ov: Option<String> = None;
    let mut model_ov: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--cli" if i + 1 < args.len() => {
                cli_ov = Some(args[i + 1].clone());
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_ov = Some(args[i + 1].clone());
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("Lmemory: LMEMORY_VAULT (or OBSIDIAN_VAULT) is not set. Timer on; distill skipped.");
        return 0;
    };
    if !v.is_dir() {
        eprintln!("Lmemory: vault directory does not exist: {}", v.display());
        return 1;
    }

    llm::move_page_keys(&v);
    let (has_lane, lane_desc) = llm::has_model_lane(Some(&v));
    let target_day = effective_today() - ChronoDuration::days(1);
    let key_page = zones::path(&v, "90 系统文件/自动化/自进化钥匙.md");

    if dry_run {
        println!(
            "{}",
            json!({
                "key_page": key_page.display().to_string(),
                "key": if has_lane { "present" } else { "missing" },
                "writer": if has_lane { "present" } else { "missing" },
                "lane": lane_desc,
                "target_day": target_day.format("%Y-%m-%d").to_string(),
                "already_sealed": is_day_sealed(&v, target_day),
            })
        );
        let mut n_args = vec!["--dry-run".to_string()];
        if let Some(c) = &cli_ov {
            n_args.push("--cli".to_string());
            n_args.push(c.clone());
        }
        if let Some(m) = &model_ov {
            n_args.push("--model".to_string());
            n_args.push(m.clone());
        }
        let _ = cli_nightly(Some(&v), &n_args);
        return 0;
    }

    let health_p = zones::path(&v, HEALTH_REL);
    patch_health_frontmatter(
        &health_p,
        &[
            (
                "self_evolution_key",
                if has_lane { "present" } else { "missing" }.to_string(),
            ),
            (
                "lmemory_writer",
                if has_lane { "present" } else { "missing" }.to_string(),
            ),
        ],
    );

    let mut seal_rc = 0;
    if !is_day_sealed(&v, target_day) {
        if !has_lane {
            let pending_keys = llm::pending_key_names();
            let note = if !pending_keys.is_empty() {
                format!(
                    "你贴的 key 认不出是哪家服务，还没生效：打开 {}，把 {} 改成对应的名字。",
                    keys_file().display(),
                    pending_keys[0]
                )
            } else {
                "昨天没有封账：没有可用的模型。登录一个 AI 编程工具（如 Claude Code），或把 API key 贴到知识库的「自进化钥匙」页。"
                    .to_string()
            };
            send_desktop_notification(&note, "no-writer");
            write_pending_daily_stub(&v, target_day, "no callable model lane configured");
        } else if let Err(e) =
            try_seal_day_with_model(&v, target_day, cli_ov.as_deref(), model_ov.as_deref())
        {
            write_pending_daily_stub(&v, target_day, &e);
            if !e.starts_with("skipped:") && !e.starts_with("deferred:") {
                seal_rc = 1;
            }
        }
    }

    let sealed_now = is_day_sealed(&v, target_day);
    let seal_state = if sealed_now {
        "sealed"
    } else if seal_rc != 0 {
        "failed"
    } else {
        "deferred"
    };
    let ymd = target_day.format("%Y-%m-%d").to_string();
    let now_s = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let mut seal_fields = vec![
        ("daily_seal_status", seal_state.to_string()),
        ("daily_seal_target", ymd.clone()),
        ("daily_seal_at", now_s),
    ];
    if sealed_now {
        seal_fields.push(("daily_seal_last_ok", ymd.clone()));
    }
    patch_health_frontmatter(&health_p, &seal_fields);
    eprintln!("Lmemory: daily seal {seal_state} for {ymd}.");

    if env_flag_on("LMEMORY_NIGHTLY", true) {
        let mut n_args = Vec::new();
        if let Some(c) = cli_ov {
            n_args.push("--cli".to_string());
            n_args.push(c);
        }
        if let Some(m) = model_ov {
            n_args.push("--model".to_string());
            n_args.push(m);
        }
        let night_rc = cli_nightly(Some(&v), &n_args);
        if night_rc != 0 {
            eprintln!("Lmemory: nightly runner failed (rc={night_rc})");
            if seal_rc == 0 {
                seal_rc = night_rc;
            }
        }
    }

    seal_rc
}

// ============================================================================
// Alias Candidate Generator (`propose_aliases.py`)
// ============================================================================

fn alias_words_of(title: &str, meta_terms: &str) -> Vec<String> {
    let mut raw: Vec<String> = vec![title.to_string()];
    raw.extend(TITLE_SPLIT_RE.split(title).map(String::from));
    raw.extend(
        meta_terms
            .split(&[';', '；', ',', '，'][..])
            .map(String::from),
    );
    let mut out = Vec::new();
    for item in raw {
        let w: String = item
            .nfkc()
            .collect::<String>()
            .trim()
            .trim_matches(&['#', '*', '`', '"', '\''][..])
            .to_string();
        let cnt = w.chars().count();
        let cap = if has_cjk(&w) { 12 } else { 24 };
        if cnt < 2
            || cnt > cap
            || w.chars().all(|c| c.is_ascii_digit())
            || DATE_ONLY_RE.is_match(&w)
        {
            continue;
        }
        if ZH_QUERY_STOP.contains(w.as_str())
            || matches!(w.to_lowercase().as_str(), "md" | "readme" | "index")
        {
            continue;
        }
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

fn filter_free_aliases(
    cands: &[String],
    rel: &str,
    rows: &[canonical::AliasRow],
    taken: &HashSet<String>,
    vault: &Path,
) -> Vec<String> {
    let mut keep = Vec::new();
    for alias in cands {
        let norm = compact_norm(alias);
        if norm.is_empty() || taken.contains(&norm) {
            continue;
        }
        match canonical::try_lock(vault, alias, rows) {
            Ok(Some(hit)) if hit.rel != rel => continue,
            Err(_) => continue,
            _ => keep.push(alias.clone()),
        }
    }
    keep
}

pub fn cli_propose_aliases(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut limit = 40usize;
    let mut use_model = false;
    let mut apply_flag = false;
    let mut out_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse().unwrap_or(40);
                i += 2;
            }
            "--model" => {
                use_model = true;
                i += 1;
            }
            "--apply" => {
                apply_flag = true;
                i += 1;
            }
            "--out" if i + 1 < args.len() => {
                out_override = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault");
        return 2;
    };

    let (table_p, table_exists) = canonical::map_path_for(&v);
    let checklist_p = out_override.unwrap_or_else(|| zones::path(&v, ALIAS_CHECKLIST_REL));

    if apply_flag {
        if !checklist_p.is_file() || !table_exists || !table_p.is_file() {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &json!({"applied": 0, "reason": "no checklist or no alias table"})
                )
                .unwrap_or_default()
            );
            return 0;
        }
        let lock_p = table_p
            .parent()
            .unwrap_or(&v)
            .join("canonical_sources.lock.json");
        if lock_p.is_file() {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "applied": 0,
                    "reason": format!("alias table is locked by another writer: {}", lock_p.display()),
                }))
                .unwrap_or_default()
            );
            return 0;
        }

        let mut rows = canonical::load_rows(&v);
        let mut taken: HashSet<String> = rows
            .iter()
            .flat_map(|r| r.aliases.iter().map(|a| compact_norm(a)))
            .collect();
        let mut used_ids: HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
        let mut added = Vec::new();
        let mut refused = Vec::new();
        let mut rest_lines = Vec::new();

        let raw_chk = fs::read_to_string(&checklist_p).unwrap_or_default();
        for line in raw_chk.lines() {
            let Some(caps) = CHECKLIST_ROW_RE.captures(line) else {
                rest_lines.push(line.to_string());
                continue;
            };
            if &caps[1] == " " {
                rest_lines.push(line.to_string());
                continue;
            }
            let row_str = &caps[2];
            let parts: Vec<&str> = row_str.splitn(4, '|').collect();
            if parts.len() < 4 {
                rest_lines.push(line.to_string());
                continue;
            }
            let cid = parts[0].trim().to_string();
            let aliases: Vec<String> = parts[1]
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let rel = parts[2].trim().to_string();
            let anchor = parts[3].trim().to_string();

            let real_r = zones::real(&v, &rel);
            let mut why = String::new();
            if !v.join(&real_r).is_file() && !v.join(&rel).is_file() {
                why = "page missing".to_string();
            } else if used_ids.contains(&cid) {
                why = format!("id {cid} taken");
            } else {
                let free = filter_free_aliases(&aliases, &real_r, &rows, &taken, &v);
                if free != aliases {
                    let bad: Vec<String> = aliases
                        .iter()
                        .filter(|a| !free.contains(a))
                        .cloned()
                        .collect();
                    why = format!("alias taken or would lock another page: {}", bad.join(";"));
                }
            }

            if !why.is_empty() {
                refused.push(json!({"row": row_str, "why": why}));
                rest_lines.push(line.to_string());
                continue;
            }

            let formatted_row = format!("{cid}|{}|{rel}|{anchor}", aliases.join(";"));
            added.push(formatted_row);
            for a in &aliases {
                taken.insert(compact_norm(a));
            }
            used_ids.insert(cid.clone());
            rows.push(canonical::AliasRow {
                id: cid,
                aliases,
                rel: real_r,
                anchor,
            });
        }

        if !added.is_empty() {
            let cur_tbl = fs::read_to_string(&table_p).unwrap_or_default();
            let nl = if cur_tbl.is_empty() || cur_tbl.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            let new_tbl = format!("{cur_tbl}{nl}{}\n", added.join("\n"));
            let _ = atomic_write(&table_p, new_tbl.as_bytes());
            let _ = atomic_write(
                &checklist_p,
                format!("{}\n", rest_lines.join("\n")).as_bytes(),
            );
        }

        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "applied": added.len(),
                "rows": added,
                "refused": refused,
                "table": table_p.display().to_string(),
            }))
            .unwrap_or_default()
        );
        return 0;
    }

    // Propose mode
    let rows = if table_exists {
        canonical::load_rows(&v)
    } else {
        Vec::new()
    };
    let locked_rels: HashSet<String> = rows.iter().map(|r| r.rel.clone()).collect();
    let taken: HashSet<String> = rows
        .iter()
        .flat_map(|r| r.aliases.iter().map(|a| compact_norm(a)))
        .collect();

    let mut demand: HashMap<String, usize> = HashMap::new();
    if let Ok(qraw) = fs::read_to_string(state_dir().join("queries.jsonl")) {
        for ln in qraw.lines() {
            if let Ok(row) = serde_json::from_str::<Value>(ln) {
                if row.get("status").and_then(|x| x.as_str()) != Some("canonical-match") {
                    if let Some(top) = row.get("top").and_then(|x| x.as_str()) {
                        *demand.entry(top.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    let Ok(mut con) = index::connect(&index::cache_path(&v)) else {
        eprintln!("failed to open recall index");
        return 1;
    };
    let _ = index::refresh(&v, &mut con, false);

    let mut pages: Vec<(String, String, String, String)> = Vec::new();
    if let Ok(mut stmt) = con.prepare(
        "SELECT rel, tier, status, how FROM docs_meta WHERE tier IN ('rule', 'topic') AND kb_kind = ''",
    ) {
        if let Ok(qrows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        }) {
            for (rel, tier, status, how) in qrows.flatten() {
                if locked_rels.contains(&rel) || DEAD_STATUSES.contains(&status.as_str()) {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(v.join(&rel)) {
                    let (meta, _) = split_frontmatter(&raw);
                    if !is_secret_page(&zones::canon(&v, &rel), &meta) {
                        pages.push((rel, tier, status, how));
                    }
                }
            }
        }
    }

    pages.sort_by(|a, b| {
        let da = demand.get(&a.0).copied().unwrap_or(0);
        let db = demand.get(&b.0).copied().unwrap_or(0);
        db.cmp(&da)
            .then_with(|| (a.1 != "rule").cmp(&(b.1 != "rule")))
            .then_with(|| a.0.cmp(&b.0))
    });
    pages.truncate(limit);

    let mut model_map: HashMap<String, Vec<String>> = HashMap::new();
    if use_model && !pages.is_empty() {
        for chunk in pages.chunks(20) {
            let mut prompt = String::from(
                "给下面每一页想 2–4 个「锁名词」（2–8 个字的短名词，不要句子和泛词）。只输出 JSON：{\"<页面路径>\": [\"名词\", ...]}\n\n",
            );
            for (rel, _, _, _) in chunk {
                if let Ok(raw) = fs::read_to_string(v.join(rel)) {
                    let red_raw = redact(&raw);
                    let (_, b) = split_frontmatter(&red_raw);
                    let snip: String = b.trim().chars().take(600).collect();
                    prompt.push_str(&format!("### {rel}\n{snip}\n"));
                }
            }
            if let Ok(reply) = llm::complete(Some(&v), &prompt, "propose_aliases", None, None) {
                if let (Some(s), Some(e)) = (reply.find('{'), reply.rfind('}')) {
                    if s <= e {
                        if let Ok(val) = serde_json::from_str::<Value>(&reply[s..=e]) {
                            if let Some(obj) = val.as_object() {
                                for (k, arr_v) in obj {
                                    if let Some(arr) = arr_v.as_array() {
                                        let list: Vec<String> = arr
                                            .iter()
                                            .filter_map(|x| x.as_str().map(String::from))
                                            .collect();
                                        model_map.insert(k.clone(), list);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let max_q_id: usize = rows
        .iter()
        .filter_map(|r| r.id.strip_prefix('Q').and_then(|n| n.parse::<usize>().ok()))
        .max()
        .unwrap_or(0);

    let mut proposed_norms = HashSet::new();
    let mut drafts = Vec::new();
    for (rel, tier, _, how) in &pages {
        let raw = fs::read_to_string(v.join(rel)).unwrap_or_default();
        let (meta, _) = split_frontmatter(&raw);
        let title = meta.get("title").cloned().unwrap_or_else(|| {
            Path::new(rel)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let terms = meta
            .get("topic_terms")
            .or_else(|| meta.get("aliases"))
            .cloned()
            .unwrap_or_default();
        let mut raw_cands = model_map.remove(rel).unwrap_or_default();
        for w in alias_words_of(&title, &terms) {
            if !raw_cands.contains(&w) {
                raw_cands.push(w);
            }
        }
        let filtered: Vec<String> = filter_free_aliases(&raw_cands, rel, &rows, &taken, &v)
            .into_iter()
            .filter(|c| {
                let n = compact_norm(c);
                !n.is_empty() && !proposed_norms.contains(&n)
            })
            .take(5)
            .collect();
        for c in &filtered {
            proposed_norms.insert(compact_norm(c));
        }
        if !filtered.is_empty() {
            let anchor_src = if how.is_empty() { &title } else { how };
            let anchor: String = anchor_src.replace('|', "／").chars().take(40).collect();
            drafts.push((
                rel.clone(),
                tier.clone(),
                demand.get(rel).copied().unwrap_or(0),
                filtered,
                anchor,
            ));
        }
    }

    let mut out_lines = vec![
        "---".to_string(),
        "title: 别名候选".to_string(),
        "status: generated".to_string(),
        format!("table: {}", table_p.display()),
        "---".to_string(),
        String::new(),
        "# 别名候选".to_string(),
        String::new(),
        "机器起草，**不会自动进别名表**。把要的行改成 `- [x]`，可以先删改名词，然后运行 `lmemory propose-aliases --apply`：勾过的行再核一遍后追加进别名表。"
            .to_string(),
        String::new(),
    ];
    for (idx, (rel, tier, n, cands, anchor)) in drafts.iter().enumerate() {
        let cid = format!("Q{:02}", max_q_id + idx + 1);
        out_lines.push(format!("<!-- {tier}，需求 {n} 次 -->"));
        out_lines.push(format!("- [ ] {cid}|{}|{rel}|{anchor}", cands.join(";")));
    }
    out_lines.push(String::new());
    let _ = atomic_write(&checklist_p, out_lines.join("\n").as_bytes());

    println!(
        "{}",
        json!({
            "checklist": checklist_p.display().to_string(),
            "pages": drafts.len(),
        })
    );
    0
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*CLAUSE_SPLIT_RE,
        &*WORD_RUN_RE,
        &*LOG_PATH_RE,
        &*WIKILINK_FULL_RE,
        &*DAY_NOTE_RE,
        &*CHECKLIST_ROW_RE,
        &*TITLE_SPLIT_RE,
        &*DATE_ONLY_RE,
    ] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_card_rejects_secret_in_alts_and_allows_multilingual_aliases() {
        let page = "每天 00:05 自动执行日志封账与状态校验。";
        assert!(!validate_answer_card(
            "什么时候日志封账？",
            &["sk-1234567890abcdef".to_string()],
            "每天 00:05。",
            page
        ));
        assert!(validate_answer_card(
            "什么时候日志封账？",
            &["When does daily sealing run?".to_string()],
            "每天 00:05。",
            page
        ));
        let aliases = alias_words_of("데이터베이스백업규칙｜Café-München-Setup", "");
        assert!(aliases.iter().any(|a| a == "Café-München-Setup"));
        assert!(aliases.iter().any(|a| a == "데이터베이스백업규칙"));
    }
}
