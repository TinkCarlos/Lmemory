use crate::associate::{self, supersede_sides};
use crate::canonical;
use crate::config::{
    acquire_vault_lock, atomic_write, env_flag_on, expand_tilde, home_dir, keys_file,
    load_keys_env, project_root, sha256_hex, state_dir, vault_path, vault_settings,
};
use crate::index;
use crate::markdown::{
    extract_wikilinks, in_force, parse_page_turns, split_frontmatter, tier_of, DEAD_STATUSES,
};
use crate::recall;
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{
    compact_norm, is_cjk, is_cjk_bigram, tokens, EN_STOP, LEXICON_CONTENT_ZH, LEXICON_GENERIC_ZH,
    ZH_QUERY_STOP,
};
use crate::zones::{self, experience_rel, normalize_inside_vault, skills_rel};
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

const LEDGER_REL: &str = "90 系统文件/自动化/记忆变更记录.md";
const LEDGER_ARCHIVE_DIR: &str = "90 系统文件/自动化/记忆变更记录";
const LEDGER_ROTATE_BYTES: u64 = 262_144;
const JOURNAL_REL: &str = "90 系统文件/自动化/团队变更.jsonl";
const NOTES_DIR_REL: &str = "05 时间日志/会话摘录";
const CORR_LOG_REL: &str = "90 系统文件/Agent记忆/纠错与取代记录.md";
const EXP_USES_REL: &str = "90 系统文件/自动化/经验卡使用记录.jsonl";
const SUBCONSCIOUS_REL: &str = "90 系统文件/自动化/下意识.md";
const CHECKUP_REL: &str = "90 系统文件/自动化/下意识体检.md";

const SMALL_PAGE_LINES: usize = 12;
const TEXT_MAX_CHARS: usize = 500;
const CHAIN_MAX_STEPS: usize = 100_000;

const DRAFT_EVIDENCE: usize = 3;
const GROUP_MIN: usize = 2;
const PROMOTE_ADOPTED: usize = 2;
const WITHDRAW_DAYS: i64 = 45;
const WITHDRAW_OFFERED: usize = 4;
const SINK_OFFERED: usize = 2;
const MAX_SKILL_DRAFTS: usize = 3;
const LIST_ACTIVE_SKILLS: usize = 15;
const LIST_DRAFT_SKILLS: usize = 5;
const SKILL_PROMPT_MAX: usize = 24_000;

const BACKUP_PASS_KEY: &str = "LMEMORY_BACKUP_PASSPHRASE";
const BACKUP_DIR_KEY: &str = "LMEMORY_BACKUP_DIR";
const BACKUP_ITER: u32 = 600_000;
const BACKUP_SUFFIX: &str = ".tar.gz.enc";
const BACKUP_LINKS_MANIFEST: &str = ".lmemory-links.json";

static GENERIC_CORR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)改成|改为|改回|改用|换成|换回|换用|以后都|以后一律|一律|锁死|不要再|别再|记住|纠正|纠错|搞错|说错|弄错|你错了|不对|应该是|原来|现在|之前|以后|然后|另外|可以的话|帮我|一下|这个|那个|那就|就|好的|from now on|instead of|that'?s wrong|don'?t|never|always|use",
    )
    .unwrap()
});
static TIME_STAMP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[（(]\s*\d{1,2}:\d{2}\s*[)）]|\b\d{1,2}:\d{2}\b").unwrap());
static DISTINCT_TERM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[A-Za-z0-9][A-Za-z0-9.+_-]*").unwrap());
static CJK_RUN_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\u4e00-\u9fff]+").unwrap());
static PENDING_CAND_ZH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^- （(\d{2}:\d{2})）(.*) — 项目 (.*?)，会话 `(?:claude|codex|cursor|antigravity|pi):([0-9A-Za-z?-]+)`，命中「(.*?)」，(.+)$")
        .unwrap()
});
static PENDING_CAND_EN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^- \((\d{2}:\d{2})\) (.*) — project (.*?), session `(?:claude|codex|cursor|antigravity|pi):([0-9A-Za-z?-]+)`, cue "(.*?)", (.+)$"#)
        .unwrap()
});
static EXP_FIELD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*[-*]\s*(处境|做法|结果|通用说法|适用于|出处|Situation|Action|Result|Lesson|When|Source)\s*[:：]\s*(.+)$")
        .unwrap()
});
static SPLIT_PHRASE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[;；,，、/|]").unwrap());
static FIGURE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+(?:[.:/×x]\d+)*").unwrap());
static SECRET_SHAPE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(sk-[A-Za-z0-9_-]{12,}|bearer\s+\S+|api[_-]?key\s*[=:]|password\s*[=:]|token\s*[=:])",
    )
    .unwrap()
});
static LONG_RUN_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z0-9_-]{24,}").unwrap());
static SKILL_STEP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*\d+[.、)]\s*(.+)$").unwrap());
static SKILL_WHEN_LINE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^\*\*(?:什么时候用|When to use)\*\*\s*[:：]\s*(.+)$").unwrap());
static USER_NAME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._@/+-]{0,63}$").unwrap());
static SHA256_DIGEST_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^sha256:[0-9a-f]{64}$").unwrap());
static UNSAFE_SLUG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"[\\/:*?"<>|#^\[\]\r\n]"#).unwrap());
static GUARDRAIL_PROJECT_SIGNAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:本项目|这个项目|该仓库|当前项目|当前仓库|this project|this repo|in this repo|[a-z0-9_.-]+/[a-z0-9_.-]+|\.(?:rs|py|ts|tsx|js|jsx|go|java|sql|toml|yaml|yml|json|md)\b|localhost:\d{2,5}|:\d{4,5}\b|`[^`]+/[^`]+`)",
    )
    .unwrap()
});
static GUARDRAIL_GLOBAL_SIGNAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:通用|全局|所有项目|跨项目|任何项目|跑测试|执行测试|运行测试|定向测试|没跑测试|没有执行测试|忘了测试|先验证|先核实|不要猜|不要假设|不要编造|最小改动|不要跳过测试|run tests?|run the tests|forgot to test|didn'?t run test|verify before|never guess|all projects|globally)",
    )
    .unwrap()
});
static AI_WRONG_EDIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:改错了?|写错了?|改坏了?|删错了?|漏改了?|不是改这里|代码错了|动错了|wrong edit|broke the code|edited the wrong)",
    )
    .unwrap()
});
static AI_BAD_ADVICE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:建议不对|说的不对|理解错了?|判断错了?|方案不对|说错了?|搞错了?|弄错了?|你错了|bad advice|wrong suggestion|misunderstood|that'?s wrong|you got it wrong)",
    )
    .unwrap()
});
static AI_MISSING_TEST_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:没跑测试|没有跑测试|没执行测试|没有执行测试|忘了测试|漏跑测试|没做测试|没有测试|没验证|没有验证|didn'?t run test|forgot to test|no tests? run|skip(?:ped)? test|without testing)",
    )
    .unwrap()
});
static AI_PROCESS_RULE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:以后都|以后一律|下次不要|下次一定|不要再|别再|必须先|记住|一律|锁死|不对[，,。！!]|这个就不对|这不对|改的还是不对|from now on|don'?t ever|never again|stop doing|always use)",
    )
    .unwrap()
});
static GUARDRAIL_RHETORICAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:不是吗|对不对|是不是|难道不是|对吧|好不好|行不行|可不可以|能不能|isn'?t it|right\?)\s*[？?！!。]*\s*$",
    )
    .unwrap()
});
static SELF_CORR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"我(?:说错了?|搞错了?|弄错了?|写错了?|理解错了?)").unwrap());
static MID_INTERROGATIVE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:对不对|是不是|好不好|行不行|可不可以|能不能|有没有)").unwrap());

// ============================================================================
// 1. Ledger & Git Audit Trail (`capture_ledger.py`)
// ============================================================================

fn run_git(vault: &Path, args: &[&str]) -> Option<(i32, String, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(vault)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let code = out.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    Some((code, stdout, stderr))
}

fn is_git_repo(vault: &Path) -> bool {
    if !vault.join(".git").exists() {
        return false;
    }
    run_git(vault, &["rev-parse", "--is-inside-work-tree"])
        .map_or(false, |(code, _, _)| code == 0)
}

fn rel_from_vault(vault: &Path, path: &Path) -> String {
    path.strip_prefix(vault)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
}

fn canon_wikilink(vault: &Path, path: &Path) -> String {
    let rel = zones::canon(vault, &rel_from_vault(vault, path));
    let no_md = rel.strip_suffix(".md").unwrap_or(&rel);
    format!("[[{no_md}]]")
}

fn ledger_header(earlier: &str) -> String {
    let extra = if earlier.is_empty() {
        String::new()
    } else {
        format!("更早的记录：{earlier}\n\n")
    };
    format!(
        "---\ntitle: 记忆变更记录\ntype: automation-log\nstatus: generated\nsource: lmemory-capture\n---\n\n# 记忆变更记录\n\n自动沉淀每一轮改了什么：新增的决定、被取代的旧决定、来源会话、纠正候选的判定。机器写，不需要你批；不对就用每轮下面那条命令撤销。新的在下面。\n\n{extra}"
    )
}

fn append_to_ledger(vault: &Path, section_text: &str) -> (PathBuf, Option<PathBuf>) {
    let path = zones::path(vault, LEDGER_REL);
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut rotated: Option<PathBuf> = None;
    let is_big = fs::metadata(&path)
        .map(|m| m.len() > LEDGER_ROTATE_BYTES)
        .unwrap_or(false);
    if is_big {
        if let Ok(old) = fs::read_to_string(&path) {
            let stamp = Local::now().format("%Y-%m-%d %H%M%S").to_string();
            let mut dest = zones::path(vault, &format!("{LEDGER_ARCHIVE_DIR}/{stamp}.md"));
            let mut n = 1usize;
            while dest.exists() {
                n += 1;
                dest = dest.with_file_name(format!("{stamp}-{n}.md"));
            }
            if let Some(dp) = dest.parent() {
                let _ = fs::create_dir_all(dp);
            }
            let archived_txt = old.replacen(
                "title: 记忆变更记录\n",
                &format!("title: 记忆变更记录（到 {stamp}）\n"),
                1,
            );
            let _ = atomic_write(&dest, archived_txt.as_bytes());
            let mut link = canon_wikilink(vault, &dest);
            if old.lines().any(|l| l.starts_with("更早的记录：")) {
                link.push_str("（再早的，那一页开头链着）");
            }
            let _ = atomic_write(&path, ledger_header(&link).as_bytes());
            rotated = Some(dest);
        }
    } else if !path.exists() {
        let _ = atomic_write(&path, ledger_header("").as_bytes());
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = write!(fh, "\n{section_text}");
    }
    (path, rotated)
}

fn unique_run_id(vault: &Path, run_override: Option<&str>) -> String {
    if let Some(ov) = run_override.map(str::trim).filter(|s| !s.is_empty()) {
        return ov.to_string();
    }
    let base = Local::now().format("%Y%m%dT%H%M%S").to_string();
    let mut max_n = 0usize;

    if let Some(last_j) = last_journal_row(vault) {
        if let Some(r) = last_j.get("run").and_then(|v| v.as_str()) {
            if r == base {
                max_n = max_n.max(1);
            } else if let Some(suf) = r.strip_prefix(&format!("{base}-")) {
                if let Ok(k) = suf.parse::<usize>() {
                    max_n = max_n.max(k);
                }
            }
        }
    }

    let ledger_p = zones::path(vault, LEDGER_REL);
    if let Ok(txt) = fs::read_to_string(&ledger_p) {
        for line in txt.lines().rev().take(120) {
            if line.contains(&format!("run {base}")) {
                if line.contains(&format!("run {base})")) || line.ends_with(&format!("run {base}")) {
                    max_n = max_n.max(1);
                }
                if let Some(pos) = line.find(&format!("run {base}-")) {
                    let after = &line[pos + format!("run {base}-").len()..];
                    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(k) = digits.parse::<usize>() {
                        max_n = max_n.max(k);
                    }
                }
            }
        }
    }

    if max_n == 0 {
        base
    } else {
        format!("{base}-{}", max_n + 1)
    }
}

fn git_commit_rels(
    vault: &Path,
    rels: &[String],
    message: &str,
    who: Option<&str>,
    need_sha: bool,
) -> String {
    if !is_git_repo(vault) || rels.is_empty() {
        return String::new();
    }
    let mut unique_rels: Vec<String> = Vec::new();
    for r in rels {
        let clean = r.replace('\\', "/").trim_start_matches('/').to_string();
        if clean.is_empty() || unique_rels.contains(&clean) {
            continue;
        }
        let exists = vault.join(&clean).exists();
        let tracked = if exists {
            true
        } else {
            run_git(vault, &["ls-files", "--", &clean])
                .map_or(false, |(_, out, _)| !out.trim().is_empty())
        };
        if tracked {
            unique_rels.push(clean);
        }
    }
    if unique_rels.is_empty() {
        return String::new();
    }

    let mut add_args: Vec<&str> = vec!["add", "-A", "--"];
    for r in &unique_rels {
        add_args.push(r.as_str());
    }
    let _ = run_git(vault, &add_args);

    let author_flag: Option<String> = who
        .map(str::trim)
        .filter(|w| !w.is_empty() && !matches!(*w, "local" | "cli"))
        .map(|w| {
            let safe_mail: String = w
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            format!("{w} <{safe_mail}@lmemory.invalid>")
        });

    let mut commit_args: Vec<&str> = vec![
        "-c",
        "user.name=lmemory-capture",
        "-c",
        "user.email=lmemory@local",
        "commit",
        "-q",
    ];
    if let Some(ref af) = author_flag {
        commit_args.push("--author");
        commit_args.push(af.as_str());
    }
    commit_args.push("-m");
    commit_args.push(message);
    commit_args.push("--only");
    commit_args.push("--");
    for r in &unique_rels {
        commit_args.push(r.as_str());
    }

    let Some((code, _, _)) = run_git(vault, &commit_args) else {
        return String::new();
    };
    if code != 0 {
        return String::new();
    }
    if need_sha {
        run_git(vault, &["rev-parse", "HEAD"])
            .map(|(_, out, _)| out.trim().to_string())
            .unwrap_or_default()
    } else {
        "committed".to_string()
    }
}

pub fn record_ledger_and_commit(
    vault: &Path,
    summary: &str,
    lines: &[String],
    touched_rels: &[String],
    who: Option<&str>,
    run_override: Option<&str>,
) -> (String, String) {
    let rid = unique_run_id(vault, run_override);
    let exe_cmd = format!("lmemory --vault '{}' import --undo {rid}", vault.display());

    let commit_msg = format!("Lmemory 自动沉淀 {summary}\n\n[lmemory-run {rid}]");
    let sha = git_commit_rels(vault, touched_rels, &commit_msg, who, true);

    let now_hm = Local::now().format("%Y-%m-%d %H:%M").to_string();
    let where_str = if !sha.is_empty() {
        let short_sha: String = sha.chars().take(10).collect();
        format!("提交 `{short_sha}`；")
    } else {
        "库不是 git 仓库，没有提交可撤；".to_string()
    };
    let mut sec = format!("## {now_hm} · {summary} (run {rid})\n\n{where_str}撤销这一轮：`{exe_cmd}`\n\n");
    if !lines.is_empty() {
        sec.push_str(&lines.join("\n"));
        if !sec.ends_with('\n') {
            sec.push('\n');
        }
    }

    let (ledger_path, rotated_opt) = append_to_ledger(vault, &sec);
    if !sha.is_empty() {
        let mut ledger_rels = vec![rel_from_vault(vault, &ledger_path)];
        if let Some(rot) = rotated_opt {
            ledger_rels.push(rel_from_vault(vault, &rot));
        }
        let untagged_msg = format!("Lmemory 自动沉淀 变更记录 run {rid}");
        let _ = git_commit_rels(vault, &ledger_rels, &untagged_msg, who, false);
    }

    let undo_hint = if !sha.is_empty() {
        exe_cmd
    } else {
        "the vault is not a git repository; revert the pages by hand".to_string()
    };
    (rid, undo_hint)
}

pub fn undo_run(vault: &Path, rid: &str) -> Result<String, String> {
    let clean_rid = rid.trim();
    if clean_rid.is_empty() {
        return Err("run id is required".to_string());
    }
    if !is_git_repo(vault) {
        return Err("the vault is not a git repository".to_string());
    }
    let tag = format!("[lmemory-run {clean_rid}]");
    let found = run_git(vault, &["log", "--format=%H", "-F", "--grep", &tag])
        .map(|(_, out, _)| {
            out.split_whitespace()
                .map(String::from)
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    let Some(target_sha) = found.first() else {
        return Err(format!("no commit tagged {tag}"));
    };

    let rev = run_git(
        vault,
        &[
            "-c",
            "user.name=lmemory-capture",
            "-c",
            "user.email=lmemory@local",
            "revert",
            "--no-edit",
            target_sha,
        ],
    );
    match rev {
        Some((0, _, _)) => {}
        Some((_, out, err)) => {
            let _ = run_git(vault, &["revert", "--abort"]);
            let detail = if !err.trim().is_empty() {
                err.trim()
            } else {
                out.trim()
            };
            let tail: String = detail.chars().take(300).collect();
            return Err(format!("git revert failed: {tail}"));
        }
        None => return Err("failed to invoke git".to_string()),
    }

    let now_hm = Local::now().format("%Y-%m-%d %H:%M").to_string();
    let short_sha: String = target_sha.chars().take(10).collect();
    let entry = format!(
        "## {now_hm} · 撤销 run {clean_rid}\n\n- 已用 `git revert {short_sha}` 撤回这一轮的全部改动。\n"
    );
    let (ledger_path, rotated_opt) = append_to_ledger(vault, &entry);
    let mut ledger_rels = vec![rel_from_vault(vault, &ledger_path)];
    if let Some(rot) = rotated_opt {
        ledger_rels.push(rel_from_vault(vault, &rot));
    }
    let _ = git_commit_rels(
        vault,
        &ledger_rels,
        &format!("Lmemory 自动沉淀 变更记录：撤销 run {clean_rid}"),
        None,
        false,
    );

    Ok(json!({
        "undo": "done",
        "run": clean_rid,
        "reverted": target_sha,
    })
    .to_string())
}

// ============================================================================
// 2. Immediate Note (`note_now`)
// ============================================================================

pub fn note_now(
    vault: &Path,
    text: &str,
    kind: &str,
    who: &str,
    client: &str,
    record_team: bool,
) -> Result<String, String> {
    let clean_text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean_text.is_empty() {
        return Err("text is required".to_string());
    }
    if clean_text.chars().count() > TEXT_MAX_CHARS {
        return Err(format!(
            "text is longer than {TEXT_MAX_CHARS} characters: write one sentence"
        ));
    }
    let kind_zh = match kind.trim() {
        "decision" => "决定",
        "correction" => "纠正",
        "note" => "备注",
        _ => return Err("kind must be one of decision, correction, note".to_string()),
    };

    let _lock = acquire_vault_lock(vault).ok();
    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    let hm = now.format("%H:%M").to_string();
    let page_dir = zones::path(vault, NOTES_DIR_REL);
    fs::create_dir_all(&page_dir).map_err(|e| e.to_string())?;
    let page = page_dir.join(format!("{day}｜agent 记下.md"));

    if !page.exists() {
        let init = format!(
            "---\ntitle: \"{day} agent 记下\"\ntype: agent-notes\nstatus: provisional\ndate: {day}\nsource: lmemory-mcp\n---\n\n# {day} agent 记下\n\n你用的 AI 通过 MCP 记下的笔记。这是线索，不是规则页；每条都在「记忆变更记录」里，不对就按那里的命令撤销。\n\n"
        );
        atomic_write(&page, init.as_bytes()).map_err(|e| e.to_string())?;
    }

    let actor = if !who.trim().is_empty() && !matches!(who.trim(), "local" | "cli") {
        format!(
            "{}（{}）",
            who.trim(),
            if client.trim().is_empty() {
                "MCP"
            } else {
                client.trim()
            }
        )
    } else if !client.trim().is_empty() {
        client.trim().to_string()
    } else {
        "local".to_string()
    };

    let redacted = redact(&clean_text);
    let line = format!("- （{hm}）[{kind_zh}] {redacted} — 来自 {actor}");
    {
        let mut fh = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&page)
            .map_err(|e| e.to_string())?;
        writeln!(fh, "{line}").map_err(|e| e.to_string())?;
    }

    let real_rel = rel_from_vault(vault, &page);
    let canon_rel = zones::canon(vault, &real_rel);
    let ledger_line = format!("- 记下（{actor}）：{}", &line[2..]);
    let (rid, undo_hint) = record_ledger_and_commit(
        vault,
        "记下 1 条",
        &[ledger_line],
        std::slice::from_ref(&real_rel),
        Some(who),
        None,
    );

    if record_team {
        team_record(
            vault,
            who,
            client,
            "user",
            "lmemory_note",
            &rid,
            std::slice::from_ref(&real_rel),
            &clean_text,
        );
    }

    let mut out = format!("noted: {canon_rel}\nrun: {rid}");
    if !who.trim().is_empty() && !matches!(who.trim(), "local" | "cli") {
        out.push_str(&format!("\nby: {}", who.trim()));
    }
    out.push_str(&format!("\nundo: {undo_hint}"));
    Ok(out)
}

// ============================================================================
// 3. Immediate Corrections & Supersede Chains (`corrections.py`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CorrectResult {
    pub written: String,
    pub superseded: Vec<String>,
    pub mode: String,
    pub conflicts: Vec<String>,
    pub run: String,
    pub undo: String,
}

fn corr_words(text: &str) -> (HashSet<String>, HashSet<String>) {
    let without_time = TIME_STAMP_RE.replace_all(text, " ");
    let cleaned = GENERIC_CORR_RE.replace_all(&without_time, " ");
    let mut terms = HashSet::new();
    for m in DISTINCT_TERM_RE.find_iter(&cleaned) {
        let t = m.as_str().to_lowercase().trim_end_matches(&['.', '-'][..]).to_string();
        if t.len() > 1 && !(t.chars().all(|c| c.is_ascii_digit()) && t.len() <= 2) {
            terms.insert(t);
        }
    }
    let mut grams = HashSet::new();
    for m in CJK_RUN_RE.find_iter(&cleaned) {
        let chars: Vec<char> = m.as_str().chars().collect();
        for w in chars.windows(2) {
            let mut bg = String::with_capacity(6);
            bg.push(w[0]);
            bg.push(w[1]);
            grams.insert(bg);
        }
    }
    (terms, grams)
}

fn grounded_line_index(old_stmt: &str, page_text: &str) -> Option<usize> {
    let lines: Vec<&str> = page_text.lines().collect();
    let flat_old = old_stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if !flat_old.is_empty() {
        for (idx, &ln) in lines.iter().enumerate() {
            let flat_ln = ln.split_whitespace().collect::<Vec<_>>().join(" ");
            if flat_ln.contains(&flat_old) {
                return Some(idx);
            }
        }
    }
    let (ot, og) = corr_words(old_stmt);
    let denom = (ot.len() + og.len()).max(1) as f64;
    let mut best_share = 0.0_f64;
    let mut best_idx = None;
    for (idx, &ln) in lines.iter().enumerate() {
        let (lt, lg) = corr_words(ln);
        let shared = ot.intersection(&lt).count() + og.intersection(&lg).count();
        let share = (shared as f64) / denom;
        if share > best_share {
            best_share = share;
            best_idx = Some(idx);
        }
    }
    if best_share >= 0.6 {
        best_idx
    } else {
        None
    }
}

pub(crate) fn set_frontmatter_fields(text: &str, fields: &[(&str, String)]) -> String {
    let norm = text.replace("\r\n", "\n");
    if !norm.starts_with("---\n") {
        let mut fm = String::from("---\n");
        for (k, v) in fields {
            fm.push_str(&format!("{k}: {v}\n"));
        }
        fm.push_str("---\n\n");
        fm.push_str(&norm);
        return fm;
    }
    let Some(end_rel) = norm[4..].find("\n---") else {
        let mut fm = String::from("---\n");
        for (k, v) in fields {
            fm.push_str(&format!("{k}: {v}\n"));
        }
        fm.push_str("---\n\n");
        fm.push_str(&norm);
        return fm;
    };
    let end = 4 + end_rel;
    let mut lines: Vec<String> = norm[4..end].lines().map(String::from).collect();
    for (k, v) in fields {
        let prefix = format!("{k}:");
        if let Some(existing) = lines.iter_mut().find(|l| l.starts_with(&prefix)) {
            *existing = format!("{k}: {v}");
        } else {
            lines.push(format!("{k}: {v}"));
        }
    }
    format!("---\n{}{}", lines.join("\n"), &norm[end..])
}

fn is_small_decision_page(text: &str) -> bool {
    let (_, body) = split_frontmatter(text);
    let content_lines = body
        .lines()
        .filter(|ln| {
            let t = ln.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .count();
    content_lines <= SMALL_PAGE_LINES
}

fn resolve_wikilink_file(vault: &Path, link: &str) -> Option<PathBuf> {
    let clean = link.trim().strip_suffix(".md").unwrap_or(link.trim());
    let cand1 = vault.join(format!("{clean}.md"));
    if cand1.is_file() {
        return Some(cand1);
    }
    let cand2 = zones::path(vault, &zones::canon(vault, &format!("{clean}.md")));
    if cand2.is_file() {
        return Some(cand2);
    }
    None
}

fn follow_supersede_head(
    vault: &Path,
    start: PathBuf,
    memo: &mut HashMap<PathBuf, Option<PathBuf>>,
) -> Option<PathBuf> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut cur: Option<PathBuf> = Some(start);
    let mut head: Option<PathBuf> = None;

    while let Some(p) = cur.take() {
        if seen.len() >= CHAIN_MAX_STEPS {
            break;
        }
        if let Some(cached) = memo.get(&p) {
            head = cached.clone();
            break;
        }
        if seen.contains(&p) {
            break;
        }
        seen.push(p.clone());
        let Ok(raw) = fs::read_to_string(&p) else {
            break;
        };
        let (meta, _) = split_frontmatter(&raw);
        if meta.get("status").map(|s| s.to_lowercase()).as_deref() != Some("superseded") {
            head = Some(p);
            break;
        }
        let sup_by = meta.get("superseded_by").cloned().unwrap_or_default();
        let links = extract_wikilinks(&sup_by);
        cur = links.last().and_then(|lk| resolve_wikilink_file(vault, lk));
    }
    for s in seen {
        memo.insert(s, head.clone());
    }
    head
}

fn extract_now_line(text: &str) -> String {
    for ln in text.lines() {
        if let Some(rest) = ln
            .strip_prefix("- 现在：")
            .or_else(|| ln.strip_prefix("- Now: "))
        {
            return rest.trim().chars().take(200).collect();
        }
    }
    String::new()
}

fn settle_today_candidates(vault: &Path, day: &str, new_stmt: &str, link_new: &str) -> (usize, Vec<PathBuf>) {
    let folder = zones::path(vault, NOTES_DIR_REL);
    if !folder.is_dir() {
        return (0, Vec::new());
    }
    let mut settled_count = 0usize;
    let mut touched_pages = Vec::new();
    let (nt, ng) = corr_words(new_stmt);

    for name in [
        format!("{day}｜纠正候选.md"),
        format!("{day}｜Correction candidates.md"),
    ] {
        let p = folder.join(name);
        if !p.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let mut lines: Vec<String> = raw.lines().map(String::from).collect();
        let mut changed = false;
        for line in &mut lines {
            let caps_opt = PENDING_CAND_ZH_RE
                .captures(line)
                .map(|c| (c[2].to_string(), c[6].to_string(), false))
                .or_else(|| {
                    PENDING_CAND_EN_RE
                        .captures(line)
                        .map(|c| (c[2].to_string(), c[6].to_string(), true))
                });
            let Some((said, tail, is_en)) = caps_opt else {
                continue;
            };
            if !matches!(
                tail.as_str(),
                "待下次蒸馏判定" | "待蒸馏确认" | "pending the next distill"
            ) {
                continue;
            }
            let (ct, cg) = corr_words(&said);
            let shared_terms = ct.intersection(&nt).count();
            let shared_grams = cg.intersection(&ng).count();
            let share = (shared_grams as f64) / (cg.len().max(1) as f64);
            if shared_terms > 0 || (shared_grams >= 3 && share >= 0.3) {
                let prefix_len = line.len().saturating_sub(tail.len());
                let verdict = if is_en {
                    format!("verdict: holds → {link_new}: {new_stmt}")
                } else {
                    format!("判定：成立 → {link_new}：{new_stmt}")
                };
                *line = format!("{}{verdict}", &line[..prefix_len]);
                changed = true;
                settled_count += 1;
            }
        }
        if changed {
            let _ = atomic_write(&p, format!("{}\n", lines.join("\n")).as_bytes());
            touched_pages.push(p);
        }
    }
    (settled_count, touched_pages)
}

#[derive(Debug, Clone, Default)]
pub struct GuardrailInput<'a> {
    pub new_text: &'a str,
    pub old_text: Option<&'a str>,
    pub when: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub project: Option<&'a str>,
    pub project_root: Option<&'a str>,
    pub category: Option<&'a str>,
    pub page: Option<&'a str>,
    pub who: Option<&'a str>,
    pub source: Option<&'a str>,
    pub source_ref: Option<&'a str>,
    pub commit_git: bool,
}

#[derive(Debug, Clone)]
pub struct GuardrailRecord {
    pub rel: String,
    pub canon_rel: String,
    pub title: String,
    pub scope: String,
    pub scope_confidence: String,
    pub category: String,
    pub project: String,
    pub project_root: String,
    pub when: String,
    pub wrong: String,
    pub rule: String,
    pub occurrences: usize,
    pub date: String,
    pub status: String,
}

fn corr_jaccard(a: &str, b: &str) -> f64 {
    let (ta, ga) = corr_words(a);
    let (tb, gb) = corr_words(b);
    let na = ta.len() + ga.len();
    let nb = tb.len() + gb.len();
    if na == 0 || nb == 0 {
        return 0.0;
    }
    let inter = (ta.intersection(&tb).count() + ga.intersection(&gb).count()) as f64;
    let union = (na + nb) as f64 - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn sanitize_project_slug(raw: &str, en: bool) -> String {
    let cleaned: String = UNSAFE_SLUG_RE.replace_all(raw.trim(), "").trim().to_string();
    if cleaned.is_empty()
        || cleaned.chars().all(|c| c == '.')
        || matches!(cleaned.as_str(), "未知" | "unknown" | "general")
    {
        if en {
            "unscoped".to_string()
        } else {
            "未归类".to_string()
        }
    } else {
        cleaned.chars().take(48).collect()
    }
}

fn is_generic_when_phrase(w: &str) -> bool {
    let t = w.trim();
    t.is_empty()
        || matches!(
            t,
            "执行同类任务时"
                | "修改项目代码时"
                | "给出技术建议或诊断方案时"
                | "修复 Bug 或改动代码准备交付时"
        )
}

fn resolve_proj_pair(project_opt: Option<&str>, project_root_opt: Option<&str>) -> (String, String) {
    let mut pr = project_root_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(project_root)
        .unwrap_or_default();
    let raw_p = project_opt.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("");
    let mut pname = String::new();
    if !raw_p.is_empty() {
        if raw_p.contains('/') || raw_p.contains('\\') || raw_p.starts_with('~') {
            let derived_root = project_root(raw_p);
            if pr.is_empty() {
                pr = derived_root;
            }
            pname = Path::new(&pr)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
        } else {
            pname = raw_p.to_string();
        }
    }
    if pname.is_empty() && !pr.is_empty() {
        pname = Path::new(&pr)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
    }
    (pname, pr)
}

pub fn classify_guardrail_category(text: &str, explicit: Option<&str>) -> String {
    if let Some(cat) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return cat.to_lowercase();
    }
    if AI_MISSING_TEST_RE.is_match(text) {
        "missing_test".to_string()
    } else if AI_WRONG_EDIT_RE.is_match(text) {
        "wrong_edit".to_string()
    } else if AI_BAD_ADVICE_RE.is_match(text) {
        "bad_advice".to_string()
    } else if AI_PROCESS_RULE_RE.is_match(text) {
        "process_rule".to_string()
    } else {
        "correction".to_string()
    }
}

/// Conservatively resolve scope (`global` vs `project`), confidence (`explicit` | `inferred` | `uncertain`),
/// `project_name`, and `project_root`. When ambiguous, conservatively defaults to `project` (`uncertain`).
pub fn resolve_guardrail_scope(
    explicit_scope: Option<&str>,
    rule: &str,
    wrong: &str,
    when: &str,
    project_opt: Option<&str>,
    project_root_opt: Option<&str>,
    en: bool,
) -> (String, String, String, String) {
    let (mut pname, pr) = resolve_proj_pair(project_opt, project_root_opt);
    let norm_scope = explicit_scope
        .map(str::trim)
        .unwrap_or("")
        .to_lowercase();
    if matches!(norm_scope.as_str(), "global" | "general" | "通用") {
        return (
            "global".to_string(),
            "explicit".to_string(),
            String::new(),
            String::new(),
        );
    }
    if matches!(norm_scope.as_str(), "project" | "proj" | "项目") {
        pname = sanitize_project_slug(&pname, en);
        return ("project".to_string(), "explicit".to_string(), pname, pr);
    }

    let combined = format!("{when} {wrong} {rule}");
    let mentions_proj_name = pname.chars().count() >= 2
        && combined.to_lowercase().contains(&pname.to_lowercase());
    let has_proj_signal = mentions_proj_name || GUARDRAIL_PROJECT_SIGNAL_RE.is_match(&combined);
    let has_global_signal = GUARDRAIL_GLOBAL_SIGNAL_RE.is_match(rule);

    if has_global_signal && !has_proj_signal {
        return (
            "global".to_string(),
            "inferred".to_string(),
            String::new(),
            String::new(),
        );
    }

    let has_proj_ctx = !pname.is_empty() || !pr.is_empty();
    let conf = if has_proj_signal || has_proj_ctx {
        if has_proj_signal {
            "inferred"
        } else {
            "uncertain"
        }
    } else {
        "uncertain"
    };
    pname = sanitize_project_slug(&pname, en);
    ("project".to_string(), conf.to_string(), pname, pr)
}

fn extract_guardrail_fields_from_page(raw: &str) -> (String, String, String, usize) {
    let (meta, body) = split_frontmatter(raw);
    let mut when = meta.get("when").cloned().unwrap_or_default();
    let mut wrong = String::new();
    let mut rule = String::new();
    for ln in body.lines() {
        let s = ln.trim();
        if let Some(rest) = s
            .strip_prefix("- 触发场景：")
            .or_else(|| s.strip_prefix("- Trigger:"))
        {
            if when.is_empty() {
                when = rest.trim().to_string();
            }
        } else if let Some(rest) = s
            .strip_prefix("- 曾犯错误：")
            .or_else(|| s.strip_prefix("- 原来："))
            .or_else(|| s.strip_prefix("- Mistake:"))
            .or_else(|| s.strip_prefix("- Was:"))
        {
            if wrong.is_empty() {
                wrong = rest.trim().to_string();
            }
        } else if let Some(rest) = s
            .strip_prefix("- 正确规则：")
            .or_else(|| s.strip_prefix("- 现在："))
            .or_else(|| s.strip_prefix("- Rule:"))
            .or_else(|| s.strip_prefix("- Now:"))
        {
            if rule.is_empty() {
                rule = rest.trim().to_string();
            }
        }
    }
    if rule.is_empty() {
        rule = meta
            .get("how")
            .cloned()
            .unwrap_or_default()
            .trim_start_matches("现在：")
            .trim_start_matches("Rule:")
            .trim_start_matches("Now:")
            .trim()
            .to_string();
    }
    let occ = meta
        .get("occurrences")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    (when, wrong, rule, occ)
}

fn upsert_body_line(body: &str, prefixes: &[&str], new_line: &str, after_prefixes: &[&str]) -> String {
    let mut lines: Vec<String> = body.lines().map(String::from).collect();
    if let Some(existing) = lines
        .iter_mut()
        .find(|ln| prefixes.iter().any(|p| ln.trim_start().starts_with(p)))
    {
        *existing = new_line.to_string();
        return format!("{}\n", lines.join("\n").trim_end());
    }
    let insert_at = lines
        .iter()
        .position(|ln| after_prefixes.iter().any(|p| ln.trim_start().starts_with(p)))
        .map(|i| i + 1)
        .unwrap_or_else(|| lines.len());
    lines.insert(insert_at, new_line.to_string());
    format!("{}\n", lines.join("\n").trim_end())
}

fn same_scope_guardrail_files(vault: &Path, scope: &str, proj_slug: &str) -> Vec<PathBuf> {
    let rel_dir = if scope == "global" {
        zones::guardrails_global_rel(vault)
    } else {
        zones::guardrails_project_rel(vault, proj_slug)
    };
    let dir = vault.join(rel_dir);
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(dir).max_depth(2).into_iter().flatten() {
        if entry.file_type().is_file()
            && entry.path().extension().and_then(|s| s.to_str()) == Some("md")
        {
            files.push(entry.path().to_path_buf());
        }
    }
    files.sort();
    files
}

fn ai_correction_cue(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("[$")
        || trimmed.starts_with("# Files mentioned")
        || trimmed.contains("你是主 agent")
        || trimmed.contains("PASSWORD=")
        || trimmed.contains("SECRET_KEY=")
        || trimmed.contains("API_KEY=")
        || secret_like_text(trimmed)
    {
        return None;
    }
    for raw_sent in text.split_inclusive(&['。', '！', '!', '？', '?', '\n'][..]) {
        let s = raw_sent.trim();
        if s.is_empty() || SELF_CORR_RE.is_match(s) || MID_INTERROGATIVE_RE.is_match(s) {
            continue;
        }
        let trimmed_punct = s.trim_end_matches(&['。', '！', '!', ' '][..]);
        if GUARDRAIL_RHETORICAL_RE.is_match(s)
            || trimmed_punct.ends_with(&['吗', '呢', '么', '？', '?'][..])
        {
            continue;
        }
        if let Some(m) = AI_MISSING_TEST_RE.find(s) {
            return Some(("missing_test".to_string(), m.as_str().to_string()));
        }
        if let Some(m) = AI_WRONG_EDIT_RE.find(s) {
            return Some(("wrong_edit".to_string(), m.as_str().to_string()));
        }
        if let Some(m) = AI_BAD_ADVICE_RE.find(s) {
            return Some(("bad_advice".to_string(), m.as_str().to_string()));
        }
        for m in AI_PROCESS_RULE_RE.find_iter(s) {
            if m.as_str() == "不要再" {
                let prev = s[..m.start()].chars().next_back();
                if prev == Some('要') {
                    continue;
                }
            }
            return Some(("process_rule".to_string(), m.as_str().to_string()));
        }
    }
    None
}

pub fn upsert_guardrail(vault: &Path, input: &GuardrailInput<'_>) -> Result<CorrectResult, String> {
    let _lock = acquire_vault_lock(vault).ok();
    let new_clean = redact(input.new_text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let old_clean = redact(input.old_text.unwrap_or(""))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let when_clean = redact(input.when.unwrap_or(""))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    if new_clean.is_empty() {
        return Err("new is required: the decision or rule as it stands now, in the user's words".to_string());
    }
    if new_clean.chars().count() > TEXT_MAX_CHARS || old_clean.chars().count() > TEXT_MAX_CHARS {
        return Err(format!(
            "new and old are at most {TEXT_MAX_CHARS} characters each"
        ));
    }

    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    let hm = now.format("%H:%M").to_string();
    let written_at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    let en_vault = zones::lang(vault) == "en";
    let zh = !en_vault
        || new_clean.chars().any(is_cjk)
        || old_clean.chars().any(is_cjk)
        || when_clean.chars().any(is_cjk);
    let author_str = input
        .who
        .map(str::trim)
        .filter(|w| !w.is_empty() && !matches!(*w, "local" | "cli"))
        .unwrap_or("");
    let src_tag = input
        .source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("lmemory-correct");
    let src_ref = input.source_ref.map(str::trim).unwrap_or("");

    let mut target_path: Option<PathBuf> = None;
    let mut target_canon_rel = String::new();
    let mut target_text = String::new();
    let mut target_meta: BTreeMap<String, String> = BTreeMap::new();
    let mut grounded_line = 0usize;

    if let Some(raw_p) = input.page.map(str::trim).filter(|s| !s.is_empty()) {
        let with_md = format!("{}.md", raw_p.trim_start_matches('/').trim_end_matches(".md"));
        let canon_guess = zones::canon(vault, &with_md);
        let mapped_rel = zones::real(vault, &canon_guess);
        let cand_path = normalize_inside_vault(vault, &mapped_rel)
            .or_else(|_| normalize_inside_vault(vault, &with_md))
            .map_err(|_| {
                format!("page {raw_p:?} is not a note in this vault that a correction can supersede")
            })?;
        if !cand_path.is_file() {
            return Err(format!(
                "page {raw_p:?} is not a note in this vault that a correction can supersede"
            ));
        }
        let vault_canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
        let file_canon = fs::canonicalize(&cand_path).map_err(|e| e.to_string())?;
        if !file_canon.starts_with(&vault_canon) {
            return Err(format!(
                "page {raw_p:?} is not a note in this vault that a correction can supersede"
            ));
        }
        let real_rel = file_canon
            .strip_prefix(&vault_canon)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let actual_path = vault.join(&real_rel);
        target_canon_rel = zones::canon(vault, &real_rel);
        target_text = fs::read_to_string(&actual_path).map_err(|e| e.to_string())?;
        let (tm, _) = split_frontmatter(&target_text);
        target_meta = tm;

        if target_canon_rel.starts_with("90 系统文件/自动化/")
            || target_canon_rel.starts_with("90 系统文件/Agent记忆/")
            || target_canon_rel.starts_with('.')
            || is_secret_page(&target_canon_rel, &target_meta)
        {
            return Err(format!(
                "page {raw_p:?} is not a note in this vault that a correction can supersede"
            ));
        }
        if old_clean.is_empty() {
            return Err("old is required with page: the sentence on that page that no longer holds".to_string());
        }
        let Some(lno) = grounded_line_index(&old_clean, &target_text) else {
            return Err(format!(
                "the old sentence is not on {target_canon_rel}; nothing was superseded (pass the page that says it)"
            ));
        };
        grounded_line = lno;
        target_path = Some(actual_path);
    }

    let eff_proj = input
        .project
        .filter(|s| !s.trim().is_empty())
        .or_else(|| target_meta.get("project").map(String::as_str));
    let eff_proj_root = input
        .project_root
        .filter(|s| !s.trim().is_empty())
        .or_else(|| target_meta.get("project_root").map(String::as_str));
    let (scope, scope_conf, proj_name, proj_root) = resolve_guardrail_scope(
        input.scope,
        &new_clean,
        &old_clean,
        &when_clean,
        eff_proj,
        eff_proj_root,
        !zh,
    );
    let category = classify_guardrail_category(
        &format!("{when_clean} {old_clean} {new_clean}"),
        input.category,
    );

    // Check same-scope active guardrails for exact/near-duplicate merge OR replacement supersede
    let existing_same_scope = same_scope_guardrail_files(vault, &scope, &proj_name);
    let mut dup_target: Option<(PathBuf, String)> = None;
    let mut same_scope_supersede: Vec<(PathBuf, String)> = Vec::new();
    let new_norm = compact_norm(&new_clean);
    for cand_p in &existing_same_scope {
        if target_path.as_ref() == Some(cand_p) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(cand_p) else {
            continue;
        };
        let (meta, _) = split_frontmatter(&raw);
        let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_default();
        if meta.get("type").map(String::as_str) != Some("guardrail") || st != "active" {
            continue;
        }
        let (ex_when, ex_wrong, ex_rule, _) = extract_guardrail_fields_from_page(&raw);
        if ex_rule.is_empty() {
            continue;
        }
        let rule_sim = corr_jaccard(&new_clean, &ex_rule);
        if (!new_norm.is_empty() && new_norm == compact_norm(&ex_rule)) || rule_sim >= 0.72 {
            dup_target = Some((cand_p.clone(), raw));
            break;
        }
        let when_match = !is_generic_when_phrase(&when_clean)
            && !is_generic_when_phrase(&ex_when)
            && corr_jaccard(&when_clean, &ex_when) >= 0.55;
        let wrong_match = !old_clean.is_empty()
            && ((!ex_wrong.is_empty() && corr_jaccard(&old_clean, &ex_wrong) >= 0.55)
                || corr_jaccard(&old_clean, &ex_rule) >= 0.50);
        if when_match || wrong_match {
            same_scope_supersede.push((
                cand_p.clone(),
                "same scope & scenario/mistake: replaced by newer guardrail".to_string(),
            ));
        }
    }

    // If duplicate found and no explicit old page supersede was requested, merge in place
    if let (Some((dup_path, dup_raw)), None) = (dup_target.as_ref(), target_path.as_ref()) {
        let (dup_meta, dup_body) = split_frontmatter(dup_raw);
        let (ex_when, ex_wrong, _, occ) = extract_guardrail_fields_from_page(dup_raw);
        let same_source_rescan = !src_ref.is_empty() && dup_body.contains(src_ref);
        let next_occ = if same_source_rescan { occ } else { occ + 1 };
        let real_dup = rel_from_vault(vault, dup_path);
        if same_source_rescan && (ex_when.is_empty() == when_clean.is_empty()) && (ex_wrong.is_empty() == old_clean.is_empty()) {
            return Ok(CorrectResult {
                written: real_dup,
                superseded: Vec::new(),
                mode: "merged".to_string(),
                conflicts: Vec::new(),
                run: unique_run_id(vault, None),
                undo: "idempotent same-source rescan".to_string(),
            });
        }
        let mut fields = vec![
            ("occurrences", next_occ.to_string()),
            ("updated_at", written_at.clone()),
            ("date", day.clone()),
        ];
        if ex_when.is_empty() && !when_clean.is_empty() {
            fields.push(("when", format!("\"{}\"", when_clean.replace('"', "'"))));
        }
        if dup_meta.get("scope_confidence").map(String::as_str) == Some("uncertain")
            && scope_conf != "uncertain"
        {
            fields.push(("scope_confidence", scope_conf.clone()));
        }
        let mut updated_body = dup_body.to_string();
        if ex_when.is_empty() && !when_clean.is_empty() {
            let line = if zh {
                format!("- 触发场景：{when_clean}")
            } else {
                format!("- Trigger: {when_clean}")
            };
            updated_body = upsert_body_line(
                &updated_body,
                &["- 触发场景：", "- Trigger:"],
                &line,
                &["- 分类：", "- Category:", "- 适用范围：", "- Scope:"],
            );
        }
        if ex_wrong.is_empty() && !old_clean.is_empty() {
            let line = if zh {
                format!("- 曾犯错误：{old_clean}")
            } else {
                format!("- Mistake: {old_clean}")
            };
            updated_body = upsert_body_line(
                &updated_body,
                &["- 曾犯错误：", "- Mistake:"],
                &line,
                &["- 触发场景：", "- Trigger:"],
            );
        }
        if !src_ref.is_empty() && !updated_body.contains(src_ref) {
            let note = if zh {
                format!("- 复现来源（{day}）：{src_ref}\n")
            } else {
                format!("- Seen again ({day}): {src_ref}\n")
            };
            if !updated_body.ends_with('\n') {
                updated_body.push('\n');
            }
            updated_body.push_str(&note);
        }
        // Reconstruct cleanly using set_frontmatter_fields on original then swap body
        let fm_updated = set_frontmatter_fields(dup_raw, &fields);
        let fm_head = if let Some(pos) = fm_updated[4..].find("\n---") {
            &fm_updated[..4 + pos + 4]
        } else {
            ""
        };
        let final_txt = format!("{fm_head}\n\n{}", updated_body.trim_start_matches('\n'));
        atomic_write(dup_path, final_txt.as_bytes()).map_err(|e| e.to_string())?;
        let link_dup = format!("[[{}]]", real_dup.strip_suffix(".md").unwrap_or(&real_dup));
        let (settled_n, mut touched_pages) = settle_today_candidates(vault, &day, &new_clean, &link_dup);
        touched_pages.insert(0, dup_path.clone());
        let touched_rels: Vec<String> = touched_pages.iter().map(|p| rel_from_vault(vault, p)).collect();
        let (rid, undo_hint) = if input.commit_git {
            let mut lline = format!(
                "- 合并防错规则（第 {next_occ} 次）：[[{}]]",
                real_dup.strip_suffix(".md").unwrap_or(&real_dup)
            );
            if settled_n > 0 {
                lline.push_str(&format!("；判定当天的纠正候选 {settled_n} 条"));
            }
            record_ledger_and_commit(vault, "合并防错规则 1 条", &[lline], &touched_rels, input.who, None)
        } else {
            (unique_run_id(vault, None), "git commit skipped".to_string())
        };
        return Ok(CorrectResult {
            written: real_dup,
            superseded: Vec::new(),
            mode: "merged".to_string(),
            conflicts: Vec::new(),
            run: rid,
            undo: undo_hint,
        });
    }

    let target_dir_rel = if scope == "global" {
        zones::guardrails_global_rel(vault)
    } else {
        zones::guardrails_project_rel(vault, &proj_name)
    };
    let raw_slug: String = UNSAFE_SLUG_RE
        .replace_all(&new_clean, "")
        .chars()
        .take(28)
        .collect();
    let slug = if raw_slug.trim().is_empty() {
        if zh { "防错规则" } else { "guardrail" }
    } else {
        raw_slug.trim()
    };
    let mut new_path = vault.join(&target_dir_rel).join(format!("{day}｜{slug}.md"));
    if let Some(par) = new_path.parent() {
        fs::create_dir_all(par).map_err(|e| e.to_string())?;
    }
    if new_path.exists() {
        let base_stem = format!(
            "{}-{}",
            new_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| slug.to_string()),
            now.format("%H%M%S")
        );
        new_path = new_path.with_file_name(format!("{base_stem}.md"));
        let mut n = 1usize;
        while new_path.exists() {
            n += 1;
            new_path = new_path.with_file_name(format!("{base_stem}-{n}.md"));
        }
    }

    let real_new = rel_from_vault(vault, &new_path);
    let real_old = if target_canon_rel.is_empty() {
        String::new()
    } else {
        zones::real(vault, &target_canon_rel)
    };
    let link_new = format!("[[{}]]", real_new.strip_suffix(".md").unwrap_or(&real_new));
    let link_old = if real_old.is_empty() {
        String::new()
    } else {
        format!("[[{}]]", real_old.strip_suffix(".md").unwrap_or(&real_old))
    };

    // Inspect target's supersede chain & inline change notes + same-scope superseded guardrails
    let mut prior: Vec<(PathBuf, String)> = same_scope_supersede;
    let mut already_superseded = false;
    let mut conflict_msgs: Vec<String> = Vec::new();
    let mut memo: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();

    if let Some(ref tpath) = target_path {
        if target_meta
            .get("status")
            .map(|s| s.to_lowercase())
            .as_deref()
            == Some("superseded")
        {
            already_superseded = true;
            match follow_supersede_head(vault, tpath.clone(), &mut memo) {
                Some(head) if &head != tpath => {
                    if !prior.iter().any(|(p, _)| p == &head) {
                        prior.push((head, "stale: the page named was already superseded".to_string()));
                    }
                }
                None => {
                    let trel = rel_from_vault(vault, tpath);
                    let prev_auth = target_meta
                        .get("superseded_by_author")
                        .cloned()
                        .unwrap_or_else(|| "(no author)".to_string());
                    let prev_at = target_meta
                        .get("superseded_at")
                        .cloned()
                        .unwrap_or_else(|| "?".to_string());
                    conflict_msgs.push(format!(
                        "{trel} by {prev_auth} at {prev_at}: unresolved: the page named is superseded, but its superseded_by chain is broken or goes round"
                    ));
                }
                _ => {}
            }
        } else {
            if matches!(
                target_meta.get("type").map(String::as_str),
                Some("correction" | "guardrail")
            ) {
                if let Some(prev_auth) = target_meta.get("author").filter(|a| !a.is_empty()) {
                    if !author_str.is_empty() && prev_auth != author_str {
                        let trel = rel_from_vault(vault, tpath);
                        let prev_at = target_meta
                            .get("written_at")
                            .or_else(|| target_meta.get("date"))
                            .cloned()
                            .unwrap_or_else(|| "?".to_string());
                        let said = extract_now_line(&target_text);
                        conflict_msgs.push(format!(
                            "{trel} by {prev_auth} at {prev_at} said \"{said}\"; overrides: the page named is another person's correction"
                        ));
                    }
                }
            }
            let old_lines: Vec<&str> = target_text.lines().collect();
            let mut j = grounded_line + 1;
            while j < old_lines.len() {
                let lt = old_lines[j].trim_start();
                if !lt.starts_with("- ⚠ 已改") && !lt.starts_with("- ⚠ changed") {
                    break;
                }
                for lk in extract_wikilinks(lt) {
                    if let Some(lp) = resolve_wikilink_file(vault, &lk) {
                        if let Some(head) = follow_supersede_head(vault, lp, &mut memo) {
                            if !prior.iter().any(|(p, _)| p == &head) {
                                prior.push((
                                    head,
                                    "same line: an earlier correction of this line was in force"
                                        .to_string(),
                                ));
                            }
                        }
                    }
                }
                j += 1;
            }
        }
    }

    let links_prior: Vec<String> = prior
        .iter()
        .map(|(p, _)| {
            let r = rel_from_vault(vault, p);
            format!("[[{}]]", r.strip_suffix(".md").unwrap_or(&r))
        })
        .collect();
    let mut sup_links: Vec<String> = Vec::new();
    if !link_old.is_empty() {
        sup_links.push(link_old.clone());
    }
    for lk in &links_prior {
        if !sup_links.contains(lk) {
            sup_links.push(lk.clone());
        }
    }

    let title_short: String = new_clean.chars().take(40).collect();
    let title_val = format!(
        "\"{}{}\"",
        if zh { "防错规则：" } else { "Guardrail: " },
        title_short.replace('"', "'")
    );
    let how_prefix = if zh {
        if scope == "global" { "[通用] " } else { "[项目] " }
    } else if scope == "global" {
        "[global] "
    } else {
        "[project] "
    };
    let how_val = format!(
        "\"{}{}\"",
        how_prefix,
        new_clean.replace('"', "'")
    );

    let mut fm_fields: Vec<(&str, String)> = vec![
        ("title", title_val),
        ("type", "guardrail".to_string()),
        ("status", "active".to_string()),
        ("scope", scope.clone()),
        ("scope_confidence", scope_conf.clone()),
        ("category", category.clone()),
        ("date", day.clone()),
        ("source", src_tag.to_string()),
        ("occurrences", "1".to_string()),
        ("how", how_val),
    ];
    if !when_clean.is_empty() {
        fm_fields.push(("when", format!("\"{}\"", when_clean.replace('"', "'"))));
    }
    if scope == "project" {
        if !proj_name.is_empty() {
            fm_fields.push(("project", format!("\"{}\"", proj_name.replace('"', "'"))));
        }
        if !proj_root.is_empty() {
            fm_fields.push(("project_root", proj_root.clone()));
        }
    }
    if let Some(ref tpath) = target_path {
        let base_t = target_meta.get("title").cloned().unwrap_or_else(|| {
            tpath
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let extra_t = target_meta.get("topic_terms").cloned().unwrap_or_default();
        let topic_joined: String = [base_t.as_str(), extra_t.as_str()]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .replace('"', "'")
            .chars()
            .take(120)
            .collect();
        if !topic_joined.is_empty() {
            fm_fields.push(("topic_terms", format!("\"{topic_joined}\"")));
        }
    }
    if !author_str.is_empty() {
        fm_fields.push(("author", author_str.to_string()));
    }
    fm_fields.push(("written_at", written_at));
    if !sup_links.is_empty() {
        fm_fields.push(("supersedes", format!("\"{}\"", sup_links.join(" "))));
    }

    let scope_desc_zh = if scope == "global" {
        "通用（跨项目生效）".to_string()
    } else if proj_root.is_empty() {
        format!("仅限项目「{proj_name}」（判定：{scope_conf}）")
    } else {
        format!("仅限项目「{proj_name}」（{proj_root}；判定：{scope_conf}）")
    };
    let scope_desc_en = if scope == "global" {
        "Global (applies across all projects)".to_string()
    } else if proj_root.is_empty() {
        format!("Project-scoped: {proj_name} (confidence: {scope_conf})")
    } else {
        format!("Project-scoped: {proj_name} ({proj_root}; confidence: {scope_conf})")
    };

    let mut body = if zh {
        let mut s = format!("# 防错规则：{new_clean}\n\n");
        s.push_str(&format!("- 适用范围：{scope_desc_zh}\n"));
        s.push_str(&format!("- 分类：{category}\n"));
        if !when_clean.is_empty() {
            s.push_str(&format!("- 触发场景：{when_clean}\n"));
        }
        if !old_clean.is_empty() {
            s.push_str(&format!("- 曾犯错误：{old_clean}\n"));
        }
        s.push_str(&format!("- 正确规则：{new_clean}\n"));
        if !old_clean.is_empty() {
            s.push_str(&format!("- 原来 {old_clean} → 改成 {new_clean}（{hm}）\n"));
        }
        let origin_note = if !src_ref.is_empty() {
            format!("来自 {src_ref}")
        } else if !link_old.is_empty() {
            format!("取代 {link_old}")
        } else {
            format!("由 {src_tag} 写入")
        };
        s.push_str(&format!(
            "- 出处：{origin_note}{}；不对就改或用 `lmemory guardrails promote` 调整作用域。\n",
            if author_str.is_empty() {
                String::new()
            } else {
                format!("（{author_str}）")
            }
        ));
        s
    } else {
        let mut s = format!("# Guardrail: {new_clean}\n\n");
        s.push_str(&format!("- Scope: {scope_desc_en}\n"));
        s.push_str(&format!("- Category: {category}\n"));
        if !when_clean.is_empty() {
            s.push_str(&format!("- Trigger: {when_clean}\n"));
        }
        if !old_clean.is_empty() {
            s.push_str(&format!("- Mistake: {old_clean}\n"));
        }
        s.push_str(&format!("- Rule: {new_clean}\n"));
        if !old_clean.is_empty() {
            s.push_str(&format!("- was {old_clean} → now {new_clean} ({hm})\n"));
        }
        let origin_note = if !src_ref.is_empty() {
            format!("from {src_ref}")
        } else if !link_old.is_empty() {
            format!("supersedes {link_old}")
        } else {
            format!("recorded by {src_tag}")
        };
        s.push_str(&format!(
            "- Source: {origin_note}{}; edit or run `lmemory guardrails promote` to adjust scope.\n",
            if author_str.is_empty() {
                String::new()
            } else {
                format!(" ({author_str})")
            }
        ));
        s
    };
    if !links_prior.is_empty() {
        if zh {
            body.push_str(&format!(
                "- 取代同作用域旧规则（以新规则为准）：{}\n",
                links_prior.join("、")
            ));
        } else {
            body.push_str(&format!(
                "- Replaces prior same-scope rule(s) (the newer one holds): {}\n",
                links_prior.join(", ")
            ));
        }
    }

    let full_new = format!("{}\n{}", set_frontmatter_fields("", &fm_fields).trim_end(), body);
    atomic_write(&new_path, full_new.as_bytes()).map_err(|e| e.to_string())?;

    let mut touched_paths: Vec<PathBuf> = vec![new_path.clone()];
    let mut superseded_list: Vec<String> = Vec::new();
    if !real_old.is_empty() {
        superseded_list.push(real_old.clone());
    }

    let build_stamp = |is_corr_page: bool, has_topic: bool| -> Vec<(&'static str, String)> {
        let mut st = vec![
            ("status", "superseded".to_string()),
            ("superseded_by", format!("\"{link_new}\"")),
            ("superseded_at", day.clone()),
        ];
        if !author_str.is_empty() {
            st.push(("superseded_by_author", author_str.to_string()));
        }
        if is_corr_page && has_topic {
            st.push(("topic_terms", "\"\"".to_string()));
        }
        st
    };

    for (ppath, why) in &prior {
        let Ok(ptxt) = fs::read_to_string(ppath) else {
            continue;
        };
        let (pmeta, _) = split_frontmatter(&ptxt);
        let prel = rel_from_vault(vault, ppath);
        let ptype = pmeta.get("type").map(String::as_str).unwrap_or("");
        let pauth = pmeta
            .get("author")
            .cloned()
            .unwrap_or_else(|| "(no author)".to_string());
        let pat = pmeta
            .get("written_at")
            .or_else(|| pmeta.get("date"))
            .cloned()
            .unwrap_or_else(|| "?".to_string());
        let psaid = extract_now_line(&ptxt);
        if ptype == "guardrail" || is_small_decision_page(&ptxt) {
            let stamp = build_stamp(
                matches!(ptype, "correction" | "guardrail"),
                pmeta.contains_key("topic_terms"),
            );
            let updated = set_frontmatter_fields(&ptxt, &stamp);
            let _ = atomic_write(ppath, updated.as_bytes());
            touched_paths.push(ppath.clone());
            if !superseded_list.contains(&prel) {
                superseded_list.push(prel.clone());
            }
            if target_path.is_some() {
                conflict_msgs.push(format!(
                    "{prel} by {pauth} at {pat} said \"{psaid}\"; {why} (marked superseded)"
                ));
            }
        } else {
            conflict_msgs.push(format!(
                "{prel} by {pauth} at {pat} said \"{psaid}\"; {why} (long page left active)"
            ));
        }
    }

    let mut mode = if !superseded_list.is_empty() && target_path.is_none() {
        "superseded".to_string()
    } else {
        "recorded".to_string()
    };
    if let Some(ref tpath) = target_path {
        if already_superseded {
            mode = "page".to_string();
        } else if is_small_decision_page(&target_text) {
            let stamp = build_stamp(
                matches!(
                    target_meta.get("type").map(String::as_str),
                    Some("correction" | "guardrail")
                ),
                target_meta.contains_key("topic_terms"),
            );
            let updated = set_frontmatter_fields(&target_text, &stamp);
            atomic_write(tpath, updated.as_bytes()).map_err(|e| e.to_string())?;
            touched_paths.push(tpath.clone());
            mode = "page".to_string();
        } else {
            let mut lines: Vec<String> = target_text.lines().map(String::from).collect();
            let note_line = if zh {
                format!("  - ⚠ 已改（{day}）：{new_clean} → {link_new}")
            } else {
                format!("  - ⚠ changed ({day}): {new_clean} → {link_new}")
            };
            let mut at = grounded_line + 1;
            while at < lines.len() {
                let lt = lines[at].trim_start();
                if lt.starts_with("- ⚠ 已改") || lt.starts_with("- ⚠ changed") {
                    at += 1;
                } else {
                    break;
                }
            }
            lines.insert(at, note_line);
            atomic_write(tpath, format!("{}\n", lines.join("\n")).as_bytes())
                .map_err(|e| e.to_string())?;
            touched_paths.push(tpath.clone());
            mode = "line".to_string();
        }
    }

    let corr_log = zones::path(vault, CORR_LOG_REL);
    let named_project = scope == "project" && !matches!(proj_name.as_str(), "" | "未归类" | "unscoped");
    if corr_log.is_file() && (scope == "global" || (target_path.is_some() && !named_project)) {
        let old_disp = if old_clean.is_empty() {
            if zh { "（没说）" } else { "(not said)" }
        } else {
            old_clean.as_str()
        };
        let log_entry = if zh {
            format!(
                "- {day} [{scope}] 原来 {old_disp}{} → 改成 {new_clean}（{link_new}）；由 {src_tag} 记入防错规则\n",
                if link_old.is_empty() {
                    String::new()
                } else {
                    format!("（{link_old}）")
                }
            )
        } else {
            format!(
                "- {day} [{scope}] was {old_disp}{} → now {new_clean} ({link_new}); recorded in guardrails by {src_tag}\n",
                if link_old.is_empty() {
                    String::new()
                } else {
                    format!(" ({link_old})")
                }
            )
        };
        let existing_log = fs::read_to_string(&corr_log).unwrap_or_default();
        let prefix_nl = if existing_log.is_empty() || existing_log.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        if let Ok(mut fh) = OpenOptions::new().append(true).open(&corr_log) {
            let _ = write!(fh, "{prefix_nl}{log_entry}");
            touched_paths.push(corr_log);
        }
    }

    let (settled_n, settled_pages) = settle_today_candidates(vault, &day, &new_clean, &link_new);
    touched_paths.extend(settled_pages);

    let touched_rels: Vec<String> = touched_paths
        .iter()
        .map(|p| rel_from_vault(vault, p))
        .collect();

    let (rid, undo_hint) = if input.commit_git {
        let what = match mode.as_str() {
            "page" => "旧页整页标为 superseded",
            "line" => "旧页那一行下面加了「已改」",
            "superseded" => "取代同作用域旧防错规则",
            _ => "新增防错规则",
        };
        let mut lline = format!(
            "- 防错规则（{scope}）：[[{}]]",
            real_new.strip_suffix(".md").unwrap_or(&real_new)
        );
        if !real_old.is_empty() {
            lline.push_str(&format!(
                "，取代 [[{}]]（{what}）",
                real_old.strip_suffix(".md").unwrap_or(&real_old)
            ));
        } else if !superseded_list.is_empty() {
            lline.push_str(&format!("（{what} {} 条）", superseded_list.len()));
        }
        if settled_n > 0 {
            lline.push_str(&format!("；判定当天的纠正候选 {settled_n} 条"));
        }
        record_ledger_and_commit(vault, "防错规则 1 条", &[lline], &touched_rels, input.who, None)
    } else {
        (
            unique_run_id(vault, None),
            "git commit skipped".to_string(),
        )
    };

    Ok(CorrectResult {
        written: real_new,
        superseded: superseded_list,
        mode,
        conflicts: conflict_msgs,
        run: rid,
        undo: undo_hint,
    })
}

pub fn apply_correction(
    vault: &Path,
    new_text: &str,
    old_text: Option<&str>,
    page_opt: Option<&str>,
    who: Option<&str>,
    commit_git: bool,
) -> Result<CorrectResult, String> {
    upsert_guardrail(
        vault,
        &GuardrailInput {
            new_text,
            old_text,
            page: page_opt,
            who,
            commit_git,
            ..Default::default()
        },
    )
}

pub fn list_guardrails(
    vault: &Path,
    scope_filter: &str,
    project_filter: &str,
) -> Vec<GuardrailRecord> {
    let root = vault.join(zones::guardrails_rel(vault));
    if !root.is_dir() {
        return Vec::new();
    }
    let sf = scope_filter.trim().to_lowercase();
    let pf = project_filter.trim().to_lowercase();
    let mut out = Vec::new();
    for entry in WalkDir::new(&root).into_iter().flatten() {
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|s| s.to_str()) != Some("md")
        {
            continue;
        }
        let Ok(raw) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let (meta, _) = split_frontmatter(&raw);
        let st = meta.get("status").map(|s| s.to_lowercase()).unwrap_or_default();
        if st != "active" && !st.is_empty() {
            continue;
        }
        let rel = rel_from_vault(vault, entry.path());
        let canon_rel = zones::canon(vault, &rel);
        let scope = meta
            .get("scope")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if canon_rel.starts_with("02 经验与方法/防错规则/通用/") {
                    "global".to_string()
                } else {
                    "project".to_string()
                }
            });
        if !sf.is_empty() && sf != "all" && scope != sf {
            continue;
        }
        let project = meta.get("project").cloned().unwrap_or_default();
        let proj_root = meta.get("project_root").cloned().unwrap_or_default();
        if !pf.is_empty()
            && scope == "project"
            && !project.to_lowercase().contains(&pf)
            && !proj_root.to_lowercase().contains(&pf)
        {
            continue;
        }
        let (when, wrong, rule, occ) = extract_guardrail_fields_from_page(&raw);
        out.push(GuardrailRecord {
            rel,
            canon_rel,
            title: meta.get("title").cloned().unwrap_or_default(),
            scope,
            scope_confidence: meta
                .get("scope_confidence")
                .cloned()
                .unwrap_or_else(|| "explicit".to_string()),
            category: meta
                .get("category")
                .cloned()
                .unwrap_or_else(|| "correction".to_string()),
            project,
            project_root: proj_root,
            when,
            wrong,
            rule,
            occurrences: occ,
            date: meta.get("date").cloned().unwrap_or_default(),
            status: if st.is_empty() { "active".to_string() } else { st },
        });
    }
    out.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| b.date.cmp(&a.date))
            .then_with(|| a.rel.cmp(&b.rel))
    });
    out
}

pub fn promote_guardrail(vault: &Path, rel: &str, commit_git: bool) -> Result<Value, String> {
    let _lock = acquire_vault_lock(vault).ok();
    let clean_rel = rel.trim().trim_start_matches('/');
    let src_path = normalize_inside_vault(vault, clean_rel)?;
    if !src_path.is_file() {
        return Err(format!("guardrail not found: {clean_rel}"));
    }
    let raw = fs::read_to_string(&src_path).map_err(|e| e.to_string())?;
    let (meta, body) = split_frontmatter(&raw);
    if meta.get("type").map(String::as_str) != Some("guardrail") {
        return Err(format!("not a guardrail page: {clean_rel}"));
    }
    let global_rel_dir = zones::guardrails_global_rel(vault);
    let global_dir = vault.join(&global_rel_dir);
    fs::create_dir_all(&global_dir).map_err(|e| e.to_string())?;
    let fname = src_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "guardrail.md".to_string());
    let mut dst_path = global_dir.join(&fname);
    if dst_path.exists() && dst_path != src_path {
        let stem = dst_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "guardrail".to_string());
        let stamp = Local::now().format("%H%M%S");
        dst_path = global_dir.join(format!("{stem}-{stamp}.md"));
    }

    let (_, _, rule, _) = extract_guardrail_fields_from_page(&raw);
    let zh = rule.chars().any(is_cjk) || zones::lang(vault) != "en";
    let how_val = format!(
        "\"{} {}\"",
        if zh { "[通用]" } else { "[global]" },
        rule.replace('"', "'")
    );
    let updated_fm = set_frontmatter_fields(
        &raw,
        &[
            ("scope", "global".to_string()),
            ("scope_confidence", "explicit".to_string()),
            ("project", "\"\"".to_string()),
            ("project_root", "\"\"".to_string()),
            ("how", how_val),
        ],
    );
    let fm_head = if let Some(pos) = updated_fm[4..].find("\n---") {
        &updated_fm[..4 + pos + 4]
    } else {
        ""
    };
    let scope_line = if zh {
        "- 适用范围：通用（跨项目生效）"
    } else {
        "- Scope: Global (applies across all projects)"
    };
    let new_body = upsert_body_line(
        body,
        &["- 适用范围：", "- Scope:"],
        scope_line,
        &["# "],
    );
    let final_txt = format!("{fm_head}\n\n{}", new_body.trim_start_matches('\n'));
    atomic_write(&dst_path, final_txt.as_bytes()).map_err(|e| e.to_string())?;
    if dst_path != src_path {
        let _ = fs::remove_file(&src_path);
    }
    let from_rel = rel_from_vault(vault, &src_path);
    let to_rel = rel_from_vault(vault, &dst_path);
    if commit_git {
        let lline = format!(
            "- 提升防错规则为通用：[[{}]]（原 `{from_rel}`）",
            to_rel.strip_suffix(".md").unwrap_or(&to_rel)
        );
        let mut touched = vec![to_rel.clone()];
        if to_rel != from_rel {
            touched.push(from_rel.clone());
        }
        let (rid, undo) = record_ledger_and_commit(
            vault,
            "提升防错规则为通用",
            &[lline],
            &touched,
            None,
            None,
        );
        Ok(json!({ "from": from_rel, "to": to_rel, "scope": "global", "run": rid, "undo": undo }))
    } else {
        Ok(json!({ "from": from_rel, "to": to_rel, "scope": "global" }))
    }
}

fn guardrails_cursor_path(vault: &Path) -> PathBuf {
    state_dir().join(format!(
        "guardrails-extract-{}.json",
        &sha256_hex(vault.to_string_lossy().as_bytes())[..12]
    ))
}

fn first_sentence_snippet(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Split on CJK sentence terminators or `. ` / `.\n` so paths like `src/route.rs` and decimals stay intact.
    let mut end = flat.len();
    for pat in ["\n", "。", "！", "!", ". "] {
        if let Some(pos) = flat.find(pat) {
            if pos < end {
                end = pos;
            }
        }
    }
    let first = flat[..end].trim();
    let pick = if first.chars().count() >= 6 { first } else { flat.as_str() };
    if pick.chars().count() <= max_chars {
        pick.to_string()
    } else {
        let cut: String = pick.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

pub fn extract_guardrails_from_vault(
    vault: &Path,
    all: bool,
    dry_run: bool,
    use_llm: bool,
    days: usize,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    let notes_dir = zones::path(vault, NOTES_DIR_REL);
    if !notes_dir.is_dir() {
        return json!({
            "scanned_files": 0,
            "candidates": 0,
            "created": 0,
            "merged": 0,
            "superseded": 0,
            "llm_used": false,
            "llm_failed_batches": 0,
            "items": [],
        });
    }

    let cutoff_date = if days > 0 {
        Some(
            effective_today()
                .checked_sub_days(chrono::Days::new(days as u64))
                .unwrap_or(NaiveDate::MIN),
        )
    } else {
        None
    };

    let cur_path = guardrails_cursor_path(vault);
    let mut cursor: BTreeMap<String, (i64, u64)> = if all && days == 0 {
        BTreeMap::new()
    } else {
        fs::read_to_string(&cur_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    };

    #[derive(Clone)]
    struct CandTurn {
        id: String,
        source_rel: String,
        project: String,
        project_root: String,
        prev_ask: String,
        prev_ans: String,
        user_text: String,
        category_guess: String,
        cand_line_idx: Option<usize>,
    }

    let mut md_files: Vec<PathBuf> = WalkDir::new(&notes_dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .map(|e| e.path().to_path_buf())
        .collect();
    md_files.sort();

    let mut cands: Vec<CandTurn> = Vec::new();
    let mut scanned_files = 0usize;
    let mut next_cursor: BTreeMap<String, (i64, u64)> = cursor.clone();

    for p in &md_files {
        let rel = rel_from_vault(vault, p);
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if let Some(cut) = cutoff_date {
            let prefix10: String = fname.chars().take(10).collect();
            if let Ok(fd) = NaiveDate::parse_from_str(&prefix10, "%Y-%m-%d") {
                if fd < cut {
                    continue;
                }
            }
        }
        let Ok(md) = fs::metadata(p) else {
            continue;
        };
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let size = md.len();
        if !all && cursor.get(&rel) == Some(&(mtime, size)) {
            continue;
        }

        let Ok(raw) = fs::read_to_string(p) else {
            continue;
        };
        let (meta, _) = split_frontmatter(&raw);
        if let Some(cut) = cutoff_date {
            if let Some(fdate) = meta.get("date") {
                let d10: String = fdate.trim().chars().take(10).collect();
                if let Ok(fd) = NaiveDate::parse_from_str(&d10, "%Y-%m-%d") {
                    if fd < cut {
                        continue;
                    }
                }
            }
        }
        scanned_files += 1;
        next_cursor.insert(rel.clone(), (mtime, size));
        let doc_type = meta.get("type").map(String::as_str).unwrap_or("");
        let proj = meta.get("project").cloned().unwrap_or_default();
        let proj_root = meta.get("project_root").cloned().unwrap_or_default();

        if doc_type == "correction-candidates"
            || fname.ends_with("纠正候选.md")
            || fname.ends_with("Correction candidates.md")
        {
            for (lidx, line) in raw.lines().enumerate() {
                let caps = PENDING_CAND_ZH_RE
                    .captures(line)
                    .map(|c| (c[2].to_string(), c[3].to_string(), c[6].to_string()))
                    .or_else(|| {
                        PENDING_CAND_EN_RE
                            .captures(line)
                            .map(|c| (c[2].to_string(), c[3].to_string(), c[6].to_string()))
                    });
                let Some((said, c_proj, tail)) = caps else {
                    continue;
                };
                if !matches!(
                    tail.as_str(),
                    "待下次蒸馏判定" | "待蒸馏确认" | "pending the next distill"
                ) {
                    continue;
                }
                if let Some((cat, _)) = ai_correction_cue(&said) {
                    cands.push(CandTurn {
                        id: format!("c{}", cands.len()),
                        source_rel: rel.clone(),
                        project: if matches!(c_proj.as_str(), "未知" | "unknown") {
                            String::new()
                        } else {
                            c_proj
                        },
                        project_root: String::new(),
                        prev_ask: String::new(),
                        prev_ans: String::new(),
                        user_text: said,
                        category_guess: cat,
                        cand_line_idx: Some(lidx),
                    });
                }
            }
            continue;
        }

        if doc_type != "session-excerpt" {
            continue;
        }
        let turns: Vec<_> = parse_page_turns(&meta, &raw)
            .into_iter()
            .filter(|t| !t.is_digest_bullet)
            .collect();
        for (idx, t) in turns.iter().enumerate() {
            let ask = t.ask_raw.trim();
            if ask.is_empty() || ask.chars().count() > 800 {
                continue;
            }
            if let Some((cat, _)) = ai_correction_cue(ask) {
                let prev = idx.checked_sub(1).and_then(|pi| turns.get(pi));
                cands.push(CandTurn {
                    id: format!("t{}", cands.len()),
                    source_rel: rel.clone(),
                    project: proj.clone(),
                    project_root: proj_root.clone(),
                    prev_ask: prev.map(|pt| pt.ask_raw.clone()).unwrap_or_default(),
                    prev_ans: prev.map(|pt| pt.ans_raw.clone()).unwrap_or_default(),
                    user_text: ask.to_string(),
                    category_guess: cat,
                    cand_line_idx: None,
                });
            }
        }
    }

    // Optional LLM refinement when enabled & reachable (falls back cleanly to deterministic extraction)
    #[derive(serde::Deserialize)]
    struct LlmItem {
        #[serde(default)]
        id: String,
        #[serde(default)]
        keep: bool,
        #[serde(default)]
        when: String,
        #[serde(default)]
        wrong: String,
        #[serde(default)]
        rule: String,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        category: String,
    }
    #[derive(serde::Deserialize)]
    struct LlmBatchResp {
        #[serde(default)]
        items: Vec<LlmItem>,
    }

    let mut llm_map: HashMap<String, LlmItem> = HashMap::new();
    let mut llm_used = false;
    let mut llm_failed_batches = 0usize;
    let mut failed_files: HashSet<String> = HashSet::new();
    if use_llm && !cands.is_empty() {
        let chunks: Vec<&[CandTurn]> = cands.chunks(12).collect();
        let total_b = chunks.len();
        for (bidx, chunk) in chunks.into_iter().enumerate() {
            if total_b > 1 {
                eprintln!("[progress] guardrails curating batch {}/{total_b} ({} candidates)...", bidx + 1, chunk.len());
            }
            let mut prompt = String::from(
                "下面是从编程会话中筛选出的用户纠正/防错候选。请严格甄别每条：\n- 仅当属于「AI 犯错（改错代码、给出错误建议、修 bug 漏跑测试、理解偏差等）被人工纠正」或「值得下次跨会话遵守的可复用防错规则」时才填 `keep: true`；\n- 若只是一次性开发指令、功能调整、故障排查提问或用户自言自语改口，必须填 `keep: false`；\n- 对 `keep: true` 的条目，将 `rule` 提炼为简洁、可执行的祈使防错规则；拿不准是否跨项目通用时 `scope` 必须填 `\"project\"`。\n严格只输出 JSON：{\"items\":[{\"id\":\"...\",\"keep\":true|false,\"when\":\"触发场景\",\"wrong\":\"AI错误做法\",\"rule\":\"下次应遵循的正确规则\",\"scope\":\"project|global\",\"category\":\"wrong_edit|bad_advice|missing_test|process_rule\"}]}。\n\n",
            );
            for c in chunk {
                prompt.push_str(&format!(
                    "- id={} project={} prev_ask={} prev_ans={} user={}\n",
                    c.id,
                    if c.project.is_empty() { "未知" } else { &c.project },
                    first_sentence_snippet(&c.prev_ask, 100),
                    first_sentence_snippet(&c.prev_ans, 120),
                    first_sentence_snippet(&c.user_text, 240)
                ));
            }
            let mut batch_ok = false;
            if let Ok(reply) = crate::llm::complete(Some(vault), &prompt, "guardrails", cli_opt, model_opt) {
                let jslice = if let (Some(s), Some(e)) = (reply.find('{'), reply.rfind('}')) {
                    if s <= e { &reply[s..=e] } else { "" }
                } else {
                    ""
                };
                if !jslice.is_empty() {
                    if let Ok(parsed) = serde_json::from_str::<LlmBatchResp>(jslice) {
                        llm_used = true;
                        batch_ok = true;
                        for it in parsed.items {
                            if !it.id.is_empty() {
                                llm_map.insert(it.id.clone(), it);
                            }
                        }
                    }
                }
            }
            if !batch_ok {
                llm_failed_batches += 1;
                for c in chunk {
                    failed_files.insert(c.source_rel.clone());
                }
            }
        }
    }

    let mut created = 0usize;
    let mut merged = 0usize;
    let mut superseded = 0usize;
    let mut items_out: Vec<Value> = Vec::new();
    let mut cand_updates: HashMap<String, Vec<(usize, String)>> = HashMap::new();

    for c in &cands {
        let (when_s, wrong_s, rule_s, scope_s, cat_s) = if use_llm {
            let Some(llm) = llm_map.get(&c.id) else {
                continue;
            };
            if !llm.keep || llm.rule.trim().is_empty() {
                continue;
            }
            (
                llm.when.trim().to_string(),
                llm.wrong.trim().to_string(),
                llm.rule.trim().to_string(),
                if llm.scope.trim().is_empty() { None } else { Some(llm.scope.as_str()) },
                if llm.category.trim().is_empty() {
                    c.category_guess.as_str()
                } else {
                    llm.category.as_str()
                },
            )
        } else {
            let prev_was_corr = !c.prev_ask.trim().is_empty() && ai_correction_cue(&c.prev_ask).is_some();
            let w = if !c.prev_ask.trim().is_empty() && !prev_was_corr {
                first_sentence_snippet(&c.prev_ask, 100)
            } else {
                match c.category_guess.as_str() {
                    "missing_test" => "修复 Bug 或改动代码准备交付时".to_string(),
                    "wrong_edit" => "修改项目代码时".to_string(),
                    "bad_advice" => "给出技术建议或诊断方案时".to_string(),
                    _ => "执行同类任务时".to_string(),
                }
            };
            let wr = if !c.prev_ans.trim().is_empty() && !prev_was_corr {
                first_sentence_snippet(&c.prev_ans, 140)
            } else {
                String::new()
            };
            let rl = first_sentence_snippet(&c.user_text, 280);
            (w, wr, rl, None, c.category_guess.as_str())
        };

        if dry_run {
            let (sc, conf, pn, _) = resolve_guardrail_scope(
                scope_s,
                &rule_s,
                &wrong_s,
                &when_s,
                if c.project.is_empty() { None } else { Some(c.project.as_str()) },
                if c.project_root.is_empty() { None } else { Some(c.project_root.as_str()) },
                zones::lang(vault) == "en",
            );
            items_out.push(json!({
                "source": c.source_rel,
                "scope": sc,
                "confidence": conf,
                "project": pn,
                "category": cat_s,
                "when": when_s,
                "wrong": wrong_s,
                "rule": rule_s,
            }));
            continue;
        }

        let src_link = format!("[[{}]]", c.source_rel.strip_suffix(".md").unwrap_or(&c.source_rel));
        if let Ok(res) = upsert_guardrail(
            vault,
            &GuardrailInput {
                new_text: &rule_s,
                old_text: if wrong_s.is_empty() { None } else { Some(&wrong_s) },
                when: if when_s.is_empty() { None } else { Some(&when_s) },
                scope: scope_s,
                project: if c.project.is_empty() { None } else { Some(&c.project) },
                project_root: if c.project_root.is_empty() { None } else { Some(&c.project_root) },
                category: Some(cat_s),
                source: Some("lmemory-guardrails-extract"),
                source_ref: Some(&src_link),
                commit_git: false,
                ..Default::default()
            },
        ) {
            match res.mode.as_str() {
                "merged" => merged += 1,
                "superseded" => superseded += 1,
                _ => created += 1,
            }
            if let Some(lidx) = c.cand_line_idx {
                let target_link = format!(
                    "[[{}]]",
                    res.written.strip_suffix(".md").unwrap_or(&res.written)
                );
                cand_updates
                    .entry(c.source_rel.clone())
                    .or_default()
                    .push((lidx, target_link));
            }
            items_out.push(json!({
                "written": res.written,
                "mode": res.mode,
                "category": cat_s,
                "source": c.source_rel,
            }));
        }
    }

    if !dry_run {
        for (rel, updates) in cand_updates {
            let p = vault.join(&rel);
            if let Ok(raw) = fs::read_to_string(&p) {
                let mut lines: Vec<String> = raw.lines().map(String::from).collect();
                let mut changed = false;
                for (lidx, link_new) in updates {
                    if let Some(line) = lines.get_mut(lidx) {
                        for tail in ["待下次蒸馏判定", "待蒸馏确认", "pending the next distill"] {
                            if line.ends_with(tail) {
                                let prefix_len = line.len().saturating_sub(tail.len());
                                let verdict = if tail == "pending the next distill" {
                                    format!("verdict: holds → {link_new}")
                                } else {
                                    format!("判定：成立 → {link_new}")
                                };
                                *line = format!("{}{verdict}", &line[..prefix_len]);
                                changed = true;
                                break;
                            }
                        }
                    }
                }
                if changed {
                    let _ = atomic_write(&p, format!("{}\n", lines.join("\n")).as_bytes());
                    if let Ok(md) = fs::metadata(&p) {
                        let mtime = md
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        next_cursor.insert(rel, (mtime, md.len()));
                    }
                }
            }
        }
        for failed_rel in &failed_files {
            next_cursor.remove(failed_rel);
        }
        cursor = next_cursor;
        if let Some(par) = cur_path.parent() {
            let _ = fs::create_dir_all(par);
        }
        if let Ok(js) = serde_json::to_string(&cursor) {
            let _ = atomic_write(&cur_path, js.as_bytes());
        }
    }

    json!({
        "scanned_files": scanned_files,
        "candidates": cands.len(),
        "created": created,
        "merged": merged,
        "superseded": superseded,
        "llm_used": llm_used,
        "llm_failed_batches": llm_failed_batches,
        "items": items_out,
    })
}

pub fn cli_guardrails(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut sub = String::new();
    let mut scope_val = String::new();
    let mut proj_val = String::new();
    let mut proj_root_val = String::new();
    let mut when_val = String::new();
    let mut wrong_val = String::new();
    let mut rule_val = String::new();
    let mut cat_val = String::new();
    let mut cli_opt = String::new();
    let mut model_opt = String::new();
    let mut days_val: usize = 0;
    let mut all = false;
    let mut dry_run = false;
    let mut use_llm = true;
    let mut as_json = false;
    let mut positional: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "list" | "add" | "extract" | "promote" if sub.is_empty() => {
                sub = args[i].clone();
                i += 1;
            }
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--scope" if i + 1 < args.len() => {
                scope_val = args[i + 1].clone();
                i += 2;
            }
            "--project" if i + 1 < args.len() => {
                proj_val = args[i + 1].clone();
                i += 2;
            }
            "--project-root" if i + 1 < args.len() => {
                proj_root_val = args[i + 1].clone();
                i += 2;
            }
            "--when" if i + 1 < args.len() => {
                when_val = args[i + 1].clone();
                i += 2;
            }
            "--wrong" | "--old" if i + 1 < args.len() => {
                wrong_val = args[i + 1].clone();
                i += 2;
            }
            "--rule" | "--new" if i + 1 < args.len() => {
                rule_val = args[i + 1].clone();
                i += 2;
            }
            "--category" if i + 1 < args.len() => {
                cat_val = args[i + 1].clone();
                i += 2;
            }
            "--cli" if i + 1 < args.len() => {
                cli_opt = args[i + 1].clone();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_opt = args[i + 1].clone();
                i += 2;
            }
            "--days" if i + 1 < args.len() => {
                let Ok(n) = args[i + 1].trim().parse::<usize>() else {
                    eprintln!("--days must be a non-negative integer");
                    return 2;
                };
                days_val = n;
                i += 2;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--no-llm" => {
                use_llm = false;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => {
                positional.push(other.to_string());
                i += 1;
            }
        }
    }

    if sub.is_empty() {
        sub = "list".to_string();
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT), or pass --vault");
        return 2;
    };

    match sub.as_str() {
        "list" => {
            let rows = list_guardrails(&v, &scope_val, &proj_val);
            if as_json {
                let items: Vec<Value> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "rel": r.rel,
                            "scope": r.scope,
                            "scope_confidence": r.scope_confidence,
                            "category": r.category,
                            "project": r.project,
                            "project_root": r.project_root,
                            "when": r.when,
                            "wrong": r.wrong,
                            "rule": r.rule,
                            "occurrences": r.occurrences,
                            "date": r.date,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into()));
            } else if rows.is_empty() {
                println!("(no active guardrails)");
            } else {
                for r in rows {
                    let tag = if r.scope == "global" {
                        "[global]".to_string()
                    } else {
                        format!("[project:{}]", if r.project.is_empty() { "?" } else { &r.project })
                    };
                    println!(
                        "- {tag} ({} x{}) {} ({})",
                        r.category, r.occurrences, r.rule, r.rel
                    );
                }
            }
            0
        }
        "add" => {
            if rule_val.trim().is_empty() {
                rule_val = positional.join(" ");
            }
            if rule_val.trim().is_empty() {
                eprintln!("usage: lmemory guardrails add --rule <text> [--wrong <text>] [--when <text>] [--scope global|project] [--project <name_or_path>] [--category <cat>]");
                return 2;
            }
            match upsert_guardrail(
                &v,
                &GuardrailInput {
                    new_text: &rule_val,
                    old_text: if wrong_val.is_empty() { None } else { Some(&wrong_val) },
                    when: if when_val.is_empty() { None } else { Some(&when_val) },
                    scope: if scope_val.is_empty() { None } else { Some(&scope_val) },
                    project: if proj_val.is_empty() { None } else { Some(&proj_val) },
                    project_root: if proj_root_val.is_empty() { None } else { Some(&proj_root_val) },
                    category: if cat_val.is_empty() { None } else { Some(&cat_val) },
                    source: Some("lmemory-guardrails"),
                    commit_git: true,
                    ..Default::default()
                },
            ) {
                Ok(res) => {
                    println!(
                        "{}",
                        json!({
                            "written": res.written,
                            "mode": res.mode,
                            "superseded": res.superseded,
                            "run": res.run,
                        })
                    );
                    0
                }
                Err(e) => {
                    println!("{}", json!({ "error": e }));
                    1
                }
            }
        }
        "extract" => {
            let res = extract_guardrails_from_vault(
                &v,
                all,
                dry_run,
                use_llm,
                days_val,
                if cli_opt.is_empty() { None } else { Some(cli_opt.as_str()) },
                if model_opt.is_empty() { None } else { Some(model_opt.as_str()) },
            );
            println!("{res}");
            0
        }
        "promote" => {
            let Some(target_rel) = positional.first() else {
                eprintln!("usage: lmemory guardrails promote <vault-rel-path>");
                return 2;
            };
            match promote_guardrail(&v, target_rel, true) {
                Ok(res) => {
                    println!("{res}");
                    0
                }
                Err(e) => {
                    println!("{}", json!({ "error": e }));
                    1
                }
            }
        }
        _ => {
            eprintln!("usage: lmemory guardrails <list|add|extract|promote> ...");
            2
        }
    }
}

pub fn cli_correct(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut new_val = String::new();
    let mut old_val = String::new();
    let mut page_val = String::new();
    let mut scope_val = String::new();
    let mut proj_val = String::new();
    let mut proj_root_val = String::new();
    let mut when_val = String::new();
    let mut cat_val = String::new();
    let mut commit_git = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "apply" => i += 1,
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--new" if i + 1 < args.len() => {
                new_val = args[i + 1].clone();
                i += 2;
            }
            "--old" if i + 1 < args.len() => {
                old_val = args[i + 1].clone();
                i += 2;
            }
            "--page" if i + 1 < args.len() => {
                page_val = args[i + 1].clone();
                i += 2;
            }
            "--scope" if i + 1 < args.len() => {
                scope_val = args[i + 1].clone();
                i += 2;
            }
            "--project" if i + 1 < args.len() => {
                proj_val = args[i + 1].clone();
                i += 2;
            }
            "--project-root" if i + 1 < args.len() => {
                proj_root_val = args[i + 1].clone();
                i += 2;
            }
            "--when" if i + 1 < args.len() => {
                when_val = args[i + 1].clone();
                i += 2;
            }
            "--category" if i + 1 < args.len() => {
                cat_val = args[i + 1].clone();
                i += 2;
            }
            "--commit" => {
                commit_git = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT), or pass --vault");
        return 2;
    };
    if new_val.trim().is_empty() {
        eprintln!("usage: lmemory correct apply --new <text> [--old <text>] [--page <rel>] [--scope global|project] [--project <name_or_path>] [--when <text>] [--category <cat>]");
        return 2;
    }
    match upsert_guardrail(
        &v,
        &GuardrailInput {
            new_text: &new_val,
            old_text: if old_val.is_empty() { None } else { Some(&old_val) },
            when: if when_val.is_empty() { None } else { Some(&when_val) },
            scope: if scope_val.is_empty() { None } else { Some(&scope_val) },
            project: if proj_val.is_empty() { None } else { Some(&proj_val) },
            project_root: if proj_root_val.is_empty() { None } else { Some(&proj_root_val) },
            category: if cat_val.is_empty() { None } else { Some(&cat_val) },
            page: if page_val.is_empty() { None } else { Some(&page_val) },
            commit_git,
            ..Default::default()
        },
    ) {
        Ok(res) => {
            println!(
                "{}",
                json!({
                    "written": res.written,
                    "superseded": res.superseded.first().cloned().unwrap_or_default(),
                    "superseded_all": res.superseded,
                    "mode": res.mode,
                    "conflicts": res.conflicts,
                    "run": res.run,
                })
            );
            0
        }
        Err(e) => {
            println!("{}", json!({ "error": e }));
            1
        }
    }
}

// ============================================================================
// 4. Experience Cards & Skills (`experience.py` & `skills.py`)
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct ExpCard {
    pub id: String,
    pub rel: String,
    pub title: String,
    pub situation: String,
    pub action: String,
    pub result: String,
    pub lesson: String,
    pub when_phrases: Vec<String>,
    pub condition: String,
    #[allow(dead_code)]
    pub source_ref: String,
    pub status: String,
    pub date: String,
    pub adopted_at: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CardUseStats {
    pub offered: usize,
    pub adopted: usize,
    pub again: usize,
    pub last_offered: String,
    pub last_adopted: String,
    pub last_again: String,
}

pub(crate) fn secret_like_text(text: &str) -> bool {
    if SECRET_SHAPE_RE.is_match(text) {
        return true;
    }
    for m in LONG_RUN_RE.find_iter(text) {
        for piece in m.as_str().split(&['-', '_'][..]) {
            if piece.len() >= 24
                && piece.chars().any(|c| c.is_ascii_alphabetic())
                && piece.chars().any(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

pub fn experience_digest_on() -> bool {
    env_flag_on("LMEMORY_EXPERIENCE", true)
}

pub(crate) fn skills_on() -> bool {
    experience_digest_on() && env_flag_on("LMEMORY_SKILLS", true)
}

pub(crate) fn effective_today() -> NaiveDate {
    if let Ok(raw) = env::var("LMEMORY_TODAY") {
        let s: String = raw.trim().chars().take(10).collect();
        if let Ok(d) = NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
            return d;
        }
    }
    Local::now().date_naive()
}

pub(crate) fn hot_days_window(vault: Option<&Path>) -> Option<i64> {
    let mut raw = env::var("LMEMORY_HOT_DAYS")
        .ok()
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    if raw.is_empty() {
        if let Some(v) = vault {
            let st = vault_settings(v);
            if let Some(hd) = st.get("hot_days") {
                raw = hd.trim().to_lowercase();
            }
        }
    }
    if raw.is_empty() {
        return Some(60);
    }
    if matches!(raw.as_str(), "off" | "0" | "no" | "false") {
        return None;
    }
    raw.parse::<i64>().ok().map(|n| n.max(1)).or(Some(60))
}

pub(crate) fn is_idle_cold(
    last_active: &str,
    since: &str,
    window: Option<i64>,
    now: NaiveDate,
) -> bool {
    let Some(w) = window else {
        return false;
    };
    let parse_d = |s: &str| -> Option<NaiveDate> {
        let d10: String = s.trim().chars().take(10).collect();
        NaiveDate::parse_from_str(&d10, "%Y-%m-%d").ok()
    };
    let Some(anchor) = parse_d(last_active).or_else(|| parse_d(since)) else {
        return false;
    };
    (now - anchor).num_days() >= w
}

pub(crate) fn is_card_cold(
    card: &ExpCard,
    used: &BTreeMap<String, CardUseStats>,
    window: Option<i64>,
    now: NaiveDate,
) -> bool {
    let u = used.get(&card.id);
    let last_act = [
        u.map(|x| x.last_adopted.as_str()).unwrap_or(""),
        u.map(|x| x.last_again.as_str()).unwrap_or(""),
        card.adopted_at.as_str(),
    ]
    .into_iter()
    .max()
    .unwrap_or("");
    is_idle_cold(last_act, &card.date, window, now)
}

fn parse_card_fields(body: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in body.lines() {
        if let Some(caps) = EXP_FIELD_RE.captures(line) {
            let key = match caps[1].to_lowercase().as_str() {
                "situation" | "处境" => "处境",
                "action" | "做法" => "做法",
                "result" | "结果" => "结果",
                "lesson" | "通用说法" => "通用说法",
                "when" | "适用于" => "适用于",
                "source" | "出处" => "出处",
                _ => continue,
            };
            out.entry(key.to_string())
                .or_insert_with(|| caps[2].trim().to_string());
        }
    }
    out
}

fn lesson_condition_prefix(lesson: &str) -> String {
    for sep in ["时，", "的时候，", "之前，", "以后，", "时,", "的时候,"] {
        if let Some((left, _)) = lesson.split_once(sep) {
            let cnt = left.chars().count();
            if (2..=40).contains(&cnt) {
                return left.trim().to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn load_experience_cards(vault: &Path) -> Vec<ExpCard> {
    let folder = vault.join(experience_rel(vault));
    if !folder.is_dir() {
        return Vec::new();
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(&folder)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md") && p.is_file())
        .collect();
    entries.sort();

    let mut out = Vec::new();
    for page in entries {
        let Ok(raw) = fs::read_to_string(&page) else {
            continue;
        };
        let (meta, body) = split_frontmatter(&raw);
        if meta.get("type").map(String::as_str) != Some("experience-card") {
            continue;
        }
        let status = meta
            .get("status")
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        if DEAD_STATUSES.contains(&status.as_str()) {
            continue;
        }
        let f = parse_card_fields(body);
        let when_src = meta
            .get("when")
            .or_else(|| f.get("适用于"))
            .cloned()
            .unwrap_or_default();
        let when_phrases: Vec<String> = SPLIT_PHRASE_RE
            .split(&when_src)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let lesson = f.get("通用说法").cloned().unwrap_or_default();
        let stem = page
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let raw_title = meta.get("title").cloned().unwrap_or(stem);
        let title = raw_title
            .strip_prefix("经验｜")
            .or_else(|| raw_title.strip_prefix("Lesson: "))
            .unwrap_or(&raw_title)
            .to_string();
        let fname = page
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let id = meta.get("card_id").cloned().unwrap_or_else(|| {
            let mut h = Sha1::new();
            h.update(fname.as_bytes());
            format!("E{}", &hex::encode(h.finalize())[..4])
        });
        out.push(ExpCard {
            id,
            rel: rel_from_vault(vault, &page),
            condition: lesson_condition_prefix(&lesson),
            title,
            situation: f.get("处境").cloned().unwrap_or_default(),
            action: f.get("做法").cloned().unwrap_or_default(),
            result: f.get("结果").cloned().unwrap_or_default(),
            lesson,
            when_phrases,
            source_ref: meta
                .get("source_ref")
                .or_else(|| f.get("出处"))
                .cloned()
                .unwrap_or_default(),
            status,
            date: meta.get("date").cloned().unwrap_or_default(),
            adopted_at: meta.get("adopted_at").cloned().unwrap_or_default(),
        });
    }
    out
}

pub(crate) fn load_card_usage(vault: &Path) -> BTreeMap<String, CardUseStats> {
    let path = zones::path(vault, EXP_USES_REL);
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let mut out: BTreeMap<String, CardUseStats> = BTreeMap::new();
    for line in raw.lines() {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(cid) = d.get("card").and_then(|v| v.as_str()) else {
            continue;
        };
        let kind = d.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let day10: String = d
            .get("at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(10)
            .collect();
        let entry = out.entry(cid.to_string()).or_default();
        match kind {
            "offered" => {
                entry.offered += 1;
                if day10 > entry.last_offered {
                    entry.last_offered = day10;
                }
            }
            "adopted" => {
                entry.adopted += 1;
                if day10 > entry.last_adopted {
                    entry.last_adopted = day10;
                }
            }
            "again" => {
                entry.again += 1;
                if day10 > entry.last_again {
                    entry.last_again = day10;
                }
            }
            _ => {}
        }
    }
    out
}

fn rank_experience_cards(
    mut cards: Vec<ExpCard>,
    used: &BTreeMap<String, CardUseStats>,
    vault: &Path,
) -> Vec<ExpCard> {
    let window = hot_days_window(Some(vault));
    let now = effective_today();
    let key_of = |c: &ExpCard| {
        let u = used.get(&c.id);
        let warm = !is_card_cold(c, used, window, now);
        let adopted = [
            u.map(|x| x.last_adopted.as_str()).unwrap_or(""),
            u.map(|x| x.last_again.as_str()).unwrap_or(""),
            c.adopted_at.as_str(),
        ]
        .into_iter()
        .max()
        .unwrap_or("")
        .to_string();
        let has_adopted = !adopted.is_empty();
        let offered = u.map_or(0, |x| x.offered);
        let not_passed_over = has_adopted || offered < 3;
        let active = c.status == "active";
        let fresh = c
            .date
            .as_str()
            .max(u.map(|x| x.last_offered.as_str()).unwrap_or(""))
            .to_string();
        (
            warm,
            has_adopted,
            adopted,
            not_passed_over,
            offered,
            active,
            fresh,
            c.rel.clone(),
        )
    };
    cards.sort_by(|a, b| key_of(b).cmp(&key_of(a)));
    cards
}

fn format_exp_digest_line(card: &ExpCard, lang: &str) -> String {
    let base = if !card.lesson.is_empty() {
        &card.lesson
    } else {
        &card.title
    };
    let lesson = base
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(&['。', '.'][..])
        .to_string();
    if lang != "zh" {
        return format!("- {lesson} [{}]", card.id);
    }
    for sep in ["时，", "的时候，", "时,", "的时候,"] {
        if let Some((left, right)) = lesson.split_once(sep) {
            let cnt = left.chars().count();
            if (2..=60).contains(&cnt) && !right.trim().is_empty() {
                return format!("- {} → {}〔{}〕", left.trim(), right.trim(), card.id);
            }
        }
    }
    format!("- {lesson}〔{}〕", card.id)
}

pub fn experience_digest_text(vault: &Path, max_chars: usize) -> String {
    if !experience_digest_on() {
        return String::new();
    }
    let cards = load_experience_cards(vault);
    if cards.is_empty() {
        return String::new();
    }
    let en_cnt = cards
        .iter()
        .filter(|c| {
            let s = if !c.lesson.is_empty() {
                &c.lesson
            } else {
                &c.title
            };
            !s.chars().any(is_cjk)
        })
        .count();
    let lang = if en_cnt * 2 > cards.len() { "en" } else { "zh" };
    let used = load_card_usage(vault);
    let total = cards.len();
    let ranked = rank_experience_cards(cards, &used, vault);
    let mut shown: Vec<ExpCard> = ranked.into_iter().take(30).collect();

    let folder = experience_rel(vault);
    let render = |slice: &[ExpCard]| -> String {
        if slice.is_empty() {
            return String::new();
        }
        let head = if lang == "en" {
            format!(
                "Lmemory experience digest: lessons collected on other tasks; not facts about this project, and not guaranteed right. Each line is \"When <situation>, <what to do> [id]\"; the cards are in \"{folder}\", and the id is the card's card_id or file name."
            )
        } else {
            format!(
                "Lmemory 经验摘要：别的任务里攒下的经验，不是这个项目的事实，也不保证对。每行是「处境 → 做法〔编号〕」，卡片在「{folder}」，编号就是卡里的 card_id 或文件名。"
            )
        };
        let mut lines = vec![head];
        for c in slice {
            lines.push(format_exp_digest_line(c, lang));
        }
        if total > slice.len() {
            let rem = total - slice.len();
            let k = slice.len();
            lines.push(if lang == "en" {
                format!("({rem} more not listed: only the first {k}, by most recently adopted, times offered, then date)")
            } else {
                format!("（还有 {rem} 张没列出：按最近采纳、被提出的次数、日期只列前 {k} 张）")
            });
        }
        lines.push(if lang == "en" {
            "How to use: only when what the user is doing now is genuinely the same situation as one line (not merely a shared word or the same subject), mention it in passing in your reply: \"A lesson from another task you could try: … [id]\", at most two. If none is the same situation, say nothing about them at all, and do not say that there are none.".to_string()
        } else {
            "用法：只有当用户这次要做的事和某一行的处境确实相同（不是只沾到同一个词或同一个题材）时，才在回复里顺带提一句「别的任务里的经验，可以试试：……〔编号〕」，最多两条；没有处境相同的，就一个字都不要提，也不要说没有相关经验。".to_string()
        });
        redact(&lines.join("\n"))
    };

    let mut out = render(&shown);
    while max_chars > 0 && out.chars().count() > max_chars && !shown.is_empty() {
        shown.pop();
        out = render(&shown);
    }
    out
}

fn exp_phrase_words(text: &str) -> BTreeMap<String, f64> {
    let fn_chars: &[char] = &['的', '了', '着', '过', '地', '得', '吗', '呢', '吧', '啊', '在', '是', '有', '和'];
    let mut out = BTreeMap::new();
    for t in tokens(text) {
        if ZH_QUERY_STOP.contains(t.as_str()) || EN_STOP.contains(t.as_str()) {
            continue;
        }
        if is_cjk_bigram(&t) {
            if t.chars().any(|c| fn_chars.contains(&c)) && !LEXICON_CONTENT_ZH.contains(&t) {
                continue;
            }
            if LEXICON_CONTENT_ZH.contains(&t) {
                out.insert(t, 1.0);
            } else if LEXICON_GENERIC_ZH.contains(&t) {
                out.insert(t, 0.5);
            }
        } else if t.len() >= 2 && !t.chars().all(|c| c.is_ascii_digit()) {
            out.insert(t, 1.0);
        }
    }
    out
}

fn lesson_jaccard(a: &str, b: &str) -> f64 {
    let wa: BTreeSet<String> = exp_phrase_words(a).into_keys().collect();
    let wb: BTreeSet<String> = exp_phrase_words(b).into_keys().collect();
    if wa.is_empty() || wb.is_empty() {
        return 0.0;
    }
    let inter = wa.intersection(&wb).count() as f64;
    let union = wa.union(&wb).count() as f64;
    inter / union
}

pub(crate) fn experience_near_duplicates(vault: &Path) -> Vec<(String, String, String, String, f64)> {
    let cards = load_experience_cards(vault);
    let mut out = Vec::new();
    for i in 0..cards.len() {
        for j in (i + 1)..cards.len() {
            let sim = lesson_jaccard(&cards[i].lesson, &cards[j].lesson);
            if sim >= 0.4 {
                out.push((
                    cards[i].id.clone(),
                    cards[i].rel.clone(),
                    cards[j].id.clone(),
                    cards[j].rel.clone(),
                    (sim * 100.0).round() / 100.0,
                ));
            }
        }
    }
    out.sort_by(|a, b| b.4.partial_cmp(&a.4).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn normalize_figures_text(raw: &str) -> String {
    let nfkc: String = raw.nfkc().collect();
    let chars: Vec<char> = nfkc.chars().collect();
    let mut out = String::with_capacity(nfkc.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, ',' | '，' | ' ')
            && i > 0
            && chars[i - 1].is_ascii_digit()
            && i + 3 < chars.len()
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3].is_ascii_digit()
            && !chars.get(i + 4).map_or(false, |x| x.is_ascii_digit())
        {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn contains_whole_figure(src: &str, fig: &str) -> bool {
    for (idx, _) in src.match_indices(fig) {
        let prev = src[..idx].chars().next_back();
        let next = src[idx + fig.len()..].chars().next();
        if !matches!(prev, Some('0'..='9' | '.')) && !matches!(next, Some('0'..='9')) {
            return true;
        }
    }
    false
}

pub(crate) fn unsupported_figures_in_text(target_text: &str, source_text: &str) -> Vec<String> {
    let norm_t = normalize_figures_text(target_text);
    let norm_s = normalize_figures_text(source_text);
    let mut out = Vec::new();
    for m in FIGURE_RE.find_iter(&norm_t) {
        let fig = m.as_str().to_string();
        if !out.contains(&fig) && !contains_whole_figure(&norm_s, &fig) {
            out.push(fig);
        }
    }
    out
}

fn record_card_event(vault: &Path, card_id: &str, kind: &str, session: &str, why: &str) {
    let path = zones::path(vault, EXP_USES_REL);
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let row = json!({
        "at": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "card": card_id,
        "kind": kind,
        "session": session,
        "turn": "",
        "why": why,
    });
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(fh, "{row}");
    }
}

pub fn learn_experience(
    vault: &Path,
    args_json: &Value,
    who: Option<&str>,
    commit_git: bool,
) -> Result<String, String> {
    let _lock = acquire_vault_lock(vault).ok();
    let Some(obj) = args_json.as_object() else {
        return Err("experience card must be a JSON object".to_string());
    };
    let get_str = |k: &str| -> String {
        obj.get(k)
            .and_then(|v| v.as_str())
            .map(|s| redact(s).split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    };

    let src_label = format!(
        "MCP{}",
        who.filter(|w| !w.is_empty() && *w != "local")
            .map(|w| format!("（{w}）"))
            .unwrap_or_default()
    );

    let same_as = get_str("same_as")
        .trim_matches(&['〔', '〕', '[', ']'][..])
        .trim()
        .to_string();
    if !same_as.is_empty() {
        let cards = load_experience_cards(vault);
        if !cards.iter().any(|c| c.id == same_as) {
            return Err(format!(
                "not written: same_as {same_as:?} is not the id of a card in the digest"
            ));
        }
        let sit = get_str("situation").chars().take(200).collect::<String>();
        record_card_event(vault, &same_as, "again", &src_label, &sit);
        return Ok(format!(
            "recorded: the lesson of {same_as} came up again (no new card)"
        ));
    }

    let situation = get_str("situation");
    let action = get_str("action");
    let result = get_str("result");
    let lesson = get_str("lesson");
    let mut title = get_str("title");
    if title.is_empty() && !lesson.is_empty() {
        let first_clause = lesson
            .split(&['，', ','][..])
            .next()
            .unwrap_or(&lesson)
            .trim();
        title = first_clause.chars().take(40).collect();
    }

    let subject_words: Vec<String> = match obj.get("subject") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| redact(s).trim().to_lowercase())
            .filter(|s| s.chars().count() >= 2)
            .collect(),
        Some(Value::String(s)) => SPLIT_PHRASE_RE
            .split(s)
            .map(|x| redact(x).trim().to_lowercase())
            .filter(|x| x.chars().count() >= 2)
            .collect(),
        _ => Vec::new(),
    };

    let quotes_joined: String = obj
        .get("quotes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(redact)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    let combined_card_text = format!("{situation} {action} {result} {lesson} {title}");
    let loose_figs = unsupported_figures_in_text(&combined_card_text, &quotes_joined);
    if !loose_figs.is_empty() {
        let sample = loose_figs.into_iter().take(6).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "not written: these numbers are not in quotes: {sample}. Quote the session line that states each one, or leave the number out"
        ));
    }

    let lesson_title_low = format!("{lesson} {title}").to_lowercase();
    for sw in &subject_words {
        if lesson_title_low.contains(sw) {
            return Err(format!(
                "not written: the lesson or title still names the subject ({sw}); rewrite it with a general word so it reads the same on another subject"
            ));
        }
    }

    let title_cap = if title.chars().any(is_cjk) { 40 } else { 100 };
    if situation.is_empty()
        || action.is_empty()
        || result.is_empty()
        || lesson.is_empty()
        || title.is_empty()
        || title.chars().count() > title_cap
        || secret_like_text(&combined_card_text)
    {
        return Err(
            "not written: fill situation, action, result and lesson; no key-shaped text".to_string(),
        );
    }

    // Lexical twin check (>= 0.5 Jaccard)
    let existing_cards = load_experience_cards(vault);
    if let Some(twin) = existing_cards
        .iter()
        .find(|c| lesson_jaccard(&lesson, &c.lesson) >= 0.5)
    {
        record_card_event(vault, &twin.id, "again", &src_label, "同一条经验（字面检查）");
        return Ok(format!(
            "recorded: the lesson of {} came up again (no new card)",
            twin.id
        ));
    }

    let zh = lesson.chars().any(is_cjk) || title.chars().any(is_cjk);
    let safe_t: String = UNSAFE_SLUG_RE
        .replace_all(&title, "")
        .trim()
        .chars()
        .take(60)
        .collect();
    let safe_t = if safe_t.is_empty() { "经验" } else { &safe_t };
    let fname = if safe_t.chars().any(is_cjk) {
        format!("经验｜{safe_t}.md")
    } else {
        format!("Lesson - {safe_t}.md")
    };

    let folder = vault.join(experience_rel(vault));
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let mut dst = folder.join(&fname);
    if dst.exists() {
        let mut h = Sha1::new();
        h.update(lesson.as_bytes());
        let h6 = &hex::encode(h.finalize())[..6];
        let stem = dst
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| safe_t.to_string());
        dst = dst.with_file_name(format!("{stem}-{h6}.md"));
    }

    let day = Local::now().format("%Y-%m-%d").to_string();
    let full_title = if zh {
        format!("经验｜{title}")
    } else {
        format!("Lesson: {title}")
    };
    let page_body = if zh {
        format!(
            "---\ntitle: \"{}\"\ntype: experience-card\nstatus: provisional\nsource_ref: \"{}\"\ndate: {day}\nsource: lmemory-learn\n---\n\n# {full_title}\n\n- 处境：{situation}\n- 做法：{action}\n- 结果：{result}\n- 通用说法：{lesson}\n- 出处：{src_label}（从会话里抽出，没人核对过；不对就改或删）\n",
            full_title.replace('"', "'"),
            src_label.replace('"', "'")
        )
    } else {
        format!(
            "---\ntitle: \"{}\"\ntype: experience-card\nstatus: provisional\nsource_ref: \"{}\"\ndate: {day}\nsource: lmemory-learn\n---\n\n# {full_title}\n\n- Situation: {situation}\n- Action: {action}\n- Result: {result}\n- Lesson: {lesson}\n- Source: {src_label} (taken from a session, not checked by anyone; fix or delete it if wrong)\n",
            full_title.replace('"', "'"),
            src_label.replace('"', "'")
        )
    };
    atomic_write(&dst, page_body.as_bytes()).map_err(|e| e.to_string())?;

    let real_rel = rel_from_vault(vault, &dst);
    let canon_rel = zones::canon(vault, &real_rel);
    if commit_git {
        let lline = format!(
            "- 经验卡：[[{}]]（{src_label}）",
            canon_rel.strip_suffix(".md").unwrap_or(&canon_rel)
        );
        let (rid, undo_hint) = record_ledger_and_commit(
            vault,
            "MCP 经验卡 1 张",
            &[lline],
            std::slice::from_ref(&real_rel),
            who,
            None,
        );
        Ok(format!("learned: {canon_rel}\nrun: {rid}\nundo: {undo_hint}"))
    } else {
        Ok(canon_rel)
    }
}

pub fn cli_experience(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut sub = "digest".to_string();
    let mut json_arg = String::new();
    let mut query_parts = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--json" if i + 1 < args.len() => {
                json_arg = args[i + 1].clone();
                i += 2;
            }
            "--source" if i + 1 < args.len() => {
                i += 2;
            }
            "digest" | "learn" | "suggest" if sub == "digest" && query_parts.is_empty() => {
                sub = args[i].clone();
                i += 1;
            }
            other => {
                query_parts.push(other.to_string());
                i += 1;
            }
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };

    match sub.as_str() {
        "learn" => {
            let raw = if !json_arg.is_empty() {
                json_arg
            } else {
                let mut buf = String::new();
                let _ = std::io::stdin().read_to_string(&mut buf);
                buf
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                eprintln!("learn: the card must be JSON");
                return 2;
            };
            match learn_experience(&v, &val, None, false) {
                Ok(written_or_note) => {
                    if written_or_note.starts_with("recorded:") {
                        println!("{}", json!({"written": "", "reason": written_or_note}));
                        1
                    } else {
                        println!("{}", json!({"written": written_or_note, "reason": ""}));
                        0
                    }
                }
                Err(why) => {
                    println!("{}", json!({"written": "", "reason": why}));
                    1
                }
            }
        }
        "suggest" => {
            let q = query_parts.join(" ");
            let qw = exp_phrase_words(&q);
            let cards = load_experience_cards(&v);
            let mut hits: Vec<(f64, ExpCard, String)> = Vec::new();
            for c in cards {
                let mut phrases = c.when_phrases.clone();
                if !c.condition.is_empty() {
                    phrases.push(c.condition.clone());
                }
                let mut best = (0.0_f64, 0usize, String::new());
                for ph in phrases {
                    let pw = exp_phrase_words(&ph);
                    if pw.is_empty() {
                        continue;
                    }
                    let total_w: f64 = pw.values().sum();
                    let matched: Vec<&String> = pw.keys().filter(|k| qw.contains_key(*k)).collect();
                    let cov = matched.iter().map(|k| pw[*k]).sum::<f64>() / total_w;
                    if (cov, matched.len()) > (best.0, best.1) {
                        best = (cov, matched.len(), ph);
                    }
                }
                if best.0 >= 0.6 && best.1 >= 2 {
                    hits.push((best.0 + 0.01 * (best.1 as f64), c, best.2));
                }
            }
            hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            if hits.is_empty() {
                println!("suggestions: none");
            } else {
                println!("建议（别的任务里的经验，不是这个问题的事实；处境像的话可以试试，不像就忽略）：");
                for (_, c, ph) in hits.into_iter().take(2) {
                    println!(
                        "- {}〔{}；对上「{ph}」〕",
                        if c.lesson.is_empty() {
                            &c.title
                        } else {
                            &c.lesson
                        },
                        zones::canon(&v, &c.rel)
                    );
                }
            }
            0
        }
        _ => {
            let txt = experience_digest_text(&v, 0);
            if txt.is_empty() {
                println!("(no experience cards)");
            } else {
                println!("{txt}");
            }
            0
        }
    }
}

#[derive(Debug, Clone)]
struct SkillDoc {
    id: String,
    rel: String,
    path: PathBuf,
    name: String,
    use_when: String,
    #[allow(dead_code)]
    steps: Vec<String>,
    cards: Vec<String>,
    status: String,
    drafted: String,
    promoted: String,
    lang: &'static str,
}

fn extract_md_section(body: &str, heads: &[&str]) -> String {
    let mut in_target = false;
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if line.starts_with("## ") {
            if in_target {
                break;
            }
            if heads.contains(&trimmed) {
                in_target = true;
            }
            continue;
        }
        if in_target {
            out.push(line);
        }
    }
    out.join("\n")
}

fn load_skills(vault: &Path, include_retired: bool) -> Vec<SkillDoc> {
    let folder = vault.join(skills_rel(vault));
    if !folder.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&folder)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md") && p.is_file())
        .collect();
    files.sort();

    let mut out = Vec::new();
    for page in files {
        let Ok(raw) = fs::read_to_string(&page) else {
            continue;
        };
        let (meta, body) = split_frontmatter(&raw);
        if meta.get("type").map(String::as_str) != Some("lmemory-skill") {
            continue;
        }
        let status = meta
            .get("status")
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_else(|| "draft".to_string());
        if DEAD_STATUSES.contains(&status.as_str()) && !include_retired {
            continue;
        }
        let step_sec = extract_md_section(body, &["## 做法", "## Steps"]);
        let steps: Vec<String> = step_sec
            .lines()
            .filter_map(|ln| SKILL_STEP_RE.captures(ln).map(|c| c[1].trim().to_string()))
            .collect();
        let use_when = meta
            .get("use_when")
            .cloned()
            .or_else(|| {
                SKILL_WHEN_LINE_RE
                    .captures(body)
                    .map(|c| c[1].trim().to_string())
            })
            .unwrap_or_default();
        let stem = page
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let raw_title = meta.get("title").cloned().unwrap_or(stem);
        let name = raw_title
            .strip_prefix("技能｜")
            .or_else(|| raw_title.strip_prefix("Skill: "))
            .unwrap_or(&raw_title)
            .to_string();
        let fname = page
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let id = meta.get("skill_id").cloned().unwrap_or_else(|| {
            let mut h = Sha1::new();
            h.update(fname.as_bytes());
            format!("S{}", &hex::encode(h.finalize())[..4])
        });
        let cards: Vec<String> = meta
            .get("cards")
            .map(|s| {
                s.split(|c: char| matches!(c, ';' | '；' | ',' | '，') || c.is_whitespace())
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let lang = if name.chars().any(is_cjk) || use_when.chars().any(is_cjk) {
            "zh"
        } else {
            "en"
        };
        out.push(SkillDoc {
            id,
            rel: rel_from_vault(vault, &page),
            path: page,
            name,
            use_when,
            steps,
            cards,
            status,
            drafted: meta
                .get("drafted")
                .or_else(|| meta.get("date"))
                .cloned()
                .unwrap_or_default(),
            promoted: meta.get("promoted").cloned().unwrap_or_default(),
            lang,
        });
    }
    out
}

fn rank_skills(mut skills: Vec<SkillDoc>, used: &BTreeMap<String, CardUseStats>) -> Vec<SkillDoc> {
    let key_of = |s: &SkillDoc| {
        let u = used.get(&s.id);
        let adopted = u.map_or(0, |x| x.adopted);
        let offered = u.map_or(0, |x| x.offered);
        let sunk = s.status == "draft" && adopted == 0 && offered >= SINK_OFFERED;
        let when_d = if !s.promoted.is_empty() {
            s.promoted.clone()
        } else {
            s.drafted.clone()
        };
        (
            s.status == "active",
            !sunk,
            adopted,
            when_d,
            s.rel.clone(),
        )
    };
    skills.sort_by(|a, b| key_of(b).cmp(&key_of(a)));
    skills
}

pub fn skills_listing(vault: &Path) -> Vec<(String, String, String, String)> {
    if !skills_on() {
        return Vec::new();
    }
    let used = load_card_usage(vault);
    let ordered = rank_skills(load_skills(vault, false), &used);
    let active: Vec<&SkillDoc> = ordered
        .iter()
        .filter(|s| s.status == "active")
        .take(LIST_ACTIVE_SKILLS)
        .collect();
    let drafts: Vec<&SkillDoc> = ordered
        .iter()
        .filter(|s| s.status == "draft")
        .take(LIST_DRAFT_SKILLS)
        .collect();
    active
        .into_iter()
        .chain(drafts)
        .map(|s| {
            (
                s.id.clone(),
                s.name.clone(),
                s.status.clone(),
                s.use_when.clone(),
            )
        })
        .collect()
}

pub(crate) fn skills_digest_text(vault: &Path, max_chars: usize) -> String {
    if !skills_on() {
        return String::new();
    }
    let all = load_skills(vault, false);
    if all.is_empty() {
        return String::new();
    }
    let used = load_card_usage(vault);
    let en_cnt = all.iter().filter(|s| s.lang == "en").count();
    let lang = if en_cnt * 2 > all.len() { "en" } else { "zh" };
    let ordered = rank_skills(all, &used);
    let mut active: Vec<SkillDoc> = ordered
        .iter()
        .filter(|s| s.status == "active")
        .take(LIST_ACTIVE_SKILLS)
        .cloned()
        .collect();
    let mut drafts: Vec<SkillDoc> = ordered
        .iter()
        .filter(|s| s.status == "draft")
        .take(LIST_DRAFT_SKILLS)
        .cloned()
        .collect();
    let folder = skills_rel(vault);

    let fmt_line = |s: &SkillDoc| -> String {
        let w = s
            .use_when
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(&['。', '.'][..])
            .to_string();
        if lang == "zh" {
            format!("- {}：{w}〔{}〕", s.name, s.id)
        } else {
            format!("- {}: {w} [{}]", s.name, s.id)
        }
    };

    let render = |act: &[SkillDoc], drf: &[SkillDoc]| -> String {
        if act.is_empty() && drf.is_empty() {
            return String::new();
        }
        let mut out = vec![if lang == "zh" {
            format!("Lmemory 技能：从你攒下的经验里长出来的做法，不是这个项目的事实。每行是「名字：什么时候用〔编号〕」，全文在「{folder}」。")
        } else {
            format!("Lmemory skills: procedures grown from lessons collected on other tasks; not facts about this project. Each line is \"name: when to use it [id]\"; the full text is in \"{folder}\".")
        }];
        for s in act {
            out.push(fmt_line(s));
        }
        if !drf.is_empty() {
            out.push(if lang == "zh" {
                "技能草稿（还没转正，只是建议，可能不对）：".to_string()
            } else {
                "Skill drafts (not yet confirmed; suggestions only, may be wrong):".to_string()
            });
            for s in drf {
                out.push(fmt_line(s));
            }
        }
        out.push(if lang == "zh" {
            "用法：只有当用户这次要做的事正好是某一行说的处境时，才用工具 lmemory_skill（参数 id）取它的全文（没有这个工具就读上面文件夹里的那一页），照着步骤做，并在回复里说一句「按技能〈名字〉来〔编号〕」；处境不符就一个字都不要提，也不要说没有。".to_string()
        } else {
            "How to use: only when what the user is doing now is exactly the situation one line describes, fetch its full text with the tool lmemory_skill (argument id; without that tool, read that page in the folder above), follow its steps, and say once in your reply \"Following the skill <name> [id]\". If none fits, say nothing about them at all, and do not say that there are none.".to_string()
        });
        redact(&out.join("\n"))
    };

    let mut got = render(&active, &drafts);
    while max_chars > 0 && got.chars().count() > max_chars && (!drafts.is_empty() || !active.is_empty())
    {
        if !drafts.is_empty() {
            drafts.pop();
        } else {
            active.pop();
        }
        got = render(&active, &drafts);
    }
    got
}

pub fn show_skill(vault: &Path, id: &str, record_fetch: bool) -> Result<String, String> {
    let clean_id = id
        .trim()
        .trim_matches(&['〔', '〕', '[', ']', '（', '）', '(', ')'][..])
        .trim();
    let all = load_skills(vault, true);
    let Some(sk) = all.iter().find(|s| s.id.eq_ignore_ascii_case(clean_id)) else {
        let known_ids: Vec<String> = skills_listing(vault).into_iter().map(|x| x.0).collect();
        let known_s = if known_ids.is_empty() {
            "none".to_string()
        } else {
            known_ids.join(", ")
        };
        return Err(format!("no skill {clean_id:?}; the skills are: {known_s}"));
    };
    let raw = fs::read_to_string(&sk.path).map_err(|e| e.to_string())?;
    let (_, body) = split_frontmatter(&raw);
    let note = match sk.status.as_str() {
        "draft" => {
            if sk.lang == "zh" {
                "（这是草稿：还没转正，按步骤做之前想一想是否真的适用。）"
            } else {
                "(This is a draft, not yet confirmed: check that it really applies before following it.)"
            }
        }
        "active" => "",
        _ => {
            if sk.lang == "zh" {
                "（已撤回，不要再用。）"
            } else {
                "(Withdrawn: do not use it.)"
            }
        }
    };
    if record_fetch {
        let _lock = acquire_vault_lock(vault).ok();
        record_card_event(vault, &sk.id, "fetched", "MCP", "lmemory_skill");
    }
    let prefix = if note.is_empty() {
        String::new()
    } else {
        format!("{note}\n\n")
    };
    Ok(redact(&format!(
        "{prefix}{}\n\n(skill_id: {}, status: {})",
        body.trim(),
        sk.id,
        sk.status
    )))
}

fn skill_lifecycle_step(vault: &Path) -> (Vec<Value>, Vec<Value>) {
    let today = effective_today();
    let today_s = today.format("%Y-%m-%d").to_string();
    let used = load_card_usage(vault);
    let live_cards: HashSet<String> = load_experience_cards(vault)
        .into_iter()
        .map(|c| c.id)
        .collect();
    let mut promoted = Vec::new();
    let mut withdrawn = Vec::new();

    for s in load_skills(vault, false) {
        if s.status != "draft" {
            continue;
        }
        let u = used.get(&s.id);
        let adopted = u.map_or(0, |x| x.adopted);
        let offered = u.map_or(0, |x| x.offered);
        let age = NaiveDate::parse_from_str(
            &s.drafted.chars().take(10).collect::<String>(),
            "%Y-%m-%d",
        )
        .map(|d| (today - d).num_days())
        .unwrap_or(0);

        if adopted >= PROMOTE_ADOPTED {
            if let Ok(raw) = fs::read_to_string(&s.path) {
                let updated = set_frontmatter_fields(
                    &raw,
                    &[
                        ("status", "active".to_string()),
                        ("promoted", today_s.clone()),
                    ],
                );
                let _ = atomic_write(&s.path, updated.as_bytes());
                let rid_ov = format!("{}-promote-{}", Local::now().format("%Y%m%dT%H%M%S"), s.id);
                let link = canon_wikilink(vault, &s.path);
                let (_, _) = record_ledger_and_commit(
                    vault,
                    &format!("技能转正：「{}」", s.name),
                    &[format!(
                        "- 技能转正〔{}〕{link}：被采纳 {adopted} 次（门槛 {PROMOTE_ADOPTED}），提出 {offered} 次，起草 {age} 天。",
                        s.id
                    )],
                    std::slice::from_ref(&s.rel),
                    None,
                    Some(&rid_ov),
                );
                promoted.push(json!({
                    "id": s.id,
                    "name": s.name,
                    "adopted": adopted,
                    "offered": offered,
                    "days": age,
                }));
            }
            continue;
        }

        let why = if !s.cards.iter().any(|c| live_cards.contains(c)) {
            "依据的经验卡都已撤下或删掉".to_string()
        } else if adopted == 0 && offered >= WITHDRAW_OFFERED {
            format!("提出 {offered} 次，一次没被采纳（门槛 {WITHDRAW_OFFERED}）")
        } else if adopted == 0 && age >= WITHDRAW_DAYS {
            format!("起草 {age} 天，一次没被采纳（门槛 {WITHDRAW_DAYS} 天）")
        } else {
            String::new()
        };
        if !why.is_empty() {
            if let Ok(raw) = fs::read_to_string(&s.path) {
                let updated = set_frontmatter_fields(
                    &raw,
                    &[
                        ("status", "retired".to_string()),
                        ("retired", today_s.clone()),
                    ],
                );
                let _ = atomic_write(&s.path, updated.as_bytes());
                let rid_ov = format!("{}-withdraw-{}", Local::now().format("%Y%m%dT%H%M%S"), s.id);
                let link = canon_wikilink(vault, &s.path);
                let (_, _) = record_ledger_and_commit(
                    vault,
                    &format!("技能草稿撤回：「{}」（{why}）", s.name),
                    &[format!(
                        "- 技能草稿撤回〔{}〕{link}：{why}。页面留着，`status: retired`。",
                        s.id
                    )],
                    std::slice::from_ref(&s.rel),
                    None,
                    Some(&rid_ov),
                );
                withdrawn.push(json!({
                    "id": s.id,
                    "name": s.name,
                    "why": why,
                    "adopted": adopted,
                    "offered": offered,
                    "days": age,
                }));
            }
        }
    }
    (promoted, withdrawn)
}

fn skills_state_file() -> PathBuf {
    state_dir().join("skills-draft.json")
}

fn skills_pool_sig(vault: &Path, pool: &[ExpCard], singles: &[ExpCard]) -> String {
    let canon_v = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let mut pids: Vec<&str> = pool.iter().map(|c| c.id.as_str()).collect();
    pids.sort();
    let mut sids: Vec<&str> = singles.iter().map(|c| c.id.as_str()).collect();
    sids.sort();
    let raw = json!([canon_v.display().to_string(), pids, sids]).to_string();
    let mut h = Sha1::new();
    h.update(raw.as_bytes());
    hex::encode(h.finalize())
}

pub(crate) fn run_skills_nightly(
    vault: &Path,
    dry_run: bool,
    force: bool,
    cli_opt: Option<&str>,
    model_opt: Option<&str>,
) -> Value {
    if !skills_on() {
        return json!({"skills": "off"});
    }
    let (promoted, withdrawn) = if dry_run {
        (Vec::new(), Vec::new())
    } else {
        skill_lifecycle_step(vault)
    };

    let cards = load_experience_cards(vault);
    let used = load_card_usage(vault);
    let existing_skills = load_skills(vault, false);
    let covered: HashSet<String> = existing_skills
        .iter()
        .flat_map(|s| s.cards.iter().cloned())
        .collect();
    let pool: Vec<ExpCard> = cards
        .iter()
        .filter(|c| !covered.contains(&c.id))
        .cloned()
        .collect();
    let singles: Vec<ExpCard> = pool
        .iter()
        .filter(|c| {
            let u = used.get(&c.id);
            u.map_or(0, |x| x.adopted + x.again) >= DRAFT_EVIDENCE
        })
        .cloned()
        .collect();

    if singles.is_empty() && pool.len() < GROUP_MIN {
        return json!({
            "skills": if dry_run { "dry-run" } else { "done" },
            "drafting": "nothing to draft",
            "drafted": [],
            "calls": 0,
            "promoted": promoted,
            "withdrawn": withdrawn,
        });
    }

    let sig = skills_pool_sig(vault, &pool, &singles);
    let canon_key = fs::canonicalize(vault)
        .unwrap_or_else(|_| vault.to_path_buf())
        .to_string_lossy()
        .to_string();
    let seen_map: BTreeMap<String, String> = fs::read_to_string(skills_state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !force && seen_map.get(&canon_key).map(String::as_str) == Some(sig.as_str()) {
        return json!({
            "skills": if dry_run { "dry-run" } else { "done" },
            "drafting": "unchanged since the last attempt",
            "drafted": [],
            "calls": 0,
            "promoted": promoted,
            "withdrawn": withdrawn,
        });
    }

    let en_cnt = pool.iter().filter(|c| !c.lesson.chars().any(is_cjk)).count();
    let lang = if en_cnt * 2 > pool.len() { "en" } else { "zh" };
    let singles_str = if singles.is_empty() {
        if lang == "zh" {
            "（无）".to_string()
        } else {
            "(none)".to_string()
        }
    } else {
        singles
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>()
            .join(if lang == "zh" { "、" } else { ", " })
    };
    let cards_block: String = pool
        .iter()
        .take(40)
        .map(|c| {
            let u = used.get(&c.id);
            let ad = u.map_or(0, |x| x.adopted);
            let ag = u.map_or(0, |x| x.again);
            if lang == "zh" {
                format!(
                    "〔{}〕处境：{}；做法：{}；结果：{}；通用说法：{}；被采纳 {ad} 次、又遇到 {ag} 次",
                    c.id, c.situation, c.action, c.result, c.lesson
                )
            } else {
                format!(
                    "[{}] situation: {}; action: {}; result: {}; lesson: {}; adopted {ad}, seen again {ag}",
                    c.id, c.situation, c.action, c.result, c.lesson
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let existing_block = if existing_skills.is_empty() {
        if lang == "zh" {
            "（无）".to_string()
        } else {
            "(none)".to_string()
        }
    } else {
        existing_skills
            .iter()
            .map(|s| format!("〔{}〕{}：{}", s.id, s.name, s.use_when))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let prompt: String = redact(&format!(
        "把值得长成「技能」的经验起草出来。只有两种情况可以起草：(1) 被反复证实的卡单独起草；(2) 两张或更多卡是同一类处境与同一类做法。输出 JSON 数组 [{{\"cards\": [\"...\"], \"name\": \"...\", \"use_when\": \"...\", \"steps\": [\"...\"]}}]，没有就回 []。不出现具体题材名，数字必须原样出现在卡里。\n\n被反复证实的卡：{singles_str}\n\n经验卡：\n{cards_block}\n\n已有技能：\n{existing_block}\n"
    ))
    .chars()
    .take(SKILL_PROMPT_MAX)
    .collect();

    if dry_run {
        return json!({
            "skills": "dry-run",
            "drafting": "dry-run",
            "chars": prompt.chars().count(),
            "batches": 1,
            "writes": [format!("{}/…", skills_rel(vault))],
            "drafted": [],
            "calls": 0,
        });
    }

    let (_, lane_name) = crate::llm::has_model_lane(Some(vault));
    let reply = match crate::llm::complete(Some(vault), &prompt, "skills", cli_opt, model_opt) {
        Ok(r) => r,
        Err(e) => {
            let state = if e.starts_with("skipped:") {
                "skipped"
            } else if e.starts_with("deferred:") {
                "deferred"
            } else {
                "failed"
            };
            return json!({
                "skills": "done",
                "drafting": state,
                "why": e.chars().take(160).collect::<String>(),
                "drafted": [],
                "calls": if state == "failed" { 1 } else { 0 },
                "promoted": promoted,
                "withdrawn": withdrawn,
            });
        }
    };

    let arr_slice = if let (Some(s), Some(e)) = (reply.find('['), reply.rfind(']')) {
        if s <= e {
            &reply[s..=e]
        } else {
            "[]"
        }
    } else {
        "[]"
    };
    let raw_items: Vec<Value> = serde_json::from_str(arr_slice).unwrap_or_default();
    let by_id: HashMap<String, &ExpCard> = pool.iter().map(|c| (c.id.clone(), c)).collect();
    let single_set: HashSet<String> = singles.iter().map(|c| c.id.clone()).collect();
    let mut taken = covered;
    let mut all_ids: HashSet<String> = load_skills(vault, true)
        .into_iter()
        .map(|s| s.id)
        .chain(cards.iter().map(|c| c.id.clone()))
        .collect();

    let mut drafted = Vec::new();
    let mut dropped = Vec::new();
    let day_s = effective_today().format("%Y-%m-%d").to_string();

    for item in raw_items {
        if drafted.len() >= MAX_SKILL_DRAFTS {
            dropped.push("over the night's cap".to_string());
            continue;
        }
        let Some(obj) = item.as_object() else {
            dropped.push("not an object".to_string());
            continue;
        };
        let cids: Vec<String> = obj
            .get("cards")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.trim().trim_matches(&['〔', '〕', '[', ']'][..]).to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if cids.is_empty() || cids.iter().any(|c| !by_id.contains_key(c) || taken.contains(c)) {
            dropped.push("invalid or covered cards".to_string());
            continue;
        }
        if cids.len() < GROUP_MIN && !single_set.contains(&cids[0]) {
            dropped.push("insufficient single-card evidence".to_string());
            continue;
        }
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_matches(&['「', '」', '"'][..])
            .to_string();
        let use_when = obj
            .get("use_when")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let steps: Vec<String> = obj
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| !s.is_empty())
                    .take(7)
                    .collect()
            })
            .unwrap_or_default();
        if name.is_empty() || use_when.is_empty() || steps.is_empty() {
            dropped.push("missing fields".to_string());
            continue;
        }
        let combined = format!("{name} {use_when} {}", steps.join(" "));
        if secret_like_text(&combined) {
            dropped.push("key-shaped text".to_string());
            continue;
        }
        let src_text: String = cids
            .iter()
            .filter_map(|id| by_id.get(id))
            .map(|c| format!("{} {} {} {}", c.situation, c.action, c.result, c.lesson))
            .collect::<Vec<_>>()
            .join("\n");
        if !unsupported_figures_in_text(&combined, &src_text).is_empty() {
            dropped.push("unsupported numbers".to_string());
            continue;
        }
        let step_toks: HashSet<String> = tokens(&steps.join(" "))
            .into_iter()
            .filter(|t| !EN_STOP.contains(t.as_str()) && !ZH_QUERY_STOP.contains(t.as_str()))
            .collect();
        let src_toks: HashSet<String> = tokens(&src_text).into_iter().collect();
        if step_toks.intersection(&src_toks).count() < 2 {
            dropped.push("steps share no words with cards".to_string());
            continue;
        }

        // Generate skill ID & write skill draft
        let mut sorted_cids = cids.clone();
        sorted_cids.sort();
        let mut h = Sha1::new();
        h.update(format!("{name}|{}", sorted_cids.join(",")).as_bytes());
        let hex_h = hex::encode(h.finalize());
        let mut sid = format!("S{}", &hex_h[..6]);
        for off in (0..36).step_by(4) {
            let cand = format!("S{}", &hex_h[off..off + 4]);
            if !all_ids.contains(&cand) {
                sid = cand;
                break;
            }
        }
        all_ids.insert(sid.clone());
        for c in &cids {
            taken.insert(c.clone());
        }

        let zh = name.chars().any(is_cjk) || use_when.chars().any(is_cjk);
        let safe_n: String = UNSAFE_SLUG_RE
            .replace_all(&name, "")
            .trim()
            .chars()
            .take(50)
            .collect();
        let safe_n = if safe_n.is_empty() { &sid } else { &safe_n };
        let fname = if safe_n.chars().any(is_cjk) {
            format!("技能｜{safe_n}.md")
        } else {
            format!("Skill - {safe_n}.md")
        };
        let folder = vault.join(skills_rel(vault));
        let _ = fs::create_dir_all(&folder);
        let mut dst = folder.join(&fname);
        if dst.exists() {
            let stem = dst
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| safe_n.to_string());
            dst = dst.with_file_name(format!("{stem}-{sid}.md"));
        }
        let full_title = if zh {
            format!("技能｜{name}")
        } else {
            format!("Skill: {name}")
        };
        let steps_md = steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {s}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let mut src_lines = Vec::new();
        let mut ev_map = serde_json::Map::new();
        for cid in &cids {
            if let Some(card) = by_id.get(cid) {
                let u = used.get(cid);
                let ad = u.map_or(0, |x| x.adopted);
                let ag = u.map_or(0, |x| x.again);
                ev_map.insert(cid.clone(), json!({"adopted": ad, "again": ag}));
                let clink = format!(
                    "[[{}]]",
                    zones::canon(vault, &card.rel)
                        .strip_suffix(".md")
                        .unwrap_or(&card.rel)
                );
                if zh {
                    src_lines.push(format!("- 经验卡〔{cid}〕{clink}：采纳 {ad} 次、又遇到 {ag} 次"));
                } else {
                    src_lines.push(format!("- Card [{cid}] {clink}: adopted {ad}, seen again {ag}"));
                }
            }
        }
        let page_txt = if zh {
            format!(
                "---\ntitle: \"{}\"\ntype: lmemory-skill\nstatus: draft\nskill_id: {sid}\nuse_when: \"{}\"\ncards: {}\ndrafted: {day_s}\nsource: lmemory-skills\n---\n\n# {full_title}\n\n**什么时候用**：{use_when}\n\n## 做法\n\n{steps_md}\n\n## 出处\n\n{}\n- {day_s} 夜间流程起草（{lane_name}）；被采纳满 {PROMOTE_ADOPTED} 次自动转正。\n",
                full_title.replace('"', "'"),
                use_when.replace('"', "'"),
                cids.join("; "),
                src_lines.join("\n")
            )
        } else {
            format!(
                "---\ntitle: \"{}\"\ntype: lmemory-skill\nstatus: draft\nskill_id: {sid}\nuse_when: \"{}\"\ncards: {}\ndrafted: {day_s}\nsource: lmemory-skills\n---\n\n# {full_title}\n\n**When to use**: {use_when}\n\n## Steps\n\n{steps_md}\n\n## Sources\n\n{}\n- Drafted by the nightly run on {day_s} ({lane_name}).\n",
                full_title.replace('"', "'"),
                use_when.replace('"', "'"),
                cids.join("; "),
                src_lines.join("\n")
            )
        };
        let _ = atomic_write(&dst, redact(&page_txt).as_bytes());
        let rel = rel_from_vault(vault, &dst);
        let rid_ov = format!("{}-draft-{sid}", Local::now().format("%Y%m%dT%H%M%S"));
        let link = canon_wikilink(vault, &dst);
        let (_, _) = record_ledger_and_commit(
            vault,
            &format!("技能草稿：「{name}」"),
            &[format!(
                "- 技能草稿〔{sid}〕{link}：被采纳满 {PROMOTE_ADOPTED} 次自动转正。"
            )],
            std::slice::from_ref(&rel),
            None,
            Some(&rid_ov),
        );
        drafted.push(json!({
            "id": sid,
            "name": name,
            "rel": rel,
            "cards": cids,
            "evidence": Value::Object(ev_map),
        }));
    }

    let mut new_seen = seen_map;
    new_seen.insert(canon_key, sig);
    if let Ok(s) = serde_json::to_string(&new_seen) {
        let _ = atomic_write(&skills_state_file(), s.as_bytes());
    }

    json!({
        "skills": "done",
        "drafting": "ran",
        "drafted": drafted,
        "dropped": dropped,
        "calls": 1,
        "chars": prompt.chars().count(),
        "promoted": promoted,
        "withdrawn": withdrawn,
    })
}

pub(crate) fn skill_report_lines(row: &Value) -> Vec<String> {
    let Some(sk_state) = row.get("skills").and_then(|v| v.as_str()) else {
        return Vec::new();
    };
    if matches!(sk_state, "off" | "dry-run") {
        return Vec::new();
    }
    let mut out = vec![
        format!(
            "技能（经验长成的做法；草稿只作为建议出现，被采纳满 {PROMOTE_ADOPTED} 次自动转正，{WITHDRAW_DAYS} 天或提出 {WITHDRAW_OFFERED} 次没人采纳自动撤回）："
        ),
        String::new(),
    ];
    let drafting = row.get("drafting").and_then(|v| v.as_str()).unwrap_or("");
    if drafting.starts_with("skipped") {
        out.push("- 起草：跳过，没有可用的模型通道；转正和撤回照常（不用模型）。".to_string());
    } else if drafting == "deferred" {
        out.push("- 起草：CLI 日额度已用完或熔断，本次延期；转正和撤回照常。".to_string());
    } else if drafting == "failed" {
        let why = row.get("why").and_then(|v| v.as_str()).unwrap_or("");
        out.push(format!("- 起草：模型调用失败（{why}），下一晚再试。"));
    } else if drafting == "ran"
        && row
            .get("drafted")
            .and_then(|v| v.as_array())
            .map_or(true, Vec::is_empty)
    {
        out.push("- 起草：问过模型，没有值得起草的。".to_string());
    } else if matches!(drafting, "nothing to draft" | "unchanged since the last attempt") {
        out.push(format!(
            "- 起草：{}。",
            if drafting == "nothing to draft" {
                "没有能长成技能的经验"
            } else {
                "经验卡和上次问模型时一样，没再调用"
            }
        ));
    }
    if let Some(arr) = row.get("drafted").and_then(|v| v.as_array()) {
        for d in arr {
            let sid = d.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let rel = d
                .get("rel")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim_end_matches(".md");
            out.push(format!("- 新起草〔{sid}〕[[{rel}]]"));
        }
    }
    if let Some(arr) = row.get("promoted").and_then(|v| v.as_array()) {
        for p in arr {
            let sid = p.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let nm = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let ad = p.get("adopted").and_then(|v| v.as_u64()).unwrap_or(0);
            out.push(format!("- 转正〔{sid}〕「{nm}」：被采纳 {ad} 次"));
        }
    }
    if let Some(arr) = row.get("withdrawn").and_then(|v| v.as_array()) {
        for w in arr {
            let sid = w.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let nm = w.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let why = w.get("why").and_then(|v| v.as_str()).unwrap_or("");
            out.push(format!("- 撤回〔{sid}〕「{nm}」：{why}"));
        }
    }
    if out.len() == 2 {
        return Vec::new();
    }
    out.push(String::new());
    out.push("每一条是单独一个 git 提交，`lmemory skills undo <run>` 撤销。".to_string());
    out.push(String::new());
    out
}

fn export_skills_to_dir(
    vault: &Path,
    fmt: &str,
    dest: &Path,
    include_drafts: bool,
) -> Result<Value, String> {
    if !matches!(fmt, "agent-skills" | "cursor-rule") {
        return Err(format!("unknown format {fmt:?}: agent-skills or cursor-rule"));
    }
    let want: Vec<SkillDoc> = load_skills(vault, false)
        .into_iter()
        .filter(|s| s.status == "active" || (include_drafts && s.status == "draft"))
        .collect();
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let man_path = dest.join(".lmemory-skills-export.json");
    let before: Vec<String> = fs::read_to_string(&man_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("files").and_then(|a| a.as_array()).cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    let mut written = Vec::new();
    for s in want {
        let Ok(raw) = fs::read_to_string(&s.path) else {
            continue;
        };
        let (_, body) = split_frontmatter(&raw);
        let mut desc = s
            .use_when
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('"', "'");
        desc.push_str(&if s.lang == "zh" {
            format!(
                "（Lmemory 技能 {}{}）",
                s.id,
                if s.status == "draft" { "，草稿" } else { "" }
            )
        } else {
            format!(
                " (Lmemory skill {}{})",
                s.id,
                if s.status == "draft" { ", draft" } else { "" }
            )
        });
        let ascii_slug: String = s
            .name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .take(40)
            .collect();
        let slug = if !ascii_slug.is_empty() && !s.name.chars().any(is_cjk) {
            format!("lmemory-{ascii_slug}")
        } else {
            format!("lmemory-skill-{}", s.id.to_lowercase())
        };
        let (rel, text) = if fmt == "agent-skills" {
            (
                format!("{slug}/SKILL.md"),
                format!("---\nname: {slug}\ndescription: \"{desc}\"\n---\n\n{}\n", body.trim()),
            )
        } else {
            (
                format!("{slug}.mdc"),
                format!(
                    "---\ndescription: \"{desc}\"\nalwaysApply: false\n---\n\n{}\n",
                    body.trim()
                ),
            )
        };
        let out_p = dest.join(&rel);
        atomic_write(&out_p, redact(&text).as_bytes()).map_err(|e| e.to_string())?;
        written.push(rel);
    }

    let mut removed = Vec::new();
    for old_rel in before {
        if !written.contains(&old_rel) {
            let p = dest.join(&old_rel);
            if p.is_file() {
                let _ = fs::remove_file(&p);
                if old_rel.ends_with("/SKILL.md") {
                    if let Some(par) = p.parent() {
                        let _ = fs::remove_dir(par);
                    }
                }
                removed.push(old_rel);
            }
        }
    }

    let manifest = json!({
        "by": "lmemory skills export",
        "format": fmt,
        "files": written,
    });
    let _ = atomic_write(
        &man_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).unwrap_or_default()
        )
        .as_bytes(),
    );

    Ok(json!({
        "export": "done",
        "format": fmt,
        "dest": dest.display().to_string(),
        "written": written,
        "removed": removed,
    }))
}

pub fn cli_skills(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut sub = "nightly".to_string();
    let mut target_arg = String::new();
    let mut cli_ov: Option<String> = None;
    let mut model_ov: Option<String> = None;
    let mut dry_run = false;
    let mut force = false;
    let mut app_opt = String::new();
    let mut fmt_opt = String::new();
    let mut dest_opt = String::new();
    let mut drafts_flag = false;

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
            "--force" => {
                force = true;
                i += 1;
            }
            "--app" if i + 1 < args.len() => {
                app_opt = args[i + 1].clone();
                i += 2;
            }
            "--format" if i + 1 < args.len() => {
                fmt_opt = args[i + 1].clone();
                i += 2;
            }
            "--dest" if i + 1 < args.len() => {
                dest_opt = args[i + 1].clone();
                i += 2;
            }
            "--drafts" => {
                drafts_flag = true;
                i += 1;
            }
            "nightly" | "list" | "show" | "export" | "undo" if target_arg.is_empty() => {
                sub = args[i].clone();
                i += 1;
            }
            other => {
                if target_arg.is_empty() {
                    target_arg = other.to_string();
                }
                i += 1;
            }
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };

    match sub.as_str() {
        "list" => {
            let txt = skills_digest_text(&v, 0);
            if txt.is_empty() {
                println!("(no skills)");
            } else {
                println!("{txt}");
            }
            0
        }
        "show" => {
            if target_arg.is_empty() {
                eprintln!("usage: lmemory skills show <id>");
                return 2;
            }
            match show_skill(&v, &target_arg, false) {
                Ok(txt) => {
                    println!("{txt}");
                    0
                }
                Err(_) => {
                    println!("no skill {target_arg}");
                    1
                }
            }
        }
        "export" => {
            if dest_opt.is_empty() && app_opt.is_empty() {
                eprintln!("export: pass --app <claude|codex|cursor> or --dest <DIR>");
                return 2;
            }
            let (default_fmt, default_dest) = match app_opt.as_str() {
                "claude" => ("agent-skills", "~/.claude/skills"),
                "codex" => ("agent-skills", "~/.codex/skills"),
                "cursor" => ("cursor-rule", ".cursor/rules"),
                "" => ("agent-skills", ""),
                other => {
                    eprintln!("unknown --app {other}: expected claude, codex, or cursor");
                    return 2;
                }
            };
            let fmt = if fmt_opt.is_empty() {
                default_fmt
            } else {
                fmt_opt.as_str()
            };
            let dst = expand_tilde(if dest_opt.is_empty() {
                default_dest
            } else {
                dest_opt.as_str()
            });
            match export_skills_to_dir(&v, fmt, &dst, drafts_flag) {
                Ok(js) => {
                    println!("{js}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            }
        }
        "undo" => {
            if target_arg.is_empty() {
                eprintln!("usage: lmemory skills undo <run>");
                return 2;
            }
            match undo_run(&v, &target_arg) {
                Ok(js) => {
                    println!("{js}");
                    0
                }
                Err(reason) => {
                    println!("{}", json!({"undo": "failed", "reason": reason}));
                    1
                }
            }
        }
        _ => {
            let row = run_skills_nightly(
                &v,
                dry_run,
                force,
                cli_ov.as_deref(),
                model_ov.as_deref(),
            );
            println!("{row}");
            0
        }
    }
}

// ============================================================================
// 5. Team & Users & Journal (`team.py`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct UserEntry {
    pub name: String,
    pub token_sha256: String,
    pub role: String,
    pub banks: Vec<String>,
}

pub fn load_users_file(path: &Path) -> Result<Vec<UserEntry>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("cannot read the users file {}: {e}", path.display()))?;
    let mut entries = Vec::new();
    let mut seen_names = HashSet::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts: Vec<&str> = line.split('|').map(str::trim).collect();
        while parts.len() < 4 {
            parts.push("");
        }
        let name = parts[0];
        let digest = parts[1];
        let role = if parts[2].is_empty() {
            "write"
        } else {
            parts[2]
        };
        let banks_raw = if parts[3].is_empty() { "*" } else { parts[3] };
        if !USER_NAME_RE.is_match(name)
            || !SHA256_DIGEST_RE.is_match(digest)
            || !matches!(role, "write" | "read")
            || seen_names.contains(name)
        {
            continue;
        }
        seen_names.insert(name.to_string());
        let mut banks: Vec<String> = banks_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        if banks.is_empty() {
            banks.push("*".to_string());
        }
        entries.push(UserEntry {
            name: name.to_string(),
            token_sha256: digest.strip_prefix("sha256:").unwrap_or(digest).to_string(),
            role: role.to_string(),
            banks,
        });
    }
    Ok(entries)
}

fn constant_time_eq_hex(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn match_user_token<'a>(users: &'a [UserEntry], token: &str) -> Option<&'a UserEntry> {
    let got_hex = sha256_hex(token.trim().as_bytes());
    let mut matched: Option<&'a UserEntry> = None;
    for u in users {
        let target = u
            .token_sha256
            .strip_prefix("sha256:")
            .unwrap_or(&u.token_sha256);
        if constant_time_eq_hex(&got_hex, target) {
            matched = Some(u);
        }
    }
    matched
}

pub fn user_opens_bank(u: &UserEntry, bank: &str) -> bool {
    u.banks.iter().any(|b| b == "*" || b == bank)
}

fn last_journal_row(vault: &Path) -> Option<Value> {
    let p = zones::path(vault, JOURNAL_REL);
    let mut f = File::open(p).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    let start = size.saturating_sub(65_536);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let tail = String::from_utf8_lossy(&buf);
    for line in tail.lines().rev() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            return Some(v);
        }
    }
    None
}

pub fn team_record(
    vault: &Path,
    who: &str,
    via: &str,
    auth: &str,
    tool: &str,
    run: &str,
    pages: &[String],
    text: &str,
) {
    let p = zones::path(vault, JOURNAL_REL);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let clean_text: String = redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();

    // If `note_now` already logged the same note with `run` & `pages`, enrich `auth` in-place rather than duplicating
    if run.is_empty() && pages.is_empty() && tool == "lmemory_note" {
        if let Ok(existing_raw) = fs::read_to_string(&p) {
            let mut jlines: Vec<String> = existing_raw.lines().map(String::from).collect();
            if let Some(last_line) = jlines.last_mut() {
                if let Ok(mut last_val) = serde_json::from_str::<Value>(last_line) {
                    let same_note = last_val.get("tool").and_then(|x| x.as_str())
                        == Some("lmemory_note")
                        && last_val.get("who").and_then(|x| x.as_str()) == Some(who)
                        && last_val.get("text").and_then(|x| x.as_str()) == Some(clean_text.as_str())
                        && last_val
                            .get("run")
                            .and_then(|x| x.as_str())
                            .map_or(false, |r| !r.is_empty());
                    if same_note {
                        last_val["auth"] = Value::String(auth.to_string());
                        *last_line = last_val.to_string();
                        let _ = atomic_write(&p, format!("{}\n", jlines.join("\n")).as_bytes());
                        return;
                    }
                }
            }
        }
    }

    let next_seq = last_journal_row(vault)
        .and_then(|v| v.get("seq").and_then(|s| s.as_u64()))
        .unwrap_or(0)
        + 1;
    let at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let row = json!({
        "seq": next_seq,
        "at": at,
        "who": who,
        "via": via,
        "auth": auth,
        "tool": tool,
        "run": run,
        "pages": pages,
        "text": clean_text,
    });
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(fh, "{row}");
    }
}

fn read_team_journal_rows(
    vault: &Path,
    page: &str,
    who: &str,
    text: &str,
    limit: usize,
) -> Vec<Value> {
    let p = zones::path(vault, JOURNAL_REL);
    let Ok(raw) = fs::read_to_string(p) else {
        return Vec::new();
    };
    let page_key = |s: &str| -> String {
        s.trim()
            .trim_start_matches('/')
            .strip_suffix(".md")
            .unwrap_or(s.trim().trim_start_matches('/'))
            .replace('\\', "/")
    };
    let want_page = page_key(page);
    let mut rows: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !want_page.is_empty() {
            let mut hit = false;
            for field in ["pages", "supersedes"] {
                if let Some(arr) = v.get(field).and_then(|x| x.as_array()) {
                    for item in arr.iter().filter_map(|x| x.as_str()) {
                        let pk = page_key(item);
                        let base = pk.rsplit('/').next().unwrap_or(&pk);
                        if pk == want_page || base == want_page {
                            hit = true;
                            break;
                        }
                    }
                }
            }
            if !hit {
                continue;
            }
        }
        if !who.is_empty() && v.get("who").and_then(|x| x.as_str()) != Some(who) {
            continue;
        }
        if !text.is_empty()
            && !v
                .get("text")
                .and_then(|x| x.as_str())
                .map_or(false, |t| t.contains(text))
        {
            continue;
        }
        rows.push(v);
    }
    rows.reverse();
    rows.truncate(limit.max(1));
    rows
}

pub fn team_changes_text(
    vault: &Path,
    page: &str,
    who: &str,
    text: &str,
    limit: usize,
) -> String {
    let rows = read_team_journal_rows(vault, page, who, text, limit);
    if rows.is_empty() {
        return "changes: none recorded".to_string();
    }
    let mut out = vec![format!("changes: {} (newest first)", rows.len())];
    for r in rows {
        let seq = r.get("seq").and_then(|x| x.as_u64()).unwrap_or(0);
        let at = r.get("at").and_then(|x| x.as_str()).unwrap_or("?");
        let w = r
            .get("who")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                format!(
                    "({})",
                    r.get("auth").and_then(|x| x.as_str()).unwrap_or("unknown")
                )
            });
        let via = r
            .get("via")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("?");
        let tool = r.get("tool").and_then(|x| x.as_str()).unwrap_or("?");
        let pages: Vec<&str> = r
            .get("pages")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let pages_s = if pages.is_empty() {
            "-".to_string()
        } else {
            pages.join(", ")
        };
        let run = r.get("run").and_then(|x| x.as_str()).unwrap_or("");
        let mut line = format!("- #{seq} {at} {w} via {via}: {tool} → {pages_s} (run {run})");
        if let Some(sup) = r.get("supersedes").and_then(|x| x.as_array()) {
            let sups: Vec<&str> = sup.iter().filter_map(|x| x.as_str()).collect();
            if !sups.is_empty() {
                line.push_str(&format!("; superseded {}", sups.join(", ")));
            }
        }
        out.push(line);
    }
    out.join("\n")
}

fn generate_random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Fallback mixing system time, pid, and SHA-256 counter if /dev/urandom is unavailable
    let seed = format!(
        "{}-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0),
        len
    );
    let mut acc = Vec::with_capacity(len);
    let mut ctr = 0u64;
    while acc.len() < len {
        let mut h = Sha256::new();
        sha2::Digest::update(&mut h, seed.as_bytes());
        sha2::Digest::update(&mut h, &ctr.to_le_bytes());
        acc.extend_from_slice(&sha2::Digest::finalize(h));
        ctr += 1;
    }
    acc.truncate(len);
    acc
}

pub fn cli_team(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: lmemory team <add-user|remove-user|changes> ...");
        return 2;
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "add-user" | "user-add" => {
            let mut users_path: Option<PathBuf> = None;
            let mut name = String::new();
            let mut role = "write".to_string();
            let mut banks = "*".to_string();
            let mut token_out: Option<PathBuf> = None;
            let mut token_from: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--users" if i + 1 < rest.len() => {
                        users_path = Some(expand_tilde(&rest[i + 1]));
                        i += 2;
                    }
                    "--role" if i + 1 < rest.len() => {
                        role = rest[i + 1].clone();
                        i += 2;
                    }
                    "--banks" if i + 1 < rest.len() => {
                        banks = rest[i + 1].clone();
                        i += 2;
                    }
                    "--token-out" if i + 1 < rest.len() => {
                        token_out = Some(expand_tilde(&rest[i + 1]));
                        i += 2;
                    }
                    "--token-from" if i + 1 < rest.len() => {
                        token_from = Some(expand_tilde(&rest[i + 1]));
                        i += 2;
                    }
                    other if !other.starts_with('-') && name.is_empty() => {
                        name = other.to_string();
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let Some(uf) = users_path else {
                eprintln!("--users FILE is required");
                return 2;
            };
            if !USER_NAME_RE.is_match(&name) {
                eprintln!("name: letters, digits and . _ @ / + -, at most 64 characters");
                return 2;
            }
            if !matches!(role.as_str(), "write" | "read") {
                eprintln!("role must be write or read");
                return 2;
            }
            if token_out.is_none() && token_from.is_none() {
                eprintln!("pass --token-out FILE or --token-from FILE");
                return 2;
            }
            if uf.exists() {
                if let Ok(raw) = fs::read_to_string(&uf) {
                    if raw
                        .lines()
                        .any(|ln| !ln.trim_start().starts_with('#') && ln.split('|').next().map(str::trim) == Some(name.as_str()))
                    {
                        eprintln!("{name} is already in {}", uf.display());
                        return 2;
                    }
                }
            }
            let token = if let Some(tf) = token_from.as_ref() {
                let Ok(t) = fs::read_to_string(tf) else {
                    eprintln!("cannot read token file {}", tf.display());
                    return 2;
                };
                let trimmed = t.trim().to_string();
                if trimmed.len() < 16 {
                    eprintln!("the token must be at least 16 characters");
                    return 2;
                }
                trimmed
            } else {
                let to = token_out.as_ref().unwrap();
                if to.exists() {
                    eprintln!("{} exists; pick another --token-out", to.display());
                    return 2;
                }
                if let Some(par) = to.parent() {
                    let _ = fs::create_dir_all(par);
                }
                let tok = hex::encode(generate_random_bytes(24));
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                match opts.open(to).and_then(|mut f| writeln!(f, "{tok}")) {
                    Ok(()) => tok,
                    Err(e) => {
                        eprintln!("{e}");
                        return 2;
                    }
                }
            };
            if let Some(par) = uf.parent() {
                let _ = fs::create_dir_all(par);
            }
            let is_new = !uf.exists();
            let digest = format!("sha256:{}", sha256_hex(token.as_bytes()));
            let eff_banks = if banks.trim().is_empty() { "*" } else { banks.trim() };
            if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&uf) {
                if is_new {
                    let _ = writeln!(
                        fh,
                        "# Lmemory team users: name|token hash|role|banks (the tokens themselves are not kept here)"
                    );
                }
                let _ = writeln!(fh, "{name}|{digest}|{role}|{eff_banks}");
            } else {
                eprintln!("failed to write {}", uf.display());
                return 2;
            }
            #[cfg(unix)]
            if is_new {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&uf, fs::Permissions::from_mode(0o600));
            }
            let suffix = if let (Some(to), None) = (&token_out, &token_from) {
                format!("; token in {}", to.display())
            } else {
                String::new()
            };
            println!("added {name} ({role}, banks {eff_banks}){suffix}");
            0
        }
        "remove-user" | "user-remove" => {
            let mut users_path: Option<PathBuf> = None;
            let mut name = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--users" if i + 1 < rest.len() => {
                        users_path = Some(expand_tilde(&rest[i + 1]));
                        i += 2;
                    }
                    other if !other.starts_with('-') && name.is_empty() => {
                        name = other.to_string();
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let Some(uf) = users_path else {
                eprintln!("--users FILE is required");
                return 2;
            };
            let Ok(raw) = fs::read_to_string(&uf) else {
                eprintln!("cannot read {}", uf.display());
                return 1;
            };
            let orig_lines: Vec<&str> = raw.lines().collect();
            let kept: Vec<&str> = orig_lines
                .iter()
                .copied()
                .filter(|ln| {
                    ln.trim_start().starts_with('#')
                        || ln.split('|').next().map(str::trim) != Some(name.as_str())
                })
                .collect();
            if kept.len() == orig_lines.len() {
                println!("{name} is not in {}", uf.display());
                return 1;
            }
            let _ = atomic_write(&uf, format!("{}\n", kept.join("\n")).as_bytes());
            println!("removed {name}");
            0
        }
        "changes" => {
            let mut vault = vault_opt.map(Path::to_path_buf);
            let mut page = String::new();
            let mut who = String::new();
            let mut text = String::new();
            let mut limit = 20usize;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--vault" if i + 1 < rest.len() => {
                        vault = Some(expand_tilde(&rest[i + 1]));
                        i += 2;
                    }
                    "--page" if i + 1 < rest.len() => {
                        page = rest[i + 1].clone();
                        i += 2;
                    }
                    "--who" if i + 1 < rest.len() => {
                        who = rest[i + 1].clone();
                        i += 2;
                    }
                    "--text" if i + 1 < rest.len() => {
                        text = rest[i + 1].clone();
                        i += 2;
                    }
                    "--limit" if i + 1 < rest.len() => {
                        limit = rest[i + 1].parse().unwrap_or(20);
                        i += 2;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let Some(v) = vault.or_else(|| vault_path(None)) else {
                eprintln!("--vault is required");
                return 2;
            };
            if as_json {
                let rows = read_team_journal_rows(&v, &page, &who, &text, limit);
                println!("{}", serde_json::to_string_pretty(&rows).unwrap_or_default());
            } else {
                println!("{}", team_changes_text(&v, &page, &who, &text, limit));
            }
            0
        }
        other => {
            eprintln!("unknown team subcommand: {other}");
            2
        }
    }
}

// ============================================================================
// 6. Standing Index & Subconscious Compilation (`compile_subconscious.py`)
// ============================================================================

const TEMPLATE_ZH_SHAS: &[&str] = &[
    "59450a0f5751cc3d087d58550072f6a203d1851af1d2840d120215348f2942ab",
    "b29d30c975741f8390b55c8ab36a898e0c2c9db918020bf31b008ccf4b0be70c",
    "1eac0a4a4d66615a2a0e889f1bb0f387900ef0f82c2adaab0eb1b59dd5bb32e7",
];

fn table_is_own(vault: &Path) -> bool {
    let (mp, exists) = canonical::map_path_for(vault);
    if !exists || !mp.is_file() {
        return false;
    }
    if env::var("LMEMORY_MAP")
        .ok()
        .map_or(false, |s| !s.trim().is_empty())
    {
        return true;
    }
    let Ok(raw) = fs::read_to_string(&mp) else {
        return false;
    };
    let norm_sha = sha256_hex(raw.replace("\r\n", "\n").trim().as_bytes());
    let sample_sha = sha256_hex(
        zones::DEFAULT_CANONICAL_PSV
            .replace("\r\n", "\n")
            .trim()
            .as_bytes(),
    );
    norm_sha != sample_sha && !TEMPLATE_ZH_SHAS.contains(&norm_sha.as_str())
}

pub(crate) fn current_live_page(vault: &Path, rel: &str, today_str: &str) -> Option<String> {
    let start = vault.join(rel);
    if !start.is_file() {
        return None;
    }
    let mut memo = HashMap::new();
    let head = follow_supersede_head(vault, start, &mut memo)?;
    let raw = fs::read_to_string(&head).ok()?;
    let (meta, _) = split_frontmatter(&raw);
    if !in_force(&meta, today_str) {
        return None;
    }
    let head_rel = rel_from_vault(vault, &head);
    let canon_r = zones::canon(vault, &head_rel);
    if is_secret_page(&canon_r, &meta) || crate::kb::is_kb_rel(vault, &head_rel) {
        return None;
    }
    Some(head_rel)
}

#[derive(Debug, Clone)]
struct TopicEntry {
    #[allow(dead_code)]
    canon_rel: String,
    real_page: String,
    name: String,
    is_rule: bool,
    when: String,
}

fn load_standing_topics(vault: &Path) -> Vec<TopicEntry> {
    if !table_is_own(vault) {
        return Vec::new();
    }
    let today_s = effective_today().format("%Y-%m-%d").to_string();
    let rows = canonical::load_rows(vault);
    let mut grouped: BTreeMap<String, (Vec<String>, bool)> = BTreeMap::new();

    for r in rows {
        let Some(live_rel) = current_live_page(vault, &r.rel, &today_s) else {
            continue;
        };
        let direct = live_rel == r.rel;
        let entry = grouped
            .entry(live_rel)
            .or_insert_with(|| (Vec::new(), false));
        let new_names: Vec<String> = r
            .aliases
            .into_iter()
            .filter(|a| !entry.0.contains(a))
            .collect();
        if direct && !entry.1 {
            let mut merged = new_names;
            merged.append(&mut entry.0);
            entry.0 = merged;
            entry.1 = true;
        } else {
            entry.0.extend(new_names);
        }
    }

    let mut out = Vec::new();
    for (rel, (names, _)) in grouped {
        let full_p = vault.join(&rel);
        let raw = fs::read_to_string(&full_p).unwrap_or_default();
        let (meta, _) = split_frontmatter(&raw);
        let canon_r = zones::canon(vault, &rel);
        let is_rule = tier_of(&canon_r, meta.get("status").map(String::as_str).unwrap_or("")) == "rule";
        let when: String = meta
            .get("date")
            .or_else(|| meta.get("valid_from"))
            .or_else(|| meta.get("verified_at"))
            .map(|s| s.chars().take(10).collect())
            .unwrap_or_default();
        let fallback_name = Path::new(&rel)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| rel.clone());
        out.push(TopicEntry {
            real_page: zones::real(vault, &canon_r),
            canon_rel: canon_r,
            name: names.into_iter().next().unwrap_or(fallback_name),
            is_rule,
            when,
        });
    }

    out.sort_by(|a, b| {
        b.is_rule
            .cmp(&a.is_rule)
            .then_with(|| b.when.cmp(&a.when))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

pub fn standing_topics_text(vault: &Path, group: &str) -> String {
    let ts = load_standing_topics(vault);
    let mut groups: BTreeMap<String, Vec<&TopicEntry>> = BTreeMap::new();
    for t in &ts {
        let g = t
            .real_page
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_else(|| ".".to_string());
        groups.entry(g).or_default().push(t);
    }
    let clean_grp = group.trim().trim_matches('/').trim();
    let mut lines = vec![format!("topics: {} in {} groups", ts.len(), groups.len())];
    if ts.is_empty() {
        return lines.join("\n");
    }

    let rows: Vec<&TopicEntry> = if !clean_grp.is_empty() {
        let Some(found) = groups.get(clean_grp) else {
            let gnames: Vec<&str> = groups.keys().map(String::as_str).collect();
            lines.push(format!(
                "no such group: {clean_grp}; groups: {}",
                gnames.join("; ")
            ));
            return lines.join("\n");
        };
        found.clone()
    } else if ts.len() <= 80 {
        groups.values().flat_map(|v| v.iter().copied()).collect()
    } else {
        for (g, list) in &groups {
            let ex: Vec<&str> = list.iter().take(3).map(|t| t.name.as_str()).collect();
            lines.push(redact(&format!(
                "- {g}/ ({} topics, e.g. {})",
                list.len(),
                ex.join("; ")
            )));
        }
        lines.push("list a group's topics by passing its name".to_string());
        return lines.join("\n");
    };

    for t in rows.iter().take(1000) {
        lines.push(redact(&format!("- {} [{}]", t.name, t.real_page)));
    }
    if rows.len() > 1000 {
        lines.push(format!(
            "{} more in this group are not listed",
            rows.len() - 1000
        ));
    }
    lines.push("ask for a topic by its name, or read its page".to_string());
    lines.join("\n")
}

fn subconscious_kind_for(canon_src: &str, meta: &BTreeMap<String, String>) -> &'static str {
    let tagged = meta
        .get("memory_class")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    match tagged.as_str() {
        "constraint" => return "constraint",
        "result" => return "result",
        "method" => return "method",
        "evidence" => return "evidence",
        "episodic" => return "episodic",
        "router" | "preference" | "correction" => return "constraint",
        _ => {}
    }
    if canon_src.contains("纠错") || canon_src.contains("偏好") || canon_src.contains("约束")
    {
        "constraint"
    } else if canon_src.contains("准经验") || canon_src.starts_with("02 ") {
        "method"
    } else if canon_src.starts_with("01 ") || canon_src.starts_with("04 ") {
        "result"
    } else if canon_src.starts_with("03 ") {
        "evidence"
    } else if canon_src.starts_with("05 ") {
        "episodic"
    } else {
        "constraint"
    }
}

pub fn compile_subconscious_vault(vault: &Path, dry_run: bool) -> Result<Value, String> {
    let today_s = effective_today().format("%Y-%m-%d").to_string();
    let (mp, mp_exists) = canonical::map_path_for(vault);
    let rows = canonical::load_rows(vault);
    let pipe_safe = |s: &str| -> String {
        s.replace('|', "/")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut compiled = Vec::new();
    for r in rows {
        let full = vault.join(&r.rel);
        if !full.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&full) else {
            continue;
        };
        let (meta, _) = split_frontmatter(&raw);
        if !in_force(&meta, &today_s) {
            continue;
        }
        let canon_src = zones::canon(vault, &r.rel);
        let kind = subconscious_kind_for(&canon_src, &meta);
        let raw_how = meta
            .get("how")
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| {
                if !r.anchor.is_empty() {
                    Some(r.anchor.clone())
                } else {
                    meta.get("title").cloned()
                }
            })
            .unwrap_or_default();
        let clean_how = pipe_safe(&raw_how);
        let how = if clean_how.chars().count() > 80 {
            let cut: String = clean_how.chars().take(79).collect();
            format!("{}…", cut.trim_end())
        } else {
            clean_how
        };
        let nonempty_meta = |k: &str| -> bool {
            meta.get(k).map_or(false, |v| {
                let low = v.trim().to_lowercase();
                !matches!(
                    low.as_str(),
                    "" | "[]" | "{}" | "none" | "null" | "false" | "no" | "0" | "-"
                )
            })
        };
        let joined_al = r.aliases.join(";").to_lowercase();
        let corr_flag = if r.rel.contains("纠错")
            || nonempty_meta("correction")
            || nonempty_meta("supersedes")
            || joined_al.contains("correction")
            || joined_al.contains("supersedes")
            || joined_al.contains("纠错")
        {
            "yes"
        } else {
            "no"
        };
        let vf = meta.get("valid_from").cloned().unwrap_or_default();
        let ia = meta.get("invalid_at").cloned().unwrap_or_default();
        let alias_s = pipe_safe(&r.aliases.join(";"));
        compiled.push(format!(
            "{}|{kind}|{alias_s}|{how}|{corr_flag}|{vf}|{ia}|{}",
            r.id, r.rel
        ));
    }

    let dest = zones::path(vault, SUBCONSCIOUS_REL);
    let dest_rel = rel_from_vault(vault, &dest);
    if dry_run {
        return Ok(json!({
            "subconscious": "dry-run",
            "rows": compiled.len(),
            "writes": [dest_rel],
        }));
    }

    let map_sha = if mp_exists && mp.is_file() {
        fs::read(&mp).map(|b| sha256_hex(&b)).unwrap_or_default()
    } else {
        String::new()
    };
    let generated_at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let mut doc = vec![
        "---".to_string(),
        "title: 下意识".to_string(),
        "status: generated".to_string(),
        format!("generated_at: {generated_at}"),
        format!("row_count: {}", compiled.len()),
        format!("canonical_map_sha256: {map_sha}"),
        "---".to_string(),
        String::new(),
        "# 下意识".to_string(),
        String::new(),
        "L0 standing index. Load this page. Open a vault page only after a lock hit.".to_string(),
        "Do not dump the vault into context. `correction:yes` → run the correction route first."
            .to_string(),
        "No lock → the router answers with L1 recall (ranked pages + one-line `how`, rule pages first)."
            .to_string(),
        "`recall: none` means no page covers the question: say so, do not guess.".to_string(),
        String::new(),
        "# id|kind|aliases|how|correction|valid_from|invalid_at|source".to_string(),
    ];
    doc.extend(compiled.iter().cloned());
    doc.push(String::new());
    atomic_write(&dest, doc.join("\n").as_bytes()).map_err(|e| e.to_string())?;

    Ok(json!({
        "subconscious": "done",
        "out": dest.display().to_string(),
        "rows": compiled.len(),
    }))
}

// ============================================================================
// 7. Encrypted Restore-Verified Backup (`backup.py`)
// ============================================================================

fn pbkdf2_hmac_sha256_32(pass: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    use sha2::Digest;
    let mut key_block = [0u8; 64];
    if pass.len() > 64 {
        let hashed = Sha256::digest(pass);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..pass.len()].copy_from_slice(pass);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut base_in = Sha256::new();
    base_in.update(ipad);
    let mut base_out = Sha256::new();
    base_out.update(opad);

    let prf = |msg: &[u8]| -> [u8; 32] {
        let mut ih = base_in.clone();
        ih.update(msg);
        let idig = ih.finalize();
        let mut oh = base_out.clone();
        oh.update(idig);
        let odig = oh.finalize();
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&odig);
        arr
    };

    let mut msg1 = Vec::with_capacity(salt.len() + 4);
    msg1.extend_from_slice(salt);
    msg1.extend_from_slice(&1u32.to_be_bytes());
    let mut u = prf(&msg1);
    let mut dk = u;
    for _ in 1..iterations {
        u = prf(&u);
        for j in 0..32 {
            dk[j] ^= u[j];
        }
    }
    dk
}

fn file_hmac_hex(path: &Path, passphrase: &str, salt: &[u8]) -> Result<String, String> {
    use sha2::Digest;
    let key = pbkdf2_hmac_sha256_32(passphrase.as_bytes(), salt, BACKUP_ITER);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        inner.update(&buf[..n]);
    }
    let idig = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(idig);
    Ok(hex::encode(outer.finalize()))
}

fn backup_state_file() -> PathBuf {
    state_dir().join("backup.json")
}

fn load_backup_state() -> BTreeMap<String, Value> {
    fs::read_to_string(backup_state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_backup_state(st: &BTreeMap<String, Value>) {
    if let Ok(s) = serde_json::to_string_pretty(st) {
        let _ = atomic_write(&backup_state_file(), format!("{s}\n").as_bytes());
    }
}

fn backup_setting(name: &str) -> String {
    if let Ok(v) = env::var(name) {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    load_keys_env().get(name).cloned().unwrap_or_default()
}

fn set_key_in_keys_file(name: &str, value: &str) {
    let kf = keys_file();
    let mut lines: Vec<String> = fs::read_to_string(&kf)
        .map(|s| {
            s.lines()
                .filter(|ln| {
                    let t = ln.trim();
                    !t.starts_with(&format!("{name}="))
                        && !t.starts_with(&format!("export {name}="))
                })
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!("{name}={value}"));
    let _ = atomic_write(&kf, format!("{}\n", lines.join("\n")).as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&kf, fs::Permissions::from_mode(0o600));
    }
}

fn backup_dests(raw: &str) -> Vec<PathBuf> {
    raw.split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(expand_tilde)
        .collect()
}

fn list_backup_archives(dest: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dest)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            let n = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            n.starts_with("lmemory-backup-") && n.ends_with(BACKUP_SUFFIX)
        })
        .collect();
    out.sort();
    out
}

fn parse_archive_stamp(p: &Path) -> Option<NaiveDateTime> {
    let fname = p.file_name()?.to_string_lossy();
    let stem = fname.strip_suffix(BACKUP_SUFFIX)?;
    let mut rev_parts = stem.rsplitn(3, '-');
    let hms = rev_parts.next()?;
    let ymd = rev_parts.next()?;
    NaiveDateTime::parse_from_str(&format!("{ymd}-{hms}"), "%Y%m%d-%H%M%S").ok()
}

fn backup_status_json() -> Value {
    let st = load_backup_state();
    let dest = backup_setting(BACKUP_DIR_KEY);
    let last_good = st
        .get("last_good")
        .and_then(|v| v.as_str())
        .map(String::from);
    let last_error = st
        .get("last_error")
        .and_then(|v| v.as_str())
        .map(String::from);
    let saved_elsewhere = st
        .get("passphrase_saved")
        .map_or(false, |v| !v.is_null() && v.as_bool() != Some(false));

    if dest.is_empty() {
        return json!({
            "backup": "off",
            "dir": Value::Null,
            "last_good": last_good,
            "last_error": last_error,
            "passphrase_saved_elsewhere": saved_elsewhere,
        });
    }

    let archive_count: usize = backup_dests(&dest)
        .iter()
        .map(|d| list_backup_archives(d).len())
        .sum();
    let mut actions = Vec::new();
    if backup_setting(BACKUP_PASS_KEY).is_empty() {
        actions.push(format!(
            "no {BACKUP_PASS_KEY} in the keys file: run lmemory backup init"
        ));
    }
    if !saved_elsewhere {
        actions.push(
            "the backup passphrase is only on this machine: copy it into a password manager, then run lmemory backup saved"
                .to_string(),
        );
    }
    let is_stale = match last_good.as_deref() {
        Some(lg) => NaiveDateTime::parse_from_str(&lg.chars().take(19).collect::<String>(), "%Y-%m-%dT%H:%M:%S")
            .map_or(true, |dt| (Local::now().naive_local() - dt).num_days() >= 3),
        None => true,
    };
    if is_stale {
        let mut msg = "no backup restored cleanly in 3+ days".to_string();
        if let Some(ref le) = last_error {
            msg.push_str(&format!(": {le}"));
        }
        actions.push(msg);
    }

    let mut obj = serde_json::Map::new();
    obj.insert("backup".to_string(), json!("on"));
    obj.insert("dir".to_string(), json!(dest));
    obj.insert("last_good".to_string(), json!(last_good));
    obj.insert("last_error".to_string(), json!(last_error));
    obj.insert(
        "passphrase_saved_elsewhere".to_string(),
        json!(saved_elsewhere),
    );
    obj.insert("archives".to_string(), json!(archive_count));
    if !actions.is_empty() {
        obj.insert("host_action".to_string(), json!(actions.join("; ")));
    }
    Value::Object(obj)
}

pub fn backup_status_summary() -> String {
    let st = backup_status_json();
    if st.get("backup").and_then(|v| v.as_str()) != Some("on") {
        return "off".to_string();
    }
    let lg = st
        .get("last_good")
        .and_then(|v| v.as_str())
        .unwrap_or("never");
    let n = st.get("archives").and_then(|v| v.as_u64()).unwrap_or(0);
    let dir = st.get("dir").and_then(|v| v.as_str()).unwrap_or("");
    let mut s = format!("last good {lg}; {n} archives in {dir}");
    if let Some(ha) = st.get("host_action").and_then(|v| v.as_str()) {
        if !ha.is_empty() {
            s.push_str(&format!("\nhost_action: Backup: {ha}."));
        }
    }
    s
}

fn run_openssl_crypt(src: &Path, dst: &Path, passphrase: &str, decrypt: bool) -> Result<(), String> {
    let mut cmd = Command::new("openssl");
    cmd.arg("enc");
    if decrypt {
        cmd.arg("-d");
    }
    cmd.args([
        "-aes-256-cbc",
        "-pbkdf2",
        "-iter",
        &BACKUP_ITER.to_string(),
        "-md",
        "sha256",
        "-salt",
        "-in",
    ])
    .arg(src)
    .arg("-out")
    .arg(dst)
    .args(["-pass", "env:LMEMORY_BACKUP_PASS_FOR_OPENSSL"])
    .env("LMEMORY_BACKUP_PASS_FOR_OPENSSL", passphrase)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| format!("openssl not found or failed to launch: {e}"))?;
    if !out.status.success() {
        if decrypt {
            return Err("decryption failed (wrong passphrase or damaged file)".to_string());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: String = err.trim().chars().take(200).collect();
        return Err(format!("encryption failed: {tail}"));
    }
    Ok(())
}

fn manifest_of_archive(archive: &Path) -> PathBuf {
    let fname = archive
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let stem = fname.strip_suffix(BACKUP_SUFFIX).unwrap_or(&fname);
    archive.with_file_name(format!("{stem}.json"))
}

fn skip_backup_rel(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    if parts.iter().any(|p| matches!(*p, ".trash" | "__pycache__")) {
        return true;
    }
    if parts.last().copied() == Some(".DS_Store") {
        return true;
    }
    if parts.first().copied() == Some(".obsidian")
        && (parts
            .last()
            .map_or(false, |n| n.starts_with("workspace"))
            || parts.get(1).copied() == Some("cache"))
    {
        return true;
    }
    false
}

fn create_backup_archive(vault: &Path, dest: &Path, passphrase: &str) -> Result<Value, String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let vname = vault
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "vault".to_string());
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let archive = dest.join(format!("lmemory-backup-{vname}-{stamp}{BACKUP_SUFFIX}"));

    let tmp_dir = env::temp_dir().join(format!(
        "lmemory-backup-stage-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let stage_root = tmp_dir.join(&vname);
    fs::create_dir_all(&stage_root).map_err(|e| e.to_string())?;

    let vault_canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let mut files_cnt = 0usize;
    let mut pages_cnt = 0usize;
    let mut links_vec: Vec<Value> = Vec::new();

    for entry in WalkDir::new(vault).follow_links(false).into_iter().flatten() {
        let p = entry.path();
        if p == vault {
            continue;
        }
        let rel = rel_from_vault(vault, p);
        if skip_backup_rel(&rel) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_symlink() {
            if let Ok(target) = fs::read_link(p) {
                let resolved_t = p.parent().unwrap_or(vault).join(&target);
                let outside = fs::canonicalize(&resolved_t)
                    .map(|c| !c.starts_with(&vault_canon))
                    .unwrap_or(true);
                links_vec.push(json!({
                    "path": rel,
                    "target": target.to_string_lossy().to_string(),
                    "outside": outside,
                }));
            }
            continue;
        }
        let dst_p = stage_root.join(&rel);
        if ft.is_dir() {
            let _ = fs::create_dir_all(&dst_p);
        } else if ft.is_file() {
            if let Some(par) = dst_p.parent() {
                let _ = fs::create_dir_all(par);
            }
            fs::copy(p, &dst_p).map_err(|e| e.to_string())?;
            files_cnt += 1;
            if p.extension().and_then(|s| s.to_str()) == Some("md")
                && !rel.split('/').any(|seg| seg == ".git")
            {
                pages_cnt += 1;
            }
        }
    }

    if !links_vec.is_empty() {
        let lraw = serde_json::to_string(&links_vec).unwrap_or_default();
        let _ = fs::write(stage_root.join(BACKUP_LINKS_MANIFEST), lraw.as_bytes());
    }

    let plain_tar = tmp_dir.join("vault.tar.gz");
    let tar_status = Command::new("tar")
        .arg("-czf")
        .arg(&plain_tar)
        .arg("-C")
        .arg(&tmp_dir)
        .arg(&vname)
        .env("COPYFILE_DISABLE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("tar failed: {e}"))?;
    if !tar_status.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "tar pack failed: {}",
            String::from_utf8_lossy(&tar_status.stderr).trim()
        ));
    }

    let part = archive.with_file_name(format!(
        "{}.part",
        archive.file_name().unwrap().to_string_lossy()
    ));
    let crypt_res = run_openssl_crypt(&plain_tar, &part, passphrase, false);
    let _ = fs::remove_dir_all(&tmp_dir);
    crypt_res?;

    let salt = generate_random_bytes(16);
    let mac_hex = file_hmac_hex(&part, passphrase, &salt)?;
    let bytes = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let git_head = if vault.join(".git").is_dir() {
        run_git(vault, &["rev-parse", "HEAD"])
            .filter(|(c, _, _)| *c == 0)
            .map(|(_, out, _)| out.trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let links_outside = links_vec
        .iter()
        .filter(|x| x.get("outside").and_then(|b| b.as_bool()) == Some(true))
        .count();

    let meta = json!({
        "created": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "vault": vname,
        "files": files_cnt,
        "pages": pages_cnt,
        "links": links_vec.len(),
        "links_outside": links_outside,
        "git_head": git_head,
        "bytes": bytes,
        "cipher": format!("openssl aes-256-cbc pbkdf2 sha256 iter {BACKUP_ITER}"),
        "hmac_sha256": mac_hex,
        "hmac_salt": hex::encode(&salt),
    });
    fs::rename(&part, &archive).map_err(|e| e.to_string())?;
    let _ = atomic_write(
        &manifest_of_archive(&archive),
        serde_json::to_string_pretty(&meta)
            .unwrap_or_default()
            .as_bytes(),
    );

    let mut res_obj = meta.as_object().cloned().unwrap_or_default();
    res_obj.insert(
        "archive".to_string(),
        Value::String(archive.display().to_string()),
    );
    Ok(Value::Object(res_obj))
}

fn open_and_verify_archive(archive: &Path, passphrase: &str, into: &Path) -> Result<Value, String> {
    if !archive.is_file() {
        return Err(format!("archive not found: {}", archive.display()));
    }
    let mpath = manifest_of_archive(archive);
    let meta: Value = if mpath.is_file() {
        fs::read_to_string(&mpath)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };

    if let (Some(expected_mac), Some(salt_hex)) = (
        meta.get("hmac_sha256").and_then(|v| v.as_str()),
        meta.get("hmac_salt").and_then(|v| v.as_str()),
    ) {
        let salt = hex::decode(salt_hex).map_err(|_| "invalid hmac_salt in manifest".to_string())?;
        let got_mac = file_hmac_hex(archive, passphrase, &salt)?;
        if !constant_time_eq_hex(&got_mac, expected_mac) {
            return Err(
                "HMAC mismatch: wrong passphrase, or the file was damaged or altered".to_string(),
            );
        }
    }

    if into.exists() {
        return Err(format!(
            "{} already exists; restore never writes over a folder",
            into.display()
        ));
    }

    let tmp_dir = env::temp_dir().join(format!(
        "lmemory-restore-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let plain_tar = tmp_dir.join("vault.tar.gz");
    if let Err(e) = run_openssl_crypt(archive, &plain_tar, passphrase, true) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    // Inspect tar entries for path traversal safety before extracting
    let list_out = Command::new("tar")
        .arg("-tzf")
        .arg(&plain_tar)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("tar list failed: {e}"))?;
    if !list_out.status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err("corrupted tar archive".to_string());
    }
    for entry_line in String::from_utf8_lossy(&list_out.stdout).lines() {
        let clean = entry_line.trim();
        if clean.starts_with('/') || clean.split('/').any(|seg| seg == "..") {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(format!("unsafe entry in archive: {clean}"));
        }
    }

    fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let ext_out = Command::new("tar")
        .arg("-xzf")
        .arg(&plain_tar)
        .arg("-C")
        .arg(into)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("tar extract failed: {e}"))?;
    let _ = fs::remove_dir_all(&tmp_dir);
    if !ext_out.status.success() {
        return Err(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&ext_out.stderr).trim()
        ));
    }

    let subdirs: Vec<PathBuf> = fs::read_dir(into)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    let root = if subdirs.len() == 1 {
        subdirs[0].clone()
    } else {
        into.to_path_buf()
    };

    let mut relinked = 0usize;
    let links_file = root.join(BACKUP_LINKS_MANIFEST);
    if links_file.is_file() {
        if let Ok(raw) = fs::read_to_string(&links_file) {
            if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw) {
                for lk in arr {
                    if let (Some(lp), Some(lt)) = (
                        lk.get("path").and_then(|v| v.as_str()),
                        lk.get("target").and_then(|v| v.as_str()),
                    ) {
                        if let Ok(where_p) = normalize_inside_vault(&root, lp) {
                            if !where_p.exists() {
                                if let Some(par) = where_p.parent() {
                                    let _ = fs::create_dir_all(par);
                                }
                                #[cfg(unix)]
                                if std::os::unix::fs::symlink(lt, &where_p).is_ok() {
                                    relinked += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&links_file);
    }

    let mut pages = 0usize;
    for e in WalkDir::new(&root).follow_links(false).into_iter().flatten() {
        let p = e.path();
        if e.file_type().is_file() && p.extension().and_then(|s| s.to_str()) == Some("md") {
            let rel = rel_from_vault(&root, p);
            if !rel.split('/').any(|seg| seg == ".git" || seg.starts_with("._"))
                && !p
                    .file_name()
                    .map_or(false, |n| n.to_string_lossy().starts_with("._"))
            {
                pages += 1;
            }
        }
    }

    let git_ok = if root.join(".git").is_dir() {
        let ok = run_git(&root, &["fsck", "--no-dangling", "--no-progress"])
            .map_or(false, |(c, _, _)| c == 0);
        if !ok {
            return Err("git fsck failed on the restored history".to_string());
        }
        Value::Bool(true)
    } else {
        Value::Null
    };

    if let Some(expected_pages) = meta.get("pages").and_then(|v| v.as_u64()) {
        if (pages as u64) != expected_pages {
            return Err(format!(
                "page count {pages} differs from the manifest's {expected_pages}"
            ));
        }
    }

    Ok(json!({
        "restored": root.display().to_string(),
        "pages": pages,
        "git_ok": git_ok,
        "links": relinked,
        "created": meta.get("created").cloned().unwrap_or(Value::Null),
    }))
}

fn prune_backup_archives(dest: &Path) -> usize {
    let now = Local::now().naive_local();
    let mut found: Vec<(NaiveDateTime, PathBuf)> = list_backup_archives(dest)
        .into_iter()
        .filter_map(|p| parse_archive_stamp(&p).map(|t| (t, p)))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));

    let mut keep: HashSet<PathBuf> = found.iter().take(7).map(|(_, p)| p.clone()).collect();
    let mut weeks: HashMap<(i32, u32), PathBuf> = HashMap::new();
    let mut months: HashMap<(i32, u32), PathBuf> = HashMap::new();

    for (dt, p) in &found {
        if *dt >= now - ChronoDuration::weeks(4) {
            let iw = dt.date().iso_week();
            weeks.entry((iw.year(), iw.week())).or_insert_with(|| p.clone());
        }
        let month_diff = (now.year() - dt.year()) * 12 + (now.month() as i32 - dt.month() as i32);
        if month_diff < 6 {
            months
                .entry((dt.year(), dt.month()))
                .or_insert_with(|| p.clone());
        }
    }
    keep.extend(weeks.into_values());
    keep.extend(months.into_values());

    let mut pruned = 0usize;
    for (_, p) in found {
        if !keep.contains(&p) {
            let _ = fs::remove_file(&p);
            let _ = fs::remove_file(manifest_of_archive(&p));
            pruned += 1;
        }
    }
    pruned
}

pub fn cli_backup(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut cmd = "run".to_string();
    let mut cmd_set = false;
    let mut archive_arg = String::new();
    let mut to_dir = String::new();
    let mut init_dir = String::new();
    let mut into_dir = String::new();
    let mut latest = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--to" if i + 1 < args.len() => {
                to_dir = args[i + 1].clone();
                i += 2;
            }
            "--dir" if i + 1 < args.len() => {
                init_dir = args[i + 1].clone();
                i += 2;
            }
            "--into" if i + 1 < args.len() => {
                into_dir = args[i + 1].clone();
                i += 2;
            }
            "--latest" => {
                latest = true;
                i += 1;
            }
            "run" | "init" | "saved" | "verify" | "restore" | "status" if !cmd_set => {
                cmd = args[i].clone();
                cmd_set = true;
                i += 1;
            }
            other if !other.starts_with('-') && archive_arg.is_empty() => {
                archive_arg = other.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    match cmd.as_str() {
        "status" => {
            println!("{}", backup_status_json());
            0
        }
        "saved" => {
            let mut st = load_backup_state();
            st.insert(
                "passphrase_saved".to_string(),
                json!(Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()),
            );
            save_backup_state(&st);
            println!("{}", json!({"passphrase_saved_elsewhere": true}));
            0
        }
        "init" => {
            let mut created = false;
            if backup_setting(BACKUP_PASS_KEY).is_empty() {
                let pass_hex = hex::encode(generate_random_bytes(32));
                set_key_in_keys_file(BACKUP_PASS_KEY, &pass_hex);
                created = true;
            }
            if !init_dir.trim().is_empty() {
                let exp = expand_tilde(&init_dir);
                set_key_in_keys_file(BACKUP_DIR_KEY, &exp.to_string_lossy());
            }
            let cur_dir = backup_setting(BACKUP_DIR_KEY);
            println!(
                "{}",
                json!({
                    "passphrase": if created { "created" } else { "kept" },
                    "stored_in": keys_file().display().to_string(),
                    "dir": if cur_dir.is_empty() { Value::Null } else { Value::String(cur_dir) },
                    "next": format!("copy {BACKUP_PASS_KEY} from that file into a password manager, then run lmemory backup saved"),
                })
            );
            0
        }
        "verify" | "restore" => {
            let pass = backup_setting(BACKUP_PASS_KEY);
            if pass.is_empty() {
                println!(
                    "{}",
                    json!({"backup": "failed", "reason": format!("no {BACKUP_PASS_KEY} (lmemory backup init makes one)")})
                );
                return 1;
            }
            let dest_raw = if !to_dir.is_empty() {
                to_dir
            } else {
                backup_setting(BACKUP_DIR_KEY)
            };
            let targets = backup_dests(&dest_raw);
            let archive_path = if !latest && !archive_arg.is_empty() {
                expand_tilde(&archive_arg)
            } else {
                let Some(first_dest) = targets.first() else {
                    println!("{}", json!({"verify": "failed", "reason": "no archive found"}));
                    return 1;
                };
                let found = list_backup_archives(first_dest);
                let Some(newest) = found.into_iter().max_by_key(|p| parse_archive_stamp(p)) else {
                    println!("{}", json!({"verify": "failed", "reason": "no archive found"}));
                    return 1;
                };
                newest
            };

            if cmd == "restore" {
                if into_dir.trim().is_empty() {
                    eprintln!("restore needs --into <new folder>");
                    return 2;
                }
                match open_and_verify_archive(&archive_path, &pass, &expand_tilde(&into_dir)) {
                    Ok(mut res) => {
                        if let Some(obj) = res.as_object_mut() {
                            obj.insert("restore".to_string(), json!("ok"));
                            obj.insert(
                                "archive".to_string(),
                                json!(archive_path.display().to_string()),
                            );
                        }
                        println!("{res}");
                        0
                    }
                    Err(e) => {
                        println!(
                            "{}",
                            json!({"restore": "failed", "archive": archive_path.display().to_string(), "reason": e})
                        );
                        1
                    }
                }
            } else {
                let verify_tmp = env::temp_dir().join(format!(
                    "lmemory-verify-{}-{}",
                    std::process::id(),
                    Utc::now().timestamp_nanos_opt().unwrap_or(0)
                ));
                let res = open_and_verify_archive(&archive_path, &pass, &verify_tmp.join("v"));
                let _ = fs::remove_dir_all(&verify_tmp);
                match res {
                    Ok(mut val) => {
                        if let Some(obj) = val.as_object_mut() {
                            obj.remove("restored");
                            obj.insert("verify".to_string(), json!("ok"));
                            obj.insert(
                                "archive".to_string(),
                                json!(archive_path.display().to_string()),
                            );
                        }
                        println!("{val}");
                        0
                    }
                    Err(e) => {
                        println!(
                            "{}",
                            json!({"verify": "failed", "archive": archive_path.display().to_string(), "reason": e})
                        );
                        1
                    }
                }
            }
        }
        _ => {
            let dest_raw = if !to_dir.is_empty() {
                to_dir
            } else {
                backup_setting(BACKUP_DIR_KEY)
            };
            if dest_raw.trim().is_empty() {
                println!(
                    "{}",
                    json!({
                        "backup": "off",
                        "reason": format!("no backup folder (lmemory backup init --dir <folder>, or {BACKUP_DIR_KEY} in the keys file)"),
                    })
                );
                return 0;
            }
            let pass = backup_setting(BACKUP_PASS_KEY);
            if pass.is_empty() {
                println!(
                    "{}",
                    json!({"backup": "failed", "reason": format!("no {BACKUP_PASS_KEY} (lmemory backup init makes one)")})
                );
                return 1;
            }
            let Some(v) = vault.or_else(|| vault_path(None)) else {
                println!(
                    "{}",
                    json!({"backup": "failed", "reason": "no memory folder (--vault, LMEMORY_VAULT or OBSIDIAN_VAULT)"})
                );
                return 1;
            };
            if !v.is_dir() {
                println!(
                    "{}",
                    json!({"backup": "failed", "reason": "memory folder does not exist"})
                );
                return 1;
            }
            let v_canon = fs::canonicalize(&v).unwrap_or(v);
            let targets = backup_dests(&dest_raw);
            let mut results = Vec::new();
            let mut errors = Vec::new();

            for target in targets {
                match create_backup_archive(&v_canon, &target, &pass) {
                    Ok(made) => {
                        let arch_str = made
                            .get("archive")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let verify_tmp = env::temp_dir().join(format!(
                            "lmemory-verify-{}-{}",
                            std::process::id(),
                            Utc::now().timestamp_nanos_opt().unwrap_or(0)
                        ));
                        let v_res = open_and_verify_archive(
                            Path::new(&arch_str),
                            &pass,
                            &verify_tmp.join("v"),
                        );
                        let _ = fs::remove_dir_all(&verify_tmp);
                        match v_res {
                            Ok(chk) => {
                                let pruned = prune_backup_archives(&target);
                                results.push(json!({
                                    "archive": arch_str,
                                    "pages": made.get("pages").cloned().unwrap_or(json!(0)),
                                    "files": made.get("files").cloned().unwrap_or(json!(0)),
                                    "links": made.get("links").cloned().unwrap_or(json!(0)),
                                    "links_outside": made.get("links_outside").cloned().unwrap_or(json!(0)),
                                    "bytes": made.get("bytes").cloned().unwrap_or(json!(0)),
                                    "git": !made.get("git_head").and_then(|x| x.as_str()).unwrap_or("").is_empty(),
                                    "restore_checked": true,
                                    "git_ok": chk.get("git_ok").cloned().unwrap_or(Value::Null),
                                    "pruned": pruned,
                                }));
                            }
                            Err(e) => errors.push(format!("{}: {e}", target.display())),
                        }
                    }
                    Err(e) => errors.push(format!("{}: {e}", target.display())),
                }
            }

            let now_iso = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
            let mut st = load_backup_state();
            if let Some(first) = results.first() {
                st.insert("last_good".to_string(), json!(&now_iso));
                if let Some(a) = first.get("archive") {
                    st.insert("last_archive".to_string(), a.clone());
                }
            }
            if errors.is_empty() {
                st.insert("last_error".to_string(), Value::Null);
            } else {
                st.insert(
                    "last_error".to_string(),
                    json!(format!("{now_iso} {}", errors.join("; "))),
                );
            }
            save_backup_state(&st);

            let state_lbl = if errors.is_empty() {
                "ok"
            } else if !results.is_empty() {
                "partial"
            } else {
                "failed"
            };
            let mut out_obj = serde_json::Map::new();
            out_obj.insert("backup".to_string(), json!(state_lbl));
            out_obj.insert("places".to_string(), json!(&results));
            if !errors.is_empty() {
                out_obj.insert("errors".to_string(), json!(&errors));
            } else if results.len() == 1 {
                if let Some(single) = results[0].as_object() {
                    for (k, val) in single {
                        out_obj.insert(k.clone(), val.clone());
                    }
                }
            }
            println!("{}", Value::Object(out_obj));
            if results.is_empty() {
                1
            } else {
                0
            }
        }
    }
}

// ============================================================================
// 8. Checkup (`checkup.py`), Co-Citation (`cocite.py`), Product (`ask_product.py`)
// ============================================================================

pub fn cli_checkup(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut map_opt: Option<PathBuf> = None;
    let mut out_rel = CHECKUP_REL.to_string();
    let mut days = 60u64;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--map" if i + 1 < args.len() => {
                map_opt = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_rel = args[i + 1].clone();
                i += 2;
            }
            "--days" if i + 1 < args.len() => {
                days = args[i + 1].parse().unwrap_or(60);
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };
    let Ok(mut con) = index::connect(&index::cache_path(&v)) else {
        eprintln!("failed to open recall index");
        return 1;
    };
    let _ = index::refresh(&v, &mut con, false);

    let mut tier_map: HashMap<String, String> = HashMap::new();
    let mut status_map: HashMap<String, String> = HashMap::new();
    if let Ok(mut stmt) = con.prepare("SELECT rel, tier, status FROM docs_meta") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (r, t, s) in rows.flatten() {
                tier_map.insert(r.clone(), t);
                status_map.insert(r, s);
            }
        }
    }

    // 1. Stale canonical locks
    let mut stale_locks: Vec<(String, String, String)> = Vec::new();
    let map_path = map_opt.unwrap_or_else(|| canonical::map_path_for(&v).0);
    if let Ok(mraw) = fs::read_to_string(&map_path) {
        for r in canonical::parse_rows(&mraw, &v) {
            if !v.join(&r.rel).is_file() {
                stale_locks.push((r.id, r.rel, "missing".to_string()));
            } else if tier_map.get(&r.rel).map(String::as_str) == Some("dead") {
                let st = status_map
                    .get(&r.rel)
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| "dead".to_string());
                stale_locks.push((r.id, r.rel, st));
            }
        }
    }

    // Stale learned triggers
    let mut stale_triggers: Vec<String> = Vec::new();
    let sys_dir = zones::path(&v, "90 系统文件");
    if sys_dir.is_dir() {
        for e in WalkDir::new(&sys_dir).into_iter().flatten() {
            let p = e.path();
            let fname = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if p.is_file() && fname.starts_with("下意识触发词") && fname.ends_with(".psv") {
                if let Ok(traw) = fs::read_to_string(p) {
                    for line in traw.lines() {
                        if line.is_empty() || line.starts_with('#') {
                            continue;
                        }
                        if let Some((rel_part, _)) = line.split_once('|') {
                            let tr = zones::real(&v, rel_part.trim());
                            if (!tier_map.contains_key(&tr)
                                || tier_map.get(&tr).map(String::as_str) == Some("dead"))
                                && !stale_triggers.contains(&tr)
                            {
                                stale_triggers.push(tr);
                            }
                        }
                    }
                }
            }
        }
    }
    stale_triggers.sort();

    // 2. Tenure check
    let mut tenure_ok = 0usize;
    let mut tenure_bad: Vec<(String, String, String)> = Vec::new();
    let live_rels: Vec<String> = tier_map
        .iter()
        .filter(|(_, t)| *t != "dead")
        .map(|(r, _)| r.clone())
        .collect();
    for new_rel in live_rels {
        let (replaces, _) = supersede_sides(&con, &v, &new_rel);
        for old_rel in replaces {
            if old_rel == new_rel {
                continue;
            }
            let title = Path::new(&old_rel)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let res = recall::recall(&v, &mut con, &title, "", 10, 1, false, false);
            let rels: Vec<&str> = res.hits.iter().map(|h| h.rel.as_str()).collect();
            let pos_new = rels.iter().position(|&r| r == new_rel);
            let pos_old = rels.iter().position(|&r| r == old_rel);
            if let Some(pn) = pos_new {
                if pos_old.map_or(true, |po| pn < po) {
                    tenure_ok += 1;
                    continue;
                }
            }
            tenure_bad.push((title, new_rel.clone(), old_rel));
        }
    }

    // 3. Answer cards audit
    let mut stale_cards = 0usize;
    let mut unverified_cards = 0usize;
    if sys_dir.is_dir() {
        for e in WalkDir::new(&sys_dir).into_iter().flatten() {
            let p = e.path();
            let fname = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if p.is_file() && fname.starts_with("下意识问答") && fname.ends_with(".jsonl") {
                if let Ok(craw) = fs::read_to_string(p) {
                    for line in craw.lines() {
                        let Ok(row) = serde_json::from_str::<Value>(line) else {
                            continue;
                        };
                        let Some(rel) = row.get("rel").and_then(|x| x.as_str()) else {
                            continue;
                        };
                        if !v.join(rel).is_file() {
                            stale_cards += 1;
                            continue;
                        }
                        if row.get("empty").and_then(|x| x.as_bool()) == Some(true) {
                            continue;
                        }
                        if row.get("v").is_none() {
                            unverified_cards += 1;
                        }
                    }
                }
            }
        }
    }

    // 4. Rule pages unused in window
    let mut used_counts: HashMap<String, usize> = HashMap::new();
    let qlog = state_dir().join("queries.jsonl");
    if let Ok(qraw) = fs::read_to_string(qlog) {
        for line in qraw.lines() {
            if let Ok(row) = serde_json::from_str::<Value>(line) {
                if let Some(top) = row.get("top").and_then(|x| x.as_str()) {
                    *used_counts.entry(top.to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    let mut rules: Vec<String> = tier_map
        .iter()
        .filter(|(_, t)| *t == "rule")
        .map(|(r, _)| r.clone())
        .collect();
    rules.sort();
    let unused_rules: Vec<String> = rules
        .iter()
        .filter(|r| used_counts.get(*r).copied().unwrap_or(0) == 0)
        .cloned()
        .collect();

    let gen_at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let tenure_total = tenure_ok + tenure_bad.len();

    let mut md_lines = vec![
        "---".to_string(),
        "title: 下意识体检".to_string(),
        "status: generated".to_string(),
        format!("generated_at: {gen_at}"),
        format!("tenure: \"{tenure_ok}/{tenure_total}\""),
        format!("stale_locks: {}", stale_locks.len()),
        format!("unused_rule_pages: {}", unused_rules.len()),
        format!("stale_cards: {stale_cards}"),
        format!("unverified_cards: {unverified_cards}"),
        "---".to_string(),
        String::new(),
        "# 下意识体检".to_string(),
        String::new(),
        "机器生成，不改任何来源页。只列需要人看的项。".to_string(),
        String::new(),
        "## 锁指向失效页".to_string(),
        String::new(),
    ];
    if stale_locks.is_empty() {
        md_lines.push("- 无".to_string());
    } else {
        for (c, s, why) in &stale_locks {
            md_lines.push(format!("- {c} → `{s}`（{why}）"));
        }
    }
    md_lines.extend([
        String::new(),
        "## 触发词指向失效页".to_string(),
        String::new(),
    ]);
    if stale_triggers.is_empty() {
        md_lines.push("- 无".to_string());
    } else {
        for r in &stale_triggers {
            md_lines.push(format!("- `{r}`"));
        }
    }
    md_lines.extend([
        String::new(),
        format!("## 取代后召回（{tenure_ok}/{tenure_total} 通过）"),
        String::new(),
    ]);
    if tenure_bad.is_empty() {
        md_lines.push("- 全部通过".to_string());
    } else {
        for (t, n, o) in &tenure_bad {
            md_lines.push(format!("- 「{t}」：`{n}` 没排在 `{o}` 前面"));
        }
    }
    md_lines.extend([
        String::new(),
        format!(
            "## 近 {days} 天没人读、也没被召回的规则页（{}/{}）",
            unused_rules.len(),
            rules.len()
        ),
        String::new(),
    ]);
    for r in &unused_rules {
        md_lines.push(format!("- `{r}`"));
    }
    md_lines.push(String::new());

    let out_p = zones::path(&v, &out_rel);
    let _ = atomic_write(&out_p, md_lines.join("\n").as_bytes());

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "generated_at": gen_at,
                "stale_locks": stale_locks,
                "stale_triggers": stale_triggers,
                "tenure_pairs": tenure_total,
                "tenure_ok": tenure_ok,
                "tenure_bad": tenure_bad,
                "rule_pages": rules.len(),
                "unused_rule_pages": unused_rules,
                "stale_cards": stale_cards,
                "unverified_cards": unverified_cards,
                "window_days": days,
            }))
            .unwrap_or_default()
        );
    } else {
        println!(
            "{}",
            json!({
                "generated_at": gen_at,
                "stale_locks": stale_locks.len(),
                "stale_triggers": stale_triggers.len(),
                "tenure_pairs": tenure_total,
                "tenure_ok": tenure_ok,
                "tenure_bad": tenure_bad.len(),
                "rule_pages": rules.len(),
                "unused_rule_pages": unused_rules.len(),
                "stale_cards": stale_cards,
                "unverified_cards": unverified_cards,
                "window_days": days,
            })
        );
    }
    0
}

pub fn cli_cocite(vault_opt: Option<&Path>, args: &[String]) -> i32 {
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
    let sdir = state_dir();
    let vhash = index::legacy_vault_sha12(&v);
    let cursor_p = sdir.join(format!("cocite-cursor-{vhash}.json"));
    let mut offset = fs::read_to_string(&cursor_p)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|val| val.get("offset").and_then(|x| x.as_u64()))
        .unwrap_or(0) as usize;

    let log_p = sdir.join("queries.jsonl");
    let data = fs::read(&log_p).unwrap_or_default();
    if offset > data.len() {
        offset = 0;
    }
    let chunk = &data[offset..];
    let end_rel = chunk
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|p| p + 1)
        .unwrap_or(0);
    let new_offset = offset + end_rel;

    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut lookups_read = 0usize;
    for line in String::from_utf8_lossy(&chunk[..end_rel]).lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        lookups_read += 1;
        let st_ok = row
            .get("status")
            .and_then(|x| x.as_str())
            .map_or(false, |s| s.starts_with("ranked-recall-complete"));
        let conf_ok = matches!(
            row.get("confidence").and_then(|x| x.as_str()),
            Some("high" | "medium")
        );
        if !st_ok || !conf_ok {
            continue;
        }
        let mut pages: Vec<String> = Vec::new();
        if let Some(arr) = row.get("pages").and_then(|x| x.as_array()) {
            for item in arr.iter().filter_map(|x| x.as_str()) {
                if v.join(item).is_file() && !pages.contains(&item.to_string()) {
                    pages.push(item.to_string());
                    if pages.len() >= 3 {
                        break;
                    }
                }
            }
        }
        if pages.len() >= 2 {
            groups.push(pages);
        }
    }

    let pair_cnt: usize = groups.iter().map(|g| g.len() * (g.len() - 1) / 2).sum();
    if dry_run {
        let cocite_file = sdir.join(format!("cocite-{vhash}.jsonl"));
        println!(
            "{}",
            json!({
                "cocite": "dry-run",
                "lookups": lookups_read,
                "groups": groups.len(),
                "pairs": pair_cnt,
                "writes": if groups.is_empty() { Vec::<String>::new() } else { vec![cocite_file.display().to_string()] },
            })
        );
        return 0;
    }

    for g in &groups {
        associate::reinforce_cocite(&v, g, 1.0);
    }
    let _ = atomic_write(&cursor_p, json!({"offset": new_offset}).to_string().as_bytes());
    println!(
        "{}",
        json!({
            "cocite": "done",
            "lookups": lookups_read,
            "groups": groups.len(),
            "pairs": pair_cnt,
        })
    );
    0
}

#[derive(Debug, Clone)]
struct ProductItem {
    file: String,
    title: String,
    next_ask: String,
    triggers: Vec<String>,
}

fn load_product_catalog(vault: &Path) -> Vec<ProductItem> {
    let sidecar_p = zones::path(vault, "90 系统文件/自动化/ask-triggers.json");
    let sidecar: HashMap<String, Vec<String>> = fs::read_to_string(sidecar_p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let folder = zones::path(vault, "02 经验与方法/准经验");
    if !folder.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&folder)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md") && p.is_file())
        .collect();
    files.sort();

    let mut out = Vec::new();
    for p in files {
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if matches!(stem.as_str(), "准经验入口" | "Provisional index") {
            continue;
        }
        let fname = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let head4k: String = raw.chars().take(4000).collect();
        let (meta, _) = split_frontmatter(&head4k);
        let status = meta.get("status").cloned().unwrap_or_default();
        if matches!(
            status.as_str(),
            "rejected" | "superseded" | "superseded-promoted" | "provisional-index" | "active"
        ) || status.starts_with("superseded")
        {
            continue;
        }
        let mut triggers: Vec<String> = meta
            .get("triggers")
            .map(|s| {
                s.split(&[';', '；'][..])
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(extra) = sidecar.get(&fname) {
            for ex in extra {
                let t = ex.trim();
                if !t.is_empty() && !triggers.iter().any(|x| x == t) {
                    triggers.push(t.to_string());
                }
            }
        }
        out.push(ProductItem {
            file: fname,
            title: meta.get("title").cloned().unwrap_or(stem),
            next_ask: meta.get("next_ask").cloned().unwrap_or_default(),
            triggers,
        });
    }
    out
}

fn match_product_trigger(query: &str, catalog: &[ProductItem]) -> Value {
    let q = query.trim();
    let qlow = q.to_lowercase();
    let mut hits: Vec<(usize, String, &ProductItem, String)> = Vec::new();
    for item in catalog {
        for trig in &item.triggers {
            let t = trig.trim();
            if t.is_empty() {
                continue;
            }
            if let Some(exact) = t.strip_prefix('^') {
                let ex = exact.trim();
                if q == ex || qlow == ex.to_lowercase() {
                    hits.push((1000 + ex.len(), item.file.clone(), item, t.to_string()));
                }
            } else if q.contains(t) || qlow.contains(&t.to_lowercase()) {
                hits.push((t.len(), item.file.clone(), item, t.to_string()));
            }
        }
    }
    if hits.is_empty() {
        return json!({"ask": Value::Null, "reason": "trigger-miss", "trigger": Value::Null});
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let best_w = hits[0].0;
    let mut distinct_pages: Vec<&(usize, String, &ProductItem, String)> = Vec::new();
    let mut seen = HashSet::new();
    for h in &hits {
        if h.0 == best_w && seen.insert(h.1.clone()) {
            distinct_pages.push(h);
        }
    }
    if distinct_pages.len() > 1 {
        let cands: Vec<&str> = distinct_pages.iter().map(|p| p.1.as_str()).collect();
        return json!({
            "ask": Value::Null,
            "reason": "trigger-ambiguous",
            "candidates": cands,
        });
    }
    let chosen = distinct_pages[0].2;
    let prompt = if chosen.next_ask.is_empty() {
        format!("Adopt this provisional method: {}?", chosen.title)
    } else {
        chosen.next_ask.clone()
    };
    json!({
        "ask": chosen.file,
        "title": chosen.title,
        "next_ask": chosen.next_ask,
        "reason": "trigger-hit",
        "trigger": distinct_pages[0].3,
        "prompt": prompt,
    })
}

fn append_product_ledger(vault: &Path, mut row: serde_json::Map<String, Value>) {
    let path = zones::path(vault, "90 系统文件/自动化/ask-ledger.jsonl");
    if let Some(par) = path.parent() {
        let _ = fs::create_dir_all(par);
    }
    row.entry("at".to_string()).or_insert_with(|| {
        Value::String(Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
    });
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(fh, "{}", Value::Object(row));
    }
}

fn read_product_ledger(vault: &Path) -> Vec<Value> {
    let path = zones::path(vault, "90 系统文件/自动化/ask-ledger.jsonl");
    fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter_map(|ln| serde_json::from_str::<Value>(ln).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn product_already_asked_24h(vault: &Path, filename: &str) -> bool {
    if filename.is_empty() {
        return false;
    }
    let cutoff = (Utc::now() - ChronoDuration::hours(24))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let mut asked = false;
    for row in read_product_ledger(vault) {
        let at = row.get("at").and_then(|v| v.as_str()).unwrap_or("");
        if at < cutoff.as_str() {
            continue;
        }
        if row.get("kind").and_then(|v| v.as_str()) == Some("ask")
            && row.get("ask").and_then(|v| v.as_str()) == Some(filename)
        {
            asked = true;
        }
        if row.get("kind").and_then(|v| v.as_str()) == Some("record")
            && row.get("file").and_then(|v| v.as_str()) == Some(filename)
        {
            asked = false;
        }
    }
    asked
}

pub fn cli_product(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut cmd = String::new();
    let mut query = String::new();
    let mut out_file = String::new();
    let mut file_arg = String::new();
    let mut decision = String::new();
    let mut no_skip = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--query" if i + 1 < args.len() => {
                query = args[i + 1].clone();
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_file = args[i + 1].clone();
                i += 2;
            }
            "--file" if i + 1 < args.len() => {
                file_arg = args[i + 1].clone();
                i += 2;
            }
            "--decision" if i + 1 < args.len() => {
                decision = args[i + 1].clone();
                i += 2;
            }
            "--no-skip" => {
                no_skip = true;
                i += 1;
            }
            "ask" | "coverage" | "record" | "hook" | "promote" if cmd.is_empty() => {
                cmd = args[i].clone();
                i += 1;
            }
            _ => i += 1,
        }
    }

    if cmd.is_empty() {
        eprintln!("usage: lmemory product <ask|coverage|record|hook|promote> ...");
        return 2;
    }
    let Some(v) = vault.or_else(|| vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder");
        return 2;
    };

    let catalog = load_product_catalog(&v);
    let mut rc = 0;

    let out_val = match cmd.as_str() {
        "coverage" => {
            let missing: Vec<&str> = catalog
                .iter()
                .filter(|c| c.triggers.is_empty())
                .map(|c| c.file.as_str())
                .collect();
            let ok = missing.is_empty();
            if !ok {
                rc = 1;
            }
            json!({
                "provisional_n": catalog.len(),
                "with_triggers": catalog.len() - missing.len(),
                "missing": missing,
                "ok": ok,
            })
        }
        "record" => {
            if file_arg.is_empty() || !matches!(decision.as_str(), "adopt" | "reject" | "defer") {
                eprintln!("record needs --file NAME.md --decision adopt|reject|defer");
                return 2;
            }
            let fname = Path::new(&file_arg)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or(file_arg);
            let mut row = serde_json::Map::new();
            row.insert("kind".to_string(), json!("record"));
            row.insert("file".to_string(), json!(fname.clone()));
            row.insert("decision".to_string(), json!(decision.clone()));
            row.insert("adopt".to_string(), json!(decision.clone()));
            append_product_ledger(&v, row);
            json!({
                "file": fname,
                "decision": decision,
                "active": false,
            })
        }
        "promote" => {
            if file_arg.is_empty() {
                eprintln!("promote needs --file NAME.md");
                return 2;
            }
            let mut fname = Path::new(&file_arg)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or(file_arg);
            if !fname.ends_with(".md") {
                fname.push_str(".md");
            }
            let mut last_dec: Option<String> = None;
            for r in read_product_ledger(&v).into_iter().rev() {
                if r.get("file").and_then(|x| x.as_str()) == Some(fname.as_str()) {
                    if r.get("kind").and_then(|x| x.as_str()) == Some("promote") {
                        last_dec = Some("promoted".to_string());
                        break;
                    }
                    if r.get("kind").and_then(|x| x.as_str()) == Some("record") {
                        last_dec = r.get("decision").and_then(|x| x.as_str()).map(String::from);
                        break;
                    }
                }
            }
            if last_dec.as_deref() != Some("adopt") {
                rc = 1;
                json!({
                    "file": fname,
                    "active": false,
                    "reason": "need-adopt-first",
                    "last_decision": last_dec,
                })
            } else {
                let p = zones::path(&v, "02 经验与方法/准经验").join(&fname);
                if !p.is_file() {
                    rc = 1;
                    json!({"file": fname, "active": false, "reason": "missing-page"})
                } else {
                    let raw = fs::read_to_string(&p).unwrap_or_default();
                    let (meta, _) = split_frontmatter(&raw);
                    let st = meta.get("status").cloned().unwrap_or_default();
                    if st == "active" {
                        json!({"file": fname, "active": true, "reason": "already-active"})
                    } else {
                        let today_utc = Utc::now().format("%Y-%m-%d").to_string();
                        let updated = set_frontmatter_fields(
                            &raw,
                            &[
                                ("status", "active".to_string()),
                                ("verified_at", today_utc),
                            ],
                        );
                        let _ = atomic_write(&p, updated.as_bytes());
                        let mut row = serde_json::Map::new();
                        row.insert("kind".to_string(), json!("promote"));
                        row.insert("file".to_string(), json!(fname.clone()));
                        row.insert("decision".to_string(), json!("adopt"));
                        row.insert("adopt".to_string(), json!("adopt"));
                        row.insert("active".to_string(), json!(true));
                        append_product_ledger(&v, row);
                        json!({"file": fname, "active": true, "reason": "promoted"})
                    }
                }
            }
        }
        "hook" => {
            let mut buf = String::new();
            let _ = std::io::stdin().read_to_string(&mut buf);
            let payload: Value = serde_json::from_str(&buf).unwrap_or(Value::Null);
            let prompt_s = payload
                .get("prompt")
                .or_else(|| payload.get("text"))
                .or_else(|| payload.get("content"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let mut trig = match_product_trigger(&prompt_s, &catalog);
            if let Some(ask_f) = trig.get("ask").and_then(|x| x.as_str()).map(String::from) {
                if product_already_asked_24h(&v, &ask_f) {
                    let prev_title = trig.get("title").cloned().unwrap_or(Value::Null);
                    trig = json!({
                        "ask": Value::Null,
                        "reason": "already-asked",
                        "previous": ask_f,
                        "title": prev_title,
                    });
                }
            }
            let pending_obj = json!({
                "query": prompt_s,
                "trigger": trig,
                "kind": "hook",
            });
            let pending_p = home_dir().join(".dsh-lmemory-ask-pending.json");
            let _ = atomic_write(
                &pending_p,
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&pending_obj).unwrap_or_default()
                )
                .as_bytes(),
            );
            let q500: String = prompt_s.chars().take(500).collect();
            let mut row = serde_json::Map::new();
            row.insert("kind".to_string(), json!("ask"));
            row.insert("query".to_string(), json!(q500));
            row.insert(
                "ask".to_string(),
                pending_obj["trigger"].get("ask").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "reason".to_string(),
                pending_obj["trigger"]
                    .get("reason")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            row.insert("source".to_string(), json!("hook"));
            append_product_ledger(&v, row);
            json!({"continue": true})
        }
        _ => {
            let mut trig = match_product_trigger(&query, &catalog);
            if !no_skip {
                if let Some(ask_f) = trig.get("ask").and_then(|x| x.as_str()).map(String::from) {
                    if product_already_asked_24h(&v, &ask_f) {
                        let prev_title = trig.get("title").cloned().unwrap_or(Value::Null);
                        trig = json!({
                            "ask": Value::Null,
                            "reason": "already-asked",
                            "previous": ask_f,
                            "title": prev_title,
                        });
                    }
                }
            }
            let res_obj = json!({
                "query": query,
                "trigger": trig,
            });
            let pending_p = home_dir().join(".dsh-lmemory-ask-pending.json");
            let _ = atomic_write(
                &pending_p,
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&res_obj).unwrap_or_default()
                )
                .as_bytes(),
            );
            let q500: String = query.chars().take(500).collect();
            let mut row = serde_json::Map::new();
            row.insert("kind".to_string(), json!("ask"));
            row.insert("query".to_string(), json!(q500));
            row.insert(
                "ask".to_string(),
                res_obj["trigger"].get("ask").cloned().unwrap_or(Value::Null),
            );
            row.insert(
                "reason".to_string(),
                res_obj["trigger"]
                    .get("reason")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            row.insert("adopt".to_string(), Value::Null);
            append_product_ledger(&v, row);
            res_obj
        }
    };

    let formatted = serde_json::to_string_pretty(&out_val).unwrap_or_default();
    if !out_file.is_empty() {
        let _ = atomic_write(&expand_tilde(&out_file), format!("{formatted}\n").as_bytes());
    }
    println!("{formatted}");
    rc
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*GENERIC_CORR_RE,
        &*TIME_STAMP_RE,
        &*DISTINCT_TERM_RE,
        &*CJK_RUN_RE,
        &*PENDING_CAND_ZH_RE,
        &*PENDING_CAND_EN_RE,
        &*EXP_FIELD_RE,
        &*SPLIT_PHRASE_RE,
        &*FIGURE_RE,
        &*SECRET_SHAPE_RE,
        &*LONG_RUN_RE,
        &*SKILL_STEP_RE,
        &*SKILL_WHEN_LINE_RE,
        &*USER_NAME_RE,
        &*SHA256_DIGEST_RE,
        &*UNSAFE_SLUG_RE,
        &*GUARDRAIL_PROJECT_SIGNAL_RE,
        &*GUARDRAIL_GLOBAL_SIGNAL_RE,
        &*AI_WRONG_EDIT_RE,
        &*AI_BAD_ADVICE_RE,
        &*AI_MISSING_TEST_RE,
        &*AI_PROCESS_RULE_RE,
        &*GUARDRAIL_RHETORICAL_RE,
        &*SELF_CORR_RE,
        &*MID_INTERROGATIVE_RE,
    ] {
        let _ = re.as_str();
    }
}
