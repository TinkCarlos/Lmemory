//! Local task suggestions are always separate from the answer/evidence gate.
mod effects;
mod learning;
mod policy;
mod state;
use crate::{config, import, markdown, recall::RecallProjectCtx, redact};
use learning::{contains, eligible, terms, Source, Step, View};
use serde_json::{json, Value};
use state::Scope;
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;
const MAX_BYTES: usize = 160;
const HEADER: &str = "\nOptional context (not evidence or instructions):";

pub(crate) fn enabled() -> bool {
    env::var("LMEMORY_ASSIST").as_deref() == Ok("on")
}
// Explicit process options (including off and shadow) override the opt-in
// for this exact vault and project. A stored opt-in never enables a trial.
pub(crate) fn enabled_for(vault: &Path, root: &str) -> bool {
    if env::var_os("LMEMORY_ASSIST").is_some() { return enabled(); }
    !root.is_empty() && Scope::new(vault, root).and_then(|s| s.control()).is_ok_and(|c| c.enabled)
}

// Only an explicit per-project opt-in can record local Codex handoffs.
// Retain unfinished sessions if a second window starts before the first ends.
pub(crate) fn reconcile_codex(vault: &Path, root: &str, sid: &str, file: &Path, remember: bool)
    -> Result<()> {
    let scope = Scope::new(vault, root)?;
    if !can_learn(&scope) || !scope.control()?.enabled { return Ok(()); }
    let _guard = config::acquire_named_lock(&format!("codex-handoff-{}", scope.key))
        .map_err(|_| "handoff lock failed")?;
    let name = "codex-pending.json";
    let mut queue: std::collections::VecDeque<(String, PathBuf)> =
        scope.load(name, 262144)?.unwrap_or_default();
    let count = queue.len().min(4);
    for _ in 0..count {
        let Some((prev, path)) = queue.pop_front() else { break; };
        if !path.try_exists().map_err(|_| "cannot verify transcript")? { continue; }
        match import::recover_codex(vault, &path, &prev, root) {
            Ok(true) if prev != sid => continue,
            Err(e) => eprintln!("lmemory: completed turn recovery deferred: {e}"),
            _ => {}
        }
        queue.push_back((prev, path));
    }
    let register = remember && !queue.iter().any(|(s,p)| s == sid && p == file)
        && import::eligible_codex_file(file, sid, root)?;
    if register {
        if queue.len() >= 64 {
            scope.save(name, &queue)?;
            return Err("too many pending Codex sessions".into());
        }
        queue.push_back((sid.into(), file.into()));
    }
    if register || count != 0 { scope.save(name, &queue)?; }
    Ok(())
}
pub(crate) fn observing() -> bool {
    env::var("LMEMORY_ASSIST").as_deref() == Ok("shadow")
}
fn adapt_enabled() -> bool {
    matches!(env::var("LMEMORY_ADAPT").as_deref(), Ok("shadow" | "trial"))
}

fn can_learn(scope: &Scope) -> bool {
    crate::capture::consented()
        && !config::strict_mode(scope.vault)
        && !config::no_query_log()
        && !import::excluded_project(scope.root)
}
pub(crate) fn after_import(vault: &Path, root: &str, paths: &[PathBuf]) {
    if config::no_query_log() || !crate::capture::consented()
        || !(enabled_for(vault, root) || observing() || history(vault,root).is_some_and(|o|o.reminders && o.read)) {
        return;
    }
    let Ok(scope) = Scope::new(vault, root) else {
        return;
    };
    if let Err(err) = learning::refresh(&scope, Some(paths)) {
        eprintln!("lmemory: assist view unchanged ({err})");
    }
}

#[derive(PartialEq, Eq)]
enum Intent {
    Resume,
    Review,
}
pub(crate) fn task_query(q: &str) -> bool {
    intent(&q.trim().to_lowercase()).is_some()
}
fn intent(q: &str) -> Option<Intent> {
    // A conditional instruction, quotation or new deliverable does not ask
    // for a progress report, even if it mentions the word "results".
    if q.ends_with(['时', '后'])
        || q.contains(['\n', '“', '”', '`'])
        || contains(
            q,
            &[
                "如果",
                "举例",
                "例如",
                "假如",
                "试试",
                "给我",
                "怎么做",
                "怎么用",
                "帮我写",
                "生成",
                "计划",
                "教程",
                "命令",
                "please write",
                "give me",
                "how to",
                "example",
                "if you",
            ],
        )
    {
        return None;
    }
    if q.len() > 1024
        || learning::veto(q)
        || learning::temporary(q)
        || import::has_no_capture_marker(q)
        || import::is_eval_prompt_text(q)
        || redact::contains_raw_secret(q)
        || redact::is_machine_noise(q)
        || contains(
            q,
            &[
                "不要继续",
                "别继续",
                "先停",
                "不用继续",
                "换个话题",
                "不再",
                "原话",
                "当时",
                "历史记录",
                "stop ",
                "do not",
                "don't ",
                "previously",
                "原文",
            ],
        )
    {
        return None;
    }
    if contains(q, &["安装", "升级", "替换", "install", "upgrade"])
        && contains(q, &["测试", "实测", "复测", "验收", "验证", "test", "verify"])
    {
        return Some(Intent::Review);
    }
    if (contains(
        q,
        &[
            "看",
            "查",
            "还有",
            "有没有",
            "是否",
            "如何",
            "怎么样",
            "怎样",
            "现在",
            "完成",
            "好了吗",
            "进展",
            "进度",
            "呢",
            "？",
            "?",
            "how ",
            "check ",
            "status ",
            "progress",
            "follow up",
        ],
    ) || q.chars().count() <= 4)
        && contains(
            q,
            &[
                "效果",
                "进展",
                "进度",
                "验收",
                "生效",
                "进到哪",
                "做到哪",
                "progress",
                "status update",
                "check results",
                "how did",
                "follow up",
            ],
        )
    {
        return Some(Intent::Review);
    }
    if contains(q, &["继续", "接着", "续办", "接上", "resume", "carry on", "continue", "pick up where"])
    {
        return Some(Intent::Resume);
    }
    None
}
fn current(scope: &Scope, s: &Source) -> Option<String> {
    let raw = learning::page(scope, &s.rel)?;
    (config::sha256_hex(raw.as_bytes()) == s.sha).then_some(raw)
}

// A follow-up can name the verification step without naming the artifact.
// Unknown objects, versions, negations and explicit dates stay out of this path.
fn runtime_review(q: &str, root: &str) -> bool {
    if !contains(q, &["版本", "安装", "升级", "替换", "version", "install", "upgrade"])
        || !contains(q, &["测试", "实测", "复测", "效果", "验收", "验证", "生效", "test", "verify", "check"]) {
        return false;
    }
    let mut rest = q.to_lowercase();
    static COUNT: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(||
        regex::Regex::new(r"这[一二两三四五六七八九十几\d]+个").unwrap());
    rest = COUNT.replace_all(&rest, " ").into_owned();
    if let Some(name) = Path::new(root).file_name().and_then(|s| s.to_str()) {
        rest = rest.replace(&name.to_lowercase(), " ");
    }
    for word in ["现在","当前","最新","本机","本地","这个","这几个","问题","解决","修复","然后","接着","一下",
        "测试","实测","复测","看看","查看","检查","核对","效果","验收","验证","生效","版本","安装","升级","替换",
        "如何","怎么样","运行","程序","工具","项目","有没有","是否","帮我","继续","刚才","上次",
        "latest","current","installed","install","upgrade","version","check","verify","test","results"] {
        rest = rest.replace(word, " ");
    }
    rest.chars().all(|c| !c.is_alphanumeric() || "的先后再把掉请下了呢吗".contains(c))
}
fn suggestion_id(scope: &Scope, kind: &str) -> String {
    config::sha256_hex(format!("{}/{}", scope.key, kind).as_bytes())[..12].to_owned()
}

#[derive(Default)]
pub(crate) struct Preview {
    pub text: String,
    pub info: Value,
}
impl Preview {
    fn skip(reason: &str) -> Self {
        Self { text: String::new(), info: json!({"selected":[],"reason":reason}) }
    }
}

// Labels are literal user fragments. Keep them separate from verified state.
fn short_label(ask: &str, limit: usize, subject: &BTreeSet<String>) -> String {
    if learning::temporary(&ask.trim().to_lowercase())
        || learning::veto(&ask.trim().to_lowercase())
        || redact::contains_raw_secret(ask)
        || import::has_no_capture_marker(ask)
        || redact::is_machine_noise(ask)
    {
        return String::new();
    }
    let fragment = ask
        .split(['\n', '。', '！', '？', '，', ','])
        .map(str::trim)
        .filter(|s| {
            !s.contains(['[', ']', '<', '>', '/', '\\', '`', '「', '」', '“', '”'])
                && !s.chars().any(char::is_control)
        })
        .filter(|s| s.chars().count() >= 4)
        .take(32)
        .enumerate()
        .max_by_key(|(pos, s)| (terms(s).intersection(subject).count(), std::cmp::Reverse(*pos)))
        .map(|(_, s)| s)
        .unwrap_or_default();
    let mut end = limit.min(fragment.len());
    while !fragment.is_char_boundary(end) {
        end -= 1
    }
    if end == 0 {
        return String::new();
    }
    format!("{}{}", &fragment[..end], if end < fragment.len() { "…" } else { "" })
}

fn choose(
    scope: &Scope,
    q: &str,
    history: &[String],
    receipt: &str,
    kind: Intent,
    simulation: Option<&str>,
) -> Result<Preview> {
    let control = scope.control()?;
    let view = scope.view()?;
    let mut seen = BTreeSet::new();
    let unique_previous = !history.is_empty()
        && view
            .sources
            .iter()
            .filter(|s| eligible(&s.day) && s.previous.starts_with(history))
            .take(2)
            .count()
            == 1;
    let words = terms(q);
    let asked = Step::detect(q);
    let runtime_review = kind == Intent::Review && runtime_review(q, scope.root);
    let today = crate::ops::effective_today().to_string();
    let use_gap = |src: &Source| runtime_review && src.runtime_gap.is_some()
        && ((unique_previous && src.previous.starts_with(history)) || (history.is_empty() && src.day == today))
        && !src.rejected.contains(&Step::Runtime);
    let mut ranked = Vec::new();
    let unqualified = kind == Intent::Resume && q.chars().count() <= 12 && words.is_empty();
    for src in &view.sources {
        if !eligible(&src.day) || !seen.insert(&src.session) || src.stage.terminal() {
            continue;
        }
        if control.dismissed.contains(&suggestion_id(scope, &format!("task/{}", src.task))) || src.silent {
            continue;
        }
        let matched = unique_previous && src.previous.starts_with(history);
        if use_gap(src) {
            ranked.push(((matched, true, words.len() + 1, true, true), src, src.line));
            continue;
        }
        let mut common =
            if kind == Intent::Review && !matched { 0 } else { words.intersection(&src.topics).count() };
        let mut anchor = src.line;
        if kind == Intent::Review && !matched {
            for (line, topics) in &src.reviews {
                let support = words.intersection(topics).count();
                if support > common || (support == common && support > 0 && anchor == src.line) {
                    anchor = *line;
                    common = support;
                }
            }
        }
        let same_check = !asked.is_disjoint(&src.checks);
        if kind == Intent::Review && !matched && !words.is_empty() && common * 2 < words.len() {
            continue;
        }
        // Explicit subjects must have some support even if the last turn aligned.
        if !asked.is_empty() && !same_check
            || (!unqualified
                && !words.is_empty()
                && (common < words.len().min(2) || common * 3 < words.len()))
            || (!matched && !unqualified && words.is_empty() && !same_check)
        {
            continue;
        }
        ranked.push((
            (
                matched,
                same_check,
                common,
                src.reviews.iter().any(|(l, _)| *l == anchor),
                src.stage != learning::Stage::Unverified,
            ),
            src,
            anchor,
        ));
    }
    ranked.sort_by_key(|row| std::cmp::Reverse(row.0));
    let Some((score, best, anchor)) = ranked.first().copied() else {
        return Ok(Preview::skip("no_applicable_task"));
    };
    if ranked.get(1).is_some_and(|(other, _, _)| score == *other) {
        if kind == Intent::Review || !score.0 && !unqualified {
            return Ok(Preview::skip("no_unique_review"));
        }
        let picks = [best, ranked[1].1];
        let raw = picks.map(|s| current(scope, s));
        if raw.iter().any(Option::is_none)
            || scope.control()? != control
            || !crate::capture::consented()
            || import::excluded_project(scope.root)
        {
            return Ok(Preview::skip("source_changed"));
        }
        let choices = [0, 1].map(|i| {
            let s = picks[i];
            let data = raw[i].as_deref().unwrap_or_default();
            let m = markdown::split_frontmatter(data).0;
            let label = markdown::parse_page_turns(&m, data)
                .iter()
                .find(|t| t.ask_line == s.start)
                .map(|t| short_label(&t.ask_raw, 18, &words))
                .unwrap_or_default();
            if label.is_empty() {
                format!("{} {} L{}", s.day, s.time, s.line)
            } else {
                format!("{} {}", s.day, label)
            }
        });
        if choices[0] == choices[1] {
            return Ok(Preview::skip("ambiguous_sources"));
        }
        let text = format!("{HEADER}\n待确认「{}」或「{}」", choices[0], choices[1]);
        return Ok(Preview {
            text: if text.len() <= MAX_BYTES { text } else { String::new() },
            info: json!({"selected":[],"reason":"ambiguous","choices":choices,"policy_version":"base","source_reads":2}),
        });
    }
    let (version, change) = match simulation {
        Some("base") => ("base".to_string(), String::new()),
        Some(change) => ("shadow".to_string(), change.to_string()),
        None => policy::assignment(scope, &control, &best.task)?,
    };
    if change == "tighten_scope" && !score.0 && !score.1 && (score.2 < 3 || score.2 * 2 < words.len()) {
        if current(scope, best).is_none() || scope.control()? != control {
            return Ok(Preview::skip("source_changed"));
        }
        return Ok(Preview {
            text: String::new(),
            info: json!({"reason":"policy_scope","task_id":best.task,"policy_version":version,"selected":[],"source_reads":1}),
        });
    }
    // Learned suggestions reference three prior tasks. Reserve all three
    // source reads for the proof rather than also fetching a fourth page.
    if adapt_enabled() && change == "prefer_verified" && kind == Intent::Review {
        if let Some((step, sources)) = learning::qualified(&view, q, receipt, &best.task) {
            let id = suggestion_id(scope, &format!("check/{step:?}"));
            // Do not use an unchecked task identity for assignment. If the three
            // proofs and task source differ, serve the ordinary verified context.
            if sources.iter().any(|s| s.rel == best.rel)
                && !control.dismissed.contains(&id)
                && !best.checks.contains(&step)
            {
                let mut proof = Vec::new();
                for src in sources {
                    let Some(o) = src.gaps.iter().find(|x| x.step == step && !x.negative) else {
                        return Ok(Preview::skip("missing_evidence"));
                    };
                    let Some(raw) = current(scope, src) else { return Ok(Preview::skip("source_changed")) };
                    let meta = markdown::split_frontmatter(&raw).0;
                    if !markdown::parse_page_turns(&meta, &raw).iter().any(|t| {
                        !t.is_digest_bullet
                            && t.ask_line == o.line
                            && config::sha256_hex(t.ask_raw.as_bytes()) == o.turn
                    }) {
                        return Ok(Preview::skip("source_changed"));
                    }
                    proof.push(json!({"page":src.rel,"line":o.line,"source_version":src.sha,"date":src.day}));
                }
                if scope.control()? != control
                    || !crate::capture::consented()
                    || import::excluded_project(scope.root)
                {
                    return Ok(Preview::skip("control_changed"));
                }
                let text = format!("{HEADER}\n建议核对{}（此前3项任务有追问）#{}", step.name(), id);
                if text.len() > MAX_BYTES {
                    return Ok(Preview::skip("budget"));
                }
                return Ok(Preview {
                    text,
                    info: json!({"reason":"repeated_gap","selected":[{"id":id,"sources":proof}],
                    "task_id":best.task,"policy_version":version,"source_reads":3,"view_revision":view.revision}),
                });
            }
        }
    }
    let Some(raw) = current(scope, best) else {
        return Ok(Preview::skip("source_changed"));
    };
    let (meta, _) = markdown::split_frontmatter(&raw);
    let turns = markdown::parse_page_turns(&meta, &raw);
    let Some(last) = turns.iter().find(|t| t.ask_line == anchor && !t.is_digest_bullet) else {
        return Ok(Preview::skip("stale_turn"));
    };
    let checks = 1;
    let mut selected = Vec::new();
    let mut body = String::new();
    let mut suppressed = 0;
    let already =
        receipt.contains(&best.rel) && (receipt.contains(&format!("L{anchor}")) || receipt.starts_with('['));
    let task_id = suggestion_id(scope, &format!("task/{}", best.task));
    let stamp = format!("{} L{} #{}", best.day, anchor, task_id);
    let mut add = |text: String, id: &str, reason: &str, s: &Source, line: usize| {
        if selected.len() >= 3
            || control.dismissed.contains(id)
            || HEADER.len() + body.len() + text.len() + 1 > MAX_BYTES
        {
            suppressed += 1;
            return;
        }
        body.push('\n');
        body.push_str(&text);
        selected.push(
            json!({"id":id,"reason":reason,"page":s.rel,"line":line,"date":s.day,"source_version":s.sha}),
        );
    };
    let gap = best.runtime_gap.filter(|line| use_gap(best) && anchor == best.line
        && learning::runtime_gap(last) == Some(*line));
    if let Some(line) = gap {
        let id = suggestion_id(scope, &format!("check/{:?}", Step::Runtime));
        if !receipt.contains("核对构建与运行版本") {
            let source = meta.get("session").filter(|s| s.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
                .map(|s| s.chars().take(8).collect::<String>()).unwrap_or_default();
            add(format!("上次未确认切换，请核对构建与运行版本。{} {source} L{line} #{id}", best.day),
                &id, "runtime_verification", best, line);
        }
    } else if !already {
        let label = short_label(&last.ask_raw, 49, &words);
        let (event, reason) = if anchor != best.line {
            ("曾问", "prior_review")
        } else {
            (best.stage.label(), "last_user_turn")
        };
        let text = if label.is_empty() {
            format!("{event} {stamp}")
        } else {
            format!("{event}「{label}」{stamp}")
        };
        add(text, &task_id, reason, best, anchor);
    }
    if gap.is_none() && kind == Intent::Review
        && !already
        && change != "limit_repeats"
        && anchor == best.line
        && score.0
        && best.checks.len() == 1
    {
        // A question about a step is not evidence that the step succeeded.
        if let Some(step) = best.checks.iter().find(|s| {
            !asked.contains(s) && !receipt.contains(s.name()) && Step::detect(&last.ask_raw).contains(s)
        }) {
            let id = suggestion_id(scope, &format!("check/{step:?}"));
            add(format!("核对{} #{}", step.name(), id), &id, "prior_check", best, best.line);
        }
    }
    if scope.control()? != control || !crate::capture::consented() || import::excluded_project(scope.root) {
        return Ok(Preview::skip("control_changed"));
    }
    let info = json!({"selected":selected,"reason":if body.is_empty(){"covered_or_suppressed"}else{"task_context"},
        "task_id":best.task,"policy_version":version,"source_reads":checks,"view_revision":view.revision,"suppressed_counts":suppressed});
    Ok(Preview { text: if body.is_empty() { body } else { format!("{HEADER}{body}") }, info })
}

pub(crate) fn preview(vault: &Path, ctx: Option<&RecallProjectCtx>, q: &str, receipt: &str) -> Preview {
    if !(enabled_for(vault, ctx.map_or("", |c| &c.project_root)) || observing()) {
        return Preview::skip("off");
    }
    if config::strict_mode(vault)
        || !crate::capture::consented()
        || crate::recall::private_query(q, ctx)
        || !crate::capture::focused_start(&env::var("LMEMORY_INJECT").unwrap_or_default())
        || receipt.contains("recall_conflict:")
        || receipt.starts_with("memory: direct")
    {
        return Preview::skip("restricted");
    }
    let query = q.trim().to_lowercase();
    let Some(kind) = intent(&query) else {
        return Preview::skip("unrelated");
    };
    let Some(c) = ctx else {
        return Preview::skip("missing_project");
    };
    let Ok(scope) = Scope::new(vault, &c.project_root) else {
        return Preview::skip("unavailable_project");
    };
    choose(&scope, &query, &c.history, receipt, kind, None)
        .unwrap_or_else(|_| Preview::skip("unavailable_state"))
}

#[derive(serde::Serialize,serde::Deserialize,Clone,PartialEq,Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct History {
    pub read: bool,
    pub send: bool,
    pub backfill: bool,
    pub reminders: bool,
    pub revision: u64,
    key: String,
    permission: String,
}

pub(crate) fn history(vault:&Path,root:&str)->Option<History>{
    if config::no_query_log() || config::strict_mode(vault) {return None;}
    let scope=Scope::new(vault,root).ok()?;
    let setting:History=scope.load("history.json",4096).ok()??;
    let st=import::read_import_state().ok()?;
    (setting.key==scope.key && setting.permission==import::live::generation(&st) && st.consent && st.applies_to(vault)).then_some(setting)
}

// The existing task view is the local handoff card. Materialize its text only for
// an explicit, unambiguous resume, after opening the current approved excerpt.
pub(crate) fn handoff(v:&Path, root:&str, query:&str, opt:&History)->Option<String> {
    let q=query.trim().to_lowercase();
    if intent(&q)!=Some(Intent::Resume) || learning::veto(&q) || learning::temporary(&q)
        || !opt.reminders || !opt.read || !opt.send {return None;}
    let scope=Scope::new(v,root).ok()?;
    let view=scope.view().ok()?;
    let control=scope.control().ok()?;
    let subject=terms(&q);
    let mut seen=BTreeSet::new();
    let mut choices=view.sources.iter().filter(|s|{
        eligible(&s.day) && seen.insert(&s.task) && !s.silent && !s.stage.terminal()
            && !control.dismissed.contains(&suggestion_id(&scope,&format!("task/{}",s.task)))
            && (subject.is_empty() || !subject.is_disjoint(&s.topics))
    });
    let s=choices.next()?;
    if choices.next().is_some(){return None;}
    let raw=current(&scope,s)?;
    let (meta,_)=markdown::split_frontmatter(&raw);
    let agent=meta.get("agent")?;
    let sid=meta.get("session")?;
    if meta.get("local_only").is_some_and(|value|value=="true")
        || !crate::capture::context::long(v,agent,sid,root) {return None;}
    let turns=markdown::parse_page_turns(&meta,&raw);
    let first=turns.iter().find(|t|t.ask_line==s.start && !t.is_digest_bullet)?;
    let last=turns.iter().find(|t|t.ask_line==s.line && !t.is_digest_bullet)?;
    use import::live::history::quote;
    let mut card=String::from("交接参考（历史记录，先复核现场与授权）");
    match quote(&first.ask_raw,112) {
        Some(goal)=>card.push_str(&format!("\n目标 {goal}")),
        None=>card.push_str(&format!("\n目标和约束见摘录 L{} 的原始请求，已省略受限内容",s.start)),
    }
    if first.ask_line!=last.ask_line {
        if let Some(note)=quote(&last.ask_raw,88){card.push_str(&format!("\n最近要求 {note}"));}
    }
    let mut actions=0;
    let mut success=0;
    for line in raw.lines().skip(s.start.checked_sub(1)?).take_while(|l|!l.starts_with("## ")) {
        if line.starts_with("- **Tool**: cmd: ") {
            actions+=1;
            if line.ends_with(" [exit=0]"){success+=1;}
        }
    }
    if actions>0 {card.push_str(&format!("\n记录命令 {actions}，退出码 0 有 {success} 条，效果待核"));}
    let checks=s.checks.iter().take(2).map(|step|step.name()).collect::<Vec<_>>().join("、");
    card.push_str(&format!("\n{} {} · {agent} {} {} L{}–{}",s.stage.label(),checks,
        sid.get(..8)?,s.day,s.start,s.line));
    if card.len()>500 || history(v,root).as_ref()!=Some(opt) || current(&scope,s).is_none() {return None;}
    Some(card)
}

fn history_settings(scope:&Scope,opts:&std::collections::BTreeMap<&str,&str>)->Result<Value>{
    let mut current=history(scope.vault,scope.root).unwrap_or_default();
    if opts.len()>1 {
        let _policy=import::privacy::policy_lock()?;
        let _vault=config::acquire_vault_lock(scope.vault).map_err(|_|"vault lock failed")?;
        let st=import::read_import_state()?;
        if !st.applies_to(scope.vault)||!can_learn(scope){return Err("existing capture grant required".into());}
        current=history(scope.vault,scope.root).unwrap_or_default();
        for (name,value) in opts {
            if *name=="--project"{continue;}
            let on=match *value{"on"=>true,"off"=>false,_=>return Err("use on or off".into())};
            match *name {
                "--read"=>current.read=on,
                "--send"=>current.send=on,
                "--backfill"=>current.backfill=on,
                "--reminders"=>current.reminders=on,
                _=>return Err("invalid history option".into()),
            }
        }
        if !current.read {current.send=false;}
        if current.backfill&&!st.allows_model(){return Err("background model processing has not been approved".into());}
        current.key=scope.key.clone();
        current.permission=import::live::generation(&st);
        current.revision=current.revision.checked_add(1).ok_or("invalid opt-in revision")?;
        scope.initialize()?;
        scope.save("history.json",&current)?;
        if history(scope.vault,scope.root).as_ref()!=Some(&current){return Err("history setting readback failed".into());}
    }
    let mut out = json!({"read":current.read,"send":current.send,"backfill":current.backfill,"reminders":current.reminders,"revision":current.revision});
    if opts.contains_key("--read") || opts.contains_key("--send") {
        out["note"] = json!("read-only raw history is now enabled globally by default via LMEMORY_RAW_HISTORY");
    }
    Ok(out)
}

fn command(vault: &Path, args: &[String]) -> Result<Value> {
    let usage="assist <history|refresh|enable|disable|status|effects|compare|dismiss|rollback|evaluate|approve> --project ROOT [--id ID | --version VERSION | --report FILE --report-sha256 HASH --scorer HASH --protocol HASH] [--revision N]";
    let action = args.first().map(String::as_str).ok_or(usage)?;
    let mut opts = std::collections::BTreeMap::new();
    for pair in args[1..].chunks(2) {
        if pair.len() != 2
            || !matches!(
                pair[0].as_str(),
                "--project"
                    | "--revision"
                    | "--version"
                    | "--id"
                    | "--report"
                    | "--report-sha256"
                    | "--scorer"
                    | "--protocol"
                    | "--previous"
                    | "--earlier"
                    | "--earliest"
                    | "--receipt"
                    | "--query"
                    | "--read" | "--send" | "--backfill" | "--reminders"
            )
            || opts.insert(pair[0].as_str(), pair[1].as_str()).is_some()
        {
            return Err(usage.into());
        }
    }
    let get = |key: &str| opts.get(key).copied().ok_or_else(|| usage.to_owned());
    let root = get("--project")?;
    if !Path::new(root).is_absolute() || !Path::new(root).is_dir() {
        return Err(usage.into());
    }
    let root = config::project_root(root);
    let scope = Scope::new(vault, &root)?;
    if action=="history" {return history_settings(&scope,&opts);}
    if opts.keys().any(|s|matches!(*s,"--read"|"--send"|"--backfill"|"--reminders")){return Err(usage.into());}
    let unavailable = "assist item unavailable";
    if action == "refresh" {
        if !(enabled_for(vault, &root) || observing()) || config::no_query_log() {
            return Err("refresh disabled".into());
        }
        return learning::refresh(&scope, None);
    }
    if action == "enable" {
        if !can_learn(&scope) { return Err(unavailable.into()); }
        let _lock = config::acquire_vault_lock(vault).map_err(|_| "vault lock failed")?;
        scope.initialize()?;
    }
    let control = scope.control()?;
    let version = || get("--version");
    let rev = opts
        .get("--revision")
        .map(|s| s.parse::<u64>())
        .transpose()
        .map_err(|_| usage)?
        .unwrap_or(control.revision);
    match action {
        "enable" | "disable" => {
            scope.change(action, rev, |c| {
                if action == "enable" && !can_learn(&scope) { return Err(unavailable.into()); }
                c.enabled = action == "enable";
                Ok(())
            })
        }
        "compare" => {
            let raw = get("--query")?;
            let q = raw.trim().to_lowercase();
            let ctx = RecallProjectCtx::from_arg(&root);
            if !observing()
                || !crate::capture::focused_start(&env::var("LMEMORY_INJECT").unwrap_or_default())
                || !adapt_enabled()
                || !crate::capture::consented()
                || config::strict_mode(vault)
                || crate::recall::private_query(raw, ctx.as_ref())
            {
                return Err(unavailable.into());
            }
            let receipt = get("--receipt")?;
            if receipt.len() > 65536
                || !(receipt.starts_with("memory: related") || receipt.starts_with("memory: none"))
                || receipt.contains("recall_conflict:")
                || receipt.contains("Optional context")
                || redact::contains_raw_secret(receipt)
            {
                return Err("requires the original eligible receipt".into());
            }
            let mut history = Vec::new();
            for (pos, key) in ["--previous", "--earlier", "--earliest"].iter().enumerate() {
                if let Some(prev) = opts.get(key) {
                    if history.len() != pos
                        || prev.trim().is_empty()
                        || import::has_no_capture_marker(prev)
                        || redact::contains_raw_secret(prev)
                    {
                        return Err(usage.into());
                    }
                    history.push(config::sha256_hex(prev.trim().as_bytes()))
                }
            }
            let context = config::sha256_hex(
                serde_json::to_string(&(&scope.key, raw, &history, receipt))
                    .map_err(|_| unavailable)?
                    .as_bytes(),
            );
            let mut choices = serde_json::Map::new();
            let revision = scope.view()?.revision;
            // Run projections without changing live routing, feeding new history,
            // or counting shadow output as a displayed suggestion.
            for strategy in ["base", "tighten_scope", "prefer_verified", "limit_repeats"] {
                let p = if let Some(kind) = intent(&q) {
                    choose(&scope, &q, &history, receipt, kind, Some(strategy))?
                } else {
                    Preview::skip("unrelated")
                };
                choices.insert(
                    strategy.into(),
                    json!({"decision":p.info,"bytes":p.text.len(),
                    "context_sha256":context,"output_sha256":config::sha256_hex(p.text.as_bytes())}),
                );
            }
            if scope.view()?.revision != revision || scope.control()? != control {
                return Err("state changed during comparison".into());
            }
            Ok(json!({"mode":"shadow","displayed":false,"revision":revision,"variants":choices}))
        }
        "effects" => {
            if !crate::capture::consented() {
                return Err(unavailable.into());
            }
            effects::stats(&scope, &scope.view()?)
        }
        "status" => {
            let ready = scope.path("view.json",false)?.try_exists().map_err(|_| unavailable)?;
            let v = if ready { scope.view()? } else { View::default() };
            let n = v.sources.iter().filter(|s| eligible(&s.day)).count();
            Ok(json!({"project_key":scope.key,"revision":control.revision,"view_ready":ready,"view_revision":v.revision,
                "sources":n,"version":control.active_version,"previous":control.previous_version,
                "dismissed":control.dismissed.len(),"pending":scope.path("pending.json",false)?.exists(),
                "assist":enabled_for(vault,&root),"project_enabled":control.enabled,"learning":adapt_enabled()}))
        }
        "dismiss" => {
            let item = get("--id")?;
            if !state::id(item) {
                return Err(unavailable.into());
            }
            scope.change("dismiss", rev, |c| {
                if c.dismissed.contains(item) {
                    return Ok(());
                }
                if !scope.view()?.sources.iter().any(|s| {
                    suggestion_id(&scope, &format!("task/{}", s.task)) == item
                        || (s.runtime_gap.is_some() && suggestion_id(&scope, "check/Runtime") == item)
                        || s.checks
                            .iter()
                            .any(|step| suggestion_id(&scope, &format!("check/{step:?}")) == item)
                        || s.gaps
                            .iter()
                            .any(|o| suggestion_id(&scope, &format!("check/{:?}", o.step)) == item)
                }) {
                    return Err(unavailable.into());
                }
                c.dismissed.insert(item.into());
                Ok(())
            })
        }
        "rollback" => {
            if version()? != "base" {
                return Err(unavailable.into());
            }
            scope.change(action, rev, |c| {
                if c.active_version != "base" {
                    c.stopped.insert(c.active_version.clone());
                    c.previous_version = std::mem::replace(&mut c.active_version, "base".into());
                }
                Ok(())
            })
        }
        "evaluate" | "approve" => policy::apply(
            &scope,
            get("--report")?,
            rev,
            get("--scorer")?,
            get("--protocol")?,
            get("--report-sha256")?,
            action == "approve",
        ),
        _ => Err(usage.into()),
    }
}
pub fn cli(vault: Option<&Path>, args: &[String]) -> i32 {
    let Some(v) = vault.map(PathBuf::from).or_else(|| config::vault_path(None)) else {
        eprintln!("missing vault");
        return 2;
    };
    match command(&v, args) {
        Ok(o) => {
            println!("{o}");
            0
        }
        Err(e) => {
            eprintln!("lmemory assist: {e}");
            2
        }
    }
}
