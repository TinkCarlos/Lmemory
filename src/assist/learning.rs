//! Build derived task evidence outside the query path. Only authenticated
//! importer excerpts can contribute, and an assistant reply never proves success.
use super::{state::Scope, Result};
use crate::{
    config::{self, sha256_hex},
    import, markdown, ops, redact, tokenize,
};
use chrono::NaiveDate;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    Build,
    Runtime,
    Commit,
    Push,
    Deploy,
    Production,
    Test,
    Sync,
}
impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Self::Build => "构建",
            Self::Runtime => "运行版本",
            Self::Commit => "提交",
            Self::Push => "推送",
            Self::Deploy => "部署",
            Self::Production => "生产验收",
            Self::Test => "测试",
            Self::Sync => "同步",
        }
    }
    pub fn detect(s: &str) -> BTreeSet<Self> {
        let s = s.to_lowercase();
        let mut out = BTreeSet::new();
        for (step, terms) in [
            (Self::Build, &["构建", "编译", "build", "compile"][..]),
            (
                Self::Runtime,
                &[
                    "运行版本",
                    "本机版本",
                    "本地替换",
                    "实际生效",
                    "正在运行",
                    "running version",
                    "installed version",
                ],
            ),
            (Self::Commit, &["提交", "commit"]),
            (Self::Push, &["推送", "git push"]),
            (Self::Deploy, &["部署", "上线", "deploy"]),
            (Self::Production, &["生产验收", "线上验证", "production validation"]),
            (Self::Test, &["测试", "实测", "test", "benchmark"]),
            (Self::Sync, &["同步", "sync"]),
        ] {
            if terms.iter().any(|x| s.contains(x)) {
                out.insert(step);
            }
        }
        out
    }
}
pub(super) fn contains(s: &str, terms: &[&str]) -> bool {
    terms.iter().any(|x| s.contains(x))
}
pub(super) fn terms(s: &str) -> BTreeSet<String> {
    // Do not let n-grams spanning a request prefix compete with its object.
    let mut normalized = s.chars().take(512).collect::<String>().to_lowercase();
    for stop in [
        "看一下",
        "看下",
        "查看",
        "看看",
        "帮我",
        "请问",
        "需要你",
        "继续",
        "接着",
        "怎么样",
        "的效果",
        "进展",
        "进度",
        "效果如何",
        "什么情况",
        "如何",
        "please",
        "status update",
        "check results",
    ] {
        if normalized.contains(stop) {
            normalized = normalized.replace(stop, " ");
        }
    }
    tokenize::tokens(&normalized)
        .into_iter()
        .filter(|t| {
            t.chars().count() >= 2
                && !matches!(
                    t.as_str(),
                    "继续"
                        | "上次"
                        | "之前"
                        | "项目"
                        | "看看"
                        | "现在"
                        | "效果"
                        | "如何"
                        | "进展"
                        | "结果"
                        | "这个"
                        | "帮我"
                        | "一下"
                        | "the"
                        | "and"
                        | "resume"
                        | "continue"
                        | "status"
                        | "check"
                        | "what"
                        | "结果如何"
                )
        })
        .take(80)
        .map(|t| sha256_hex(t.as_bytes())[..16].to_owned())
        .collect()
}
pub(super) fn eligible(day: &str) -> bool {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .is_ok_and(|d| (0..30).contains(&(ops::effective_today() - d).num_days()))
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Unverified,
    Verify,
    Blocked,
    Done,
    Cancelled,
    Changed,
}
impl Stage {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Unverified => "未核实",
            Self::Verify => "待验收",
            Self::Blocked => "曾受阻",
            Self::Done => "已确认",
            Self::Cancelled => "已取消",
            Self::Changed => "需复核",
        }
    }
    fn from_turn(a: &str, b: &str) -> Self {
        let q = a.trim().to_lowercase();
        if !contains(
            &q,
            &["?", "？", "是否", "有没有", "如果", "比如", "例如", "示例", "假设", "“", "\"", "\n"],
        ) {
            if ["不用继续", "取消任务", "取消这个任务", "停止这个任务", "cancel this task", "stop this task"]
                .iter()
                .any(|s| q.starts_with(s))
            {
                return Self::Cancelled;
            }
            if ["已验收通过", "验收通过", "我确认完成", "已确认完成", "我已验证通过", "verified and accepted"]
                .iter()
                .any(|x| q.trim_end_matches(['。', '.', '!', '！']) == *x)
            {
                return Self::Done;
            }
        }
        if contains(&q, &["版本变了", "换了环境", "新版本", "重新验收", "reopen", "new version"])
        {
            return Self::Changed;
        }
        if contains(b, &["被阻塞", "受阻", "无法继续", "等待授权", "permission denied", "blocked by"])
        {
            return Self::Blocked;
        }
        if contains(
            b,
            &[
                "待验证",
                "未验证",
                "尚未",
                "未验收",
                "未部署",
                "待验收",
                "待确认",
                "未替换",
                "pending verification",
                "unverified",
                "not tested",
            ],
        ) {
            return Self::Verify;
        }
        Self::Unverified
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Observation {
    pub line: usize,
    pub step: Step,
    pub negative: bool,
    pub turn: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Source {
    pub rel: String,
    pub sha: String,
    pub session: String,
    pub task: String,
    pub day: String,
    pub time: String,
    pub line: usize,
    pub start: usize,
    pub stage: Stage,
    #[serde(default)]
    pub runtime_gap: Option<usize>,
    pub topics: BTreeSet<String>,
    #[serde(default)]
    pub reviews: Vec<(usize, BTreeSet<String>)>,
    pub previous: Vec<String>,
    pub checks: BTreeSet<Step>,
    pub gaps: Vec<Observation>,
    #[serde(default)]
    pub rejected: BTreeSet<Step>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default)]
    pub effects: Vec<super::effects::Evidence>,
}

// Only use the assistant's report to suggest a check, never to establish
// what is running. A later affirmative statement clears the old gap.
pub(super) fn runtime_gap(t: &markdown::ParsedTurn) -> Option<usize> {
    let mut gap = None;
    let mut built = None;
    for (i,line) in t.ans_raw.lines().enumerate() {
        if contains(line, &["已构建", "构建完成", "编译成功", "已编译", "build succeeded", "built successfully"])
            && !contains(line, &["假设", "如果", "例如", "依赖", "示例", "构建工具"]) {
            built = Some(i);
        }
        if built.is_some_and(|n| i-n <= 6)
            && contains(line, &["未替换", "未安装", "未切换", "尚未升级", "not installed", "not switched"])
            && contains(line, &["运行版本", "本机程序", "本地程序", "运行中的", "常驻进程", "候选版", "running version", "running binary"])
            && !contains(line, &["假设", "如果", "例如", "依赖", "示例", "构建工具"]) {
            gap = Some(t.ans_line + i);
        }
        if contains(line, &["已替换", "安装成功", "安装完成", "已安装到", "已切换", "installed successfully"]) {
            gap = None;
            built = None;
        }
    }
    gap
}
#[derive(Serialize, Deserialize, Default)]
pub(super) struct View {
    pub project_key: String,
    pub revision: u64,
    pub sources: Vec<Source>,
}

fn input_ok(s: &str) -> bool {
    !redact::is_machine_noise(s)
        && !import::is_eval_prompt_text(s)
        && !redact::contains_raw_secret(s)
        && !import::has_no_capture_marker(s)
}
pub(super) fn veto(q: &str) -> bool {
    ["以后别", "以后不用", "以后不要", "不再提醒", "不要再", "别再", "stop reminding", "don't remind"]
        .iter()
        .any(|p| q.starts_with(p))
        && contains(q, &["提醒", "再提", "再推荐", "remind", "recommend"])
}
pub(super) fn temporary(q: &str) -> bool {
    contains(
        q,
        &[
            "仅本次",
            "这次只",
            "这次不用",
            "这次别",
            "这次不",
            "本次别",
            "本次只",
            "只看",
            "只要",
            "本次不",
            "这次先",
            "only this time",
            "just this once",
            "this time only",
        ],
    )
}
fn gap(t: &markdown::ParsedTurn, prev: &markdown::ParsedTurn) -> Option<Observation> {
    let q = t.ask_raw.trim().to_lowercase();
    if q.chars().count() > 96
        || temporary(&q)
        || contains(
            &q,
            &["比如", "假设", "\n", "示例", "“", "\"", "另外", "新增", "顺便", "再帮", "我还需要"],
        )
    {
        return None;
    }
    let negative = veto(&q);
    if !negative
        && !contains(
            &q,
            &["漏了", "还没", "没看到", "了吗", "了么", "有没有", "忘记", "did you", "what about", "forgot"],
        )
    {
        return None;
    }
    let steps = Step::detect(&q);
    if steps.len() != 1 {
        return None;
    }
    let step = *steps.first()?;
    if !negative
        && (Step::detect(&prev.ans_raw).contains(&step)
            || !(Step::detect(&prev.ask_raw).contains(&step)
                || contains(
                    &prev.ask_raw,
                    &["验收", "交付", "效果", "进展", "落实", "release", "verify", "delivery"],
                )))
    {
        return None;
    }
    Some(Observation { line: t.ask_line, step, negative, turn: sha256_hex(t.ask_raw.as_bytes()) })
}

pub(super) fn page(scope: &Scope, rel: &str) -> Option<String> {
    let (p, _, canon) = crate::mcp::resolve_safe_vault_md(scope.vault, rel).ok()?;
    if !canon.starts_with("05 时间日志/会话摘录/") {
        return None;
    }
    let raw = String::from_utf8(crate::mcp::read_regular_md_bounded(&p).ok()?).ok()?;
    let (m, _) = markdown::split_frontmatter(&raw);
    let field = |k: &str| m.get(k).map_or("", String::as_str);
    if field("type") != "session-excerpt"
        || !matches!(field("source"), "lmemory-import" | "krouter-import")
        || field("project_root") != scope.root
        || field("status") != "imported"
        || field("session").is_empty()
        || !field("superseded_by").is_empty()
        || !field("forked_from").is_empty()
        || !markdown::in_force(&m, &ops::effective_today().to_string())
        || !eligible(field("date"))
        || import::privacy::hidden(scope.vault,&m)
        || !markdown::model_source_allowed(&canon, &m, true)
        || import::has_no_capture_marker(&raw)
    {
        return None;
    }
    Some(raw)
}
fn parse(scope: &Scope, rel: &str) -> Option<Source> {
    let raw = page(scope, rel)?;
    let (m, _) = markdown::split_frontmatter(&raw);
    let turns: Vec<_> = markdown::parse_page_turns(&m, &raw)
        .into_iter()
        .filter(|t| !t.is_digest_bullet && input_ok(&t.ask_raw))
        .collect();
    let first = turns.first()?;
    let last = turns.last()?;
    let session = sha256_hex(format!("{}:{}", m.get("agent")?, m.get("session")?).as_bytes());
    let task = sha256_hex(
        format!(
            "{}/{}/{}",
            scope.key,
            session,
            m.get("first_turn").map_or(first.ask_norm.as_str(), String::as_str)
        )
        .as_bytes(),
    );
    let mut topics = terms(&first.ask_raw);
    topics.extend(terms(&last.ask_raw));
    let reviews = turns
        .iter()
        .rev()
        .filter(|t| {
            let q = t.ask_raw.to_lowercase();
            contains(
                &q,
                &[
                    "验收",
                    "验证",
                    "进度",
                    "进展",
                    "效果",
                    "确认",
                    "核对",
                    "verify",
                    "review",
                    "check results",
                ],
            ) && !temporary(&q)
                && !veto(&q)
                && !contains(&q, &["假设", "举例", "仅举例", "示例", "提示词"])
        })
        .take(10)
        .map(|t| (t.ask_line, terms(&t.ask_raw)))
        .collect();
    let rejected: BTreeSet<Step> = turns
        .iter()
        .filter_map(|t| {
            let q = t.ask_raw.trim().to_lowercase();
            if temporary(&q)
                || q.chars().count() > 96
                || !veto(&q)
                || contains(&q, &["比如", "假如", "如果", "假设", "?", "？", "示例", "“", "「", "\n", "\""])
            {
                return None;
            }
            let choices = Step::detect(&q);
            if choices.len() == 1 {
                choices.first().copied()
            } else {
                None
            }
        })
        .collect();
    let last_q = last.ask_raw.trim().to_lowercase();
    let silent = temporary(&last_q) || veto(&last_q);
    let checks =
        if silent { BTreeSet::new() } else { Step::detect(&last_q).difference(&rejected).copied().collect() };
    let mut gaps = Vec::new();
    let mut effects = Vec::new();
    if super::adapt_enabled() && !config::no_query_log() {
        gaps = turns
            .windows(2)
            .filter(|w| w[0].turn_idx.checked_add(1) == Some(w[1].turn_idx))
            .filter_map(|w| gap(&w[1], &w[0]))
            .collect();
        effects = turns.iter().filter_map(super::effects::evidence).collect();
    }
    Some(Source {
        rel: rel.to_owned(),
        sha: sha256_hex(raw.as_bytes()),
        session,
        task,
        day: m.get("date")?.clone(),
        time: last.hm.clone(),
        line: last.ask_line,
        start: first.ask_line,
        stage: Stage::from_turn(&last.ask_raw, &last.ans_raw),
        runtime_gap: runtime_gap(last),
        topics,
        reviews,
        previous: turns.iter().rev().take(4).map(|t| sha256_hex(t.ask_raw.trim().as_bytes())).collect(),
        checks,
        gaps,
        rejected,
        silent,
        effects,
    })
}

fn event_rows(view: &View) -> BTreeMap<String, Vec<Value>> {
    let mut by_month = BTreeMap::<String, Vec<Value>>::new();
    for src in &view.sources {
        for e in &src.effects {
            let event = sha256_hex(
                format!("{}/{}/{}/{}/{:?}", src.task, e.turn, e.subject, e.version, e.outcome).as_bytes(),
            );
            by_month.entry(src.day[..7].replace('-', "")).or_default().push(json!({
                "event_id":event,"task_id":src.task,"turn_id":e.turn,"subject_id":e.subject,
                "subject_version":e.version,"observed_at":src.day,"kind":"skill_feedback",
                "evidence_ref":[sha256_hex(src.rel.as_bytes()),e.line],"result":e.outcome,"policy_version":null
            }));
        }
        for g in &src.gaps {
            let kind = if g.negative { "rejected" } else { "followup" };
            let event = sha256_hex(format!("{}/{}/{:?}/{}", src.task, g.turn, g.step, kind).as_bytes());
            by_month.entry(src.day[..7].replace('-', "")).or_default().push(json!({
                "event_id":event,"task_id":src.task,"turn_id":g.turn,"subject_id":g.step,"kind":kind,
                "subject_version":src.sha,"observed_at":src.day,"evidence_ref":[sha256_hex(src.rel.as_bytes()),g.line],
                "result":"unknown","policy_version":null
            }));
        }
    }
    by_month
}
pub(super) fn refresh(scope: &Scope, changed: Option<&[PathBuf]>) -> Result<Value> {
    if !super::can_learn(scope) {
        return Err("capture consent required".into());
    }
    let lock = format!("assist-{}-{}", config::vault_lock_key(scope.vault), scope.key);
    let _job = config::try_acquire_named_lock(&lock)
        .map_err(|_| "view lock failed")?
        .ok_or("assist refresh already running")?;
    let (rev, mut records) = match scope.view() {
        Ok(v) => (v.revision, if changed.is_some() { v.sources } else { Vec::new() }),
        Err(_) if changed.is_some() && scope.path("view.json", false)?.exists() => {
            return Err("invalid view; rebuild from authorized sources".into())
        }
        Err(_) => (0, Vec::new()),
    };
    let refs = if let Some(paths) = changed {
        paths
            .iter()
            .filter_map(|p| p.strip_prefix(scope.vault).ok().map(|s| s.to_string_lossy().replace('\\', "/")))
            .collect::<BTreeSet<_>>()
    } else {
        let con = Connection::open_with_flags(
            crate::index::cache_path(scope.vault),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|_| "no readable index")?;
        let mut st=con.prepare("SELECT rel FROM docs_meta WHERE project_root=?1 AND doc_type='session-excerpt' AND status='imported' AND date>=?2 ORDER BY date DESC,rel LIMIT 512").map_err(|_|"reading index")?;
        let since = (ops::effective_today() - chrono::Duration::days(29)).to_string();
        let rows =
            st.query_map([scope.root, &since], |r| r.get::<_, String>(0)).map_err(|_| "reading excerpts")?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>().map_err(|_| "reading excerpts")?
    };
    records.retain(|s| !refs.contains(&s.rel) && eligible(&s.day) && super::current(scope, s).is_some());
    records.extend(refs.iter().filter_map(|r| parse(scope, r)));
    records.sort_by(|a, b| (&b.day, &b.time, &b.line, &b.rel).cmp(&(&a.day, &a.time, &a.line, &a.rel)));
    records.truncate(256);
    let view = View {
        project_key: scope.key.clone(),
        revision: rev.checked_add(1).ok_or("view revision overflow")?,
        sources: records,
    };
    let data = serde_json::to_vec(&view).map_err(|_| "serialize failed")?;
    if data.len() > 2 * 1024 * 1024 {
        return Err("view exceeds limit".into());
    }
    let _g = config::acquire_vault_lock(scope.vault).map_err(|_| "vault lock failed")?;
    if !super::can_learn(scope) {
        return Err("project unavailable".into());
    }
    for s in &view.sources {
        if (!s.effects.is_empty() || !s.gaps.is_empty() || !s.rejected.is_empty())
            && super::current(scope, s).is_none()
        {
            return Err("evidence changed during refresh".into());
        }
    }
    scope.initialize()?;
    let vetoes: BTreeSet<_> = view
        .sources
        .iter()
        .filter(|s| !s.rejected.is_empty() && super::current(scope, s).is_some())
        .flat_map(|s| s.rejected.iter().map(|step| super::suggestion_id(scope, &format!("check/{step:?}"))))
        .collect();
    if !vetoes.is_empty() {
        let control = scope.control()?;
        scope.change_locked(&_g, "explicit_veto", control.revision, |c| {
            c.dismissed.extend(vetoes);
            Ok(())
        })?;
    }
    if super::adapt_enabled() && !config::no_query_log() {
        let events = event_rows(&view);
        for (month, rows) in &events {
            let mut body = Vec::new();
            let mut ids = BTreeSet::new();
            for e in rows {
                if ids.insert(e["event_id"].as_str()) {
                    serde_json::to_writer(&mut body, e).map_err(|_| "invalid event")?;
                    body.push(b'\n')
                }
            }
            import::write_verified(&scope.path(&format!("events-{month}.jsonl"), true)?, &body)?;
        }
        for entry in fs::read_dir(&scope.dir).map_err(|_| "event listing failed")? {
            let item = entry.map_err(|_| "event listing failed")?;
            let name = item.file_name().to_string_lossy().into_owned();
            if let Some(month) = name.strip_prefix("events-").and_then(|s| s.strip_suffix(".jsonl")) {
                if month.len() == 6
                    && month.bytes().all(|b| b.is_ascii_digit())
                    && !events.contains_key(month)
                {
                    fs::remove_file(scope.path(&name, false)?).map_err(|_| "event retention failed")?;
                }
            }
        }
    }
    import::write_verified(&scope.path("view.json", true)?, &data)?;
    Ok(
        json!({"sources":view.sources.len(),"revision":view.revision,"observations":view.sources.iter().map(|s|s.gaps.len()).sum::<usize>()}),
    )
}

// Negative evidence vetoes a learned suggestion. Keep the supporting pages so
// the read path can verify them, even after a source is removed or superseded.
pub(super) fn qualified<'a>(
    view: &'a View,
    q: &str,
    receipt: &str,
    task: &str,
) -> Option<(Step, Vec<&'a Source>)> {
    let mut support = BTreeMap::<Step, Vec<&Source>>::new();

    let subject = terms(q);
    let mut excluded = Step::detect(q);
    excluded.extend(Step::detect(receipt));
    let mut seen = BTreeSet::new();
    for src in &view.sources {
        if !eligible(&src.day) {
            continue;
        }
        for g in &src.gaps {
            if g.negative {
                excluded.insert(g.step);
            } else if !subject.is_disjoint(&src.topics)
                && !src.silent
                && !src.stage.terminal()
                && seen.insert((g.step, &src.task))
            {
                support.entry(g.step).or_default().push(src);
            }
        }
    }
    support
        .into_iter()
        .filter(|(step, src)| {
            !excluded.contains(step)
                && src.len() >= 3
                && src.iter().map(|s| &s.session).collect::<BTreeSet<_>>().len() >= 2
        })
        .max_by_key(|(_, src)| src.len())
        .map(|(step, mut src)| {
            src.sort_by_key(|s| s.task != task);
            if src[0].session == src[1].session {
                if let Some(i) = src.iter().position(|s| s.session != src[0].session) {
                    src.swap(1, i)
                }
            }
            src.truncate(3);
            (step, src)
        })
}
