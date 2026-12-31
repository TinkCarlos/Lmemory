use crate::canonical;
use crate::config::state_dir;
use crate::index;
use crate::recall::{self, DEFAULT_LIMIT};
use crate::tokenize::is_cjk;
use crate::zones::{self, ZoneTable, DEFAULT_CANONICAL_PSV, ZONES_EN_PSV};
use chrono::Utc;
use serde_json::json;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const TEMPLATE_EN_FILES: &[(&str, &str)] = &[
    ("01 项目/示例项目/示例项目.md", include_str!("../template/01 项目/示例项目/示例项目.md")),
    ("01 项目/项目.md", include_str!("../template/01 项目/项目.md")),
    ("02 经验与方法/Agent/用户偏好与工作约束.md", include_str!("../template/02 经验与方法/Agent/用户偏好与工作约束.md")),
    ("02 经验与方法/Automation/Seal the day from the log file.md", include_str!("../template/02 经验与方法/Automation/Seal the day from the log file.md")),
    ("02 经验与方法/准经验/A timer that fired is not a product.md", include_str!("../template/02 经验与方法/准经验/A timer that fired is not a product.md")),
    ("02 经验与方法/准经验/准经验入口.md", include_str!("../template/02 经验与方法/准经验/准经验入口.md")),
    ("02 经验与方法/经验与方法.md", include_str!("../template/02 经验与方法/经验与方法.md")),
    ("03 资料与证据/资料与证据.md", include_str!("../template/03 资料与证据/资料与证据.md")),
    ("04 已完成与复盘/已完成与复盘.md", include_str!("../template/04 已完成与复盘/已完成与复盘.md")),
    ("05 时间日志/2026-01/01｜示例日.md", include_str!("../template/05 时间日志/2026-01/01｜示例日.md")),
    ("05 时间日志/时间日志入口.md", include_str!("../template/05 时间日志/时间日志入口.md")),
    ("90 系统文件/Agent记忆/可靠记忆索引.md", include_str!("../template/90 系统文件/Agent记忆/可靠记忆索引.md")),
    ("90 系统文件/Agent记忆/纠错与取代记录.md", include_str!("../template/90 系统文件/Agent记忆/纠错与取代记录.md")),
    ("90 系统文件/Clippings 整理记录.json", include_str!("../template/90 系统文件/Clippings 整理记录.json")),
    ("90 系统文件/状态.md", include_str!("../template/90 系统文件/状态.md")),
    ("90 系统文件/自动化/日更健康.md", include_str!("../template/90 系统文件/自动化/日更健康.md")),
    ("90 系统文件/自动化/自进化钥匙.md", include_str!("../template/90 系统文件/自动化/自进化钥匙.md")),
    ("Agent第二大脑.md", include_str!("../template/Agent第二大脑.md")),
];

const TEMPLATE_ZH_FILES: &[(&str, &str)] = &[
    ("01 项目/示例项目/示例项目.md", include_str!("../template-zh/01 项目/示例项目/示例项目.md")),
    ("01 项目/项目.md", include_str!("../template-zh/01 项目/项目.md")),
    ("02 经验与方法/Agent/用户偏好与工作约束.md", include_str!("../template-zh/02 经验与方法/Agent/用户偏好与工作约束.md")),
    ("02 经验与方法/准经验/准经验入口.md", include_str!("../template-zh/02 经验与方法/准经验/准经验入口.md")),
    ("02 经验与方法/准经验/定时器响了不等于活干完了.md", include_str!("../template-zh/02 经验与方法/准经验/定时器响了不等于活干完了.md")),
    ("02 经验与方法/经验与方法.md", include_str!("../template-zh/02 经验与方法/经验与方法.md")),
    ("02 经验与方法/自动化/按日志文件判断封账.md", include_str!("../template-zh/02 经验与方法/自动化/按日志文件判断封账.md")),
    ("03 资料与证据/资料与证据.md", include_str!("../template-zh/03 资料与证据/资料与证据.md")),
    ("04 已完成与复盘/已完成与复盘.md", include_str!("../template-zh/04 已完成与复盘/已完成与复盘.md")),
    ("05 时间日志/2026-01/01｜示例日.md", include_str!("../template-zh/05 时间日志/2026-01/01｜示例日.md")),
    ("05 时间日志/时间日志入口.md", include_str!("../template-zh/05 时间日志/时间日志入口.md")),
    ("90 系统文件/Agent记忆/可靠记忆索引.md", include_str!("../template-zh/90 系统文件/Agent记忆/可靠记忆索引.md")),
    ("90 系统文件/Agent记忆/纠错与取代记录.md", include_str!("../template-zh/90 系统文件/Agent记忆/纠错与取代记录.md")),
    ("90 系统文件/Clippings 整理记录.json", include_str!("../template-zh/90 系统文件/Clippings 整理记录.json")),
    ("90 系统文件/canonical_sources.psv", include_str!("../template-zh/90 系统文件/canonical_sources.psv")),
    ("90 系统文件/状态.md", include_str!("../template-zh/90 系统文件/状态.md")),
    ("90 系统文件/自动化/日更健康.md", include_str!("../template-zh/90 系统文件/自动化/日更健康.md")),
    ("90 系统文件/自动化/自进化钥匙.md", include_str!("../template-zh/90 系统文件/自动化/自进化钥匙.md")),
    ("Agent第二大脑.md", include_str!("../template-zh/Agent第二大脑.md")),
];

fn write_rel_file(vault: &Path, rel: &str, content: &str) {
    let dst = vault.join(rel);
    if let Some(p) = dst.parent() { let _ = fs::create_dir_all(p); }
    let _ = fs::write(dst, content);
}

fn rewrite_template_links(text: &str, pairs: &[(String, String)]) -> String {
    let mut subs = Vec::new();
    for (a, b) in pairs {
        subs.push((a.clone(), b.clone()));
        if let (Some(an), Some(bn)) = (a.strip_suffix(".md"), b.strip_suffix(".md")) { subs.push((an.into(), bn.into())); }
        if a.ends_with(".md") {
            if let (Some(ast), Some(bst)) = (Path::new(a).file_stem().and_then(|s| s.to_str()), Path::new(b).file_stem().and_then(|s| s.to_str())) {
                subs.push((ast.into(), bst.into()));
            }
            if let (Some(anm), Some(bnm)) = (Path::new(a).file_name().and_then(|s| s.to_str()), Path::new(b).file_name().and_then(|s| s.to_str())) {
                subs.push((anm.into(), bnm.into()));
            }
        }
    }
    subs.sort_by(|x, y| y.0.len().cmp(&x.0.len()).then_with(|| x.0.cmp(&y.0)));
    subs.dedup();
    subs.into_iter().fold(text.to_string(), |acc, (s, d)| if s.is_empty() { acc } else { acc.replace(&s, &d) })
}

pub(crate) fn template_files(lang: &str) -> Vec<(String,String)> {
    let mut files = Vec::new();
    let is_zh = lang == "zh";
    if is_zh {
        for &(rel, body) in TEMPLATE_ZH_FILES { files.push((rel.to_owned(), body.to_owned())); }
    } else {
        let zt = ZoneTable::parse(ZONES_EN_PSV);
        files.push(("lmemory-zones.psv".into(), ZONES_EN_PSV.into()));
        for &(rel, body) in TEMPLATE_EN_FILES {
            let dst = zt.real(rel);
            let txt = if rel.ends_with(".md") { rewrite_template_links(body, &zt.pairs) } else { body.to_string() };
            files.push((dst,txt));
        }
        let mapped: Vec<String> = DEFAULT_CANONICAL_PSV.lines().map(|l| {
            let p: Vec<_> = l.split('|').collect();
            if p.len() == 4 && !l.starts_with('#') {
                let al = p[1].split(';').filter(|a| !a.is_empty() && !a.chars().any(is_cjk)).collect::<Vec<_>>().join(";");
                format!("{}|{}|{}|{}", p[0], al, zt.real(p[2].trim()), p[3])
            } else { l.into() }
        }).collect();
        files.push((zt.real("90 系统文件/canonical_sources.psv"), format!("{}\n",mapped.join("\n"))));
    }
    files
}

pub fn build_demo_vault(root: &Path, lang: &str) -> PathBuf {
    let vault = root.join("vault");
    let is_zh = lang=="zh";
    for (rel, body) in template_files(lang) { write_rel_file(&vault,&rel,&body); }
    let rules_dir = zones::path(&vault, "02 经验与方法");
    let _ = fs::create_dir_all(&rules_dir);
    let pages: &[(&str, &str, &str, &str, &str)] = if is_zh {
        &[
            ("发版日.md", "发版日", "superseded", "2026-11-02", "周一 2026-11-02：每周五下午发版。"),
            ("发版日（改）.md", "发版日（改）", "active", "2026-11-04", "周三 2026-11-04：发版改到每周二上午，不再周五，因为测试周一才跑完。"),
        ]
    } else {
        &[
            ("Release day.md", "Release day", "superseded", "2026-11-02", "Monday 2026-11-02: we ship a release every Friday afternoon."),
            ("Release day, changed.md", "Release day, changed", "active", "2026-11-04", "Wednesday 2026-11-04: releases now ship every Tuesday morning, not Friday, because QA runs on Mondays."),
        ]
    };
    for (idx, &(fname, title, st, day, body)) in pages.iter().enumerate() {
        let sup = if idx == 1 { format!("supersedes:\n  - \"[[{}]]\"\n", pages[0].1) } else { String::new() };
        let _ = fs::write(rules_dir.join(fname), format!("---\ntitle: {title}\nstatus: {st}\ndate: {day}\n{sup}---\n\n# {title}\n\n{body}\n"));
    }
    vault
}

pub fn build_viewer_sample_vault(root: &Path, lang: &str) -> PathBuf {
    let is_zh = lang == "zh";
    let en = !is_zh;
    let vault = build_demo_vault(root, if is_zh { "zh" } else { "en" });
    let put = |def_rel: &str, title: &str, status: &str, date: &str, extra_fm: &str, body: &str| {
        let p = zones::path(&vault, def_rel);
        if let Some(par) = p.parent() { let _ = fs::create_dir_all(par); }
        let _ = fs::write(p, format!("---\ntitle: \"{title}\"\nstatus: {status}\ndate: {date}\n{extra_fm}---\n\n{}\n", body.trim()));
    };
    let pages = if en {
        vec![
            ("02 经验与方法/Deploy checklist.md", "Deploy checklist", "active", "2026-10-20", "", "# Deploy checklist\n\nBefore a deploy to production: run the test suite, check the migration plan, tell the channel. Releases follow [[Release day, changed]]. Use [[Rollback plan]]."),
            ("02 经验与方法/Rollback plan.md", "Rollback plan", "active", "2026-10-22", "", "# Rollback plan\n\nRedeploy the previous tag and restore the last database snapshot."),
            ("02 经验与方法/QA runs on Mondays.md", "QA runs on Mondays", "active", "2026-11-01", "", "# QA runs on Mondays\n\nQA finishes on Monday. See [[Release day, changed]]."),
            ("02 经验与方法/Database choice.md", "Database choice", "active", "2026-03-01", "", "# Database choice\n\nThe billing service keeps its data in PostgreSQL."),
            ("02 经验与方法/Database choice, revisited.md", "Database choice, revisited", "active", "2026-10-05", "", "# Database choice, revisited\n\nSwitched from PostgreSQL to SQLite."),
            ("01 项目/示例项目/Billing service retries.md", "Billing service retries", "active", "2026-11-03", "", "# Billing service retries\n\nRetry three times with backoff. Discussed in [[2026-11-03｜Billing retries session]]."),
            ("05 时间日志/会话摘录/2026-11-03｜Billing retries session.md", "2026-11-03｜Billing retries session", "generated", "2026-11-03", "session: sess-billing-01\n", "# Billing retries session\n\nQuestion: how many times should a failed charge be retried?\n\nAnswer: three times."),
            ("05 时间日志/会话摘录/2026-11-03｜Rollback drill session.md", "2026-11-03｜Rollback drill session", "generated", "2026-11-03", "session: sess-billing-01\n", "# Rollback drill session\n\nPractised restoring database snapshot."),
            ("02 经验与方法/主题档案/Topic releases.md", "Topic releases", "provisional", "2026-11-06", "", "# Topic releases\n\n[[Release day, changed]], [[Deploy checklist]], [[QA runs on Mondays]]."),
            ("02 经验与方法/Standup time.md", "Standup time", "active", "2026-11-08", "", "# Standup time\n\nStandups are at 9:30 every day."),
        ]
    } else {
        vec![
            ("02 经验与方法/部署清单.md", "部署清单", "active", "2026-10-20", "", "# 部署清单\n\n发布到生产之前：先跑测试，核对迁移方案，再在群里说一声。发版时间见 [[发版日（改）]]，回滚按 [[回滚方案]]。"),
            ("02 经验与方法/回滚方案.md", "回滚方案", "active", "2026-10-22", "", "# 回滚方案\n\n重新部署上一个标签并恢复最近一次数据库快照。"),
            ("02 经验与方法/测试周一跑.md", "测试周一跑", "active", "2026-11-01", "", "# 测试周一跑\n\n测试周一跑完，见 [[发版日（改）]]。"),
            ("02 经验与方法/数据库选型.md", "数据库选型", "active", "2026-03-01", "", "# 数据库选型\n\n计费服务放在 PostgreSQL。"),
            ("02 经验与方法/数据库选型（复议）.md", "数据库选型（复议）", "active", "2026-10-05", "", "# 数据库选型（复议）\n\n从 PostgreSQL 改成了 SQLite。"),
            ("01 项目/示例项目/计费服务重试.md", "计费服务重试", "active", "2026-11-03", "", "# 计费服务重试\n\n扣款失败重试三次。见 [[2026-11-03｜计费重试会话]]。"),
            ("05 时间日志/会话摘录/2026-11-03｜计费重试会话.md", "2026-11-03｜计费重试会话", "generated", "2026-11-03", "session: sess-billing-01\n", "# 计费重试会话\n\n问：扣款失败该重试几次？\n\n答：三次，间隔越来越长。"),
            ("05 时间日志/会话摘录/2026-11-03｜回滚演练会话.md", "2026-11-03｜回滚演练会话", "generated", "2026-11-03", "session: sess-billing-01\n", "# 回滚演练会话\n\n演练恢复数据库快照。"),
            ("02 经验与方法/主题档案/主题｜发版.md", "主题｜发版", "provisional", "2026-11-06", "", "# 主题｜发版\n\n[[发版日（改）]]、[[部署清单]]、[[测试周一跑]]。"),
            ("02 经验与方法/站会时间.md", "站会时间", "active", "2026-11-08", "", "# 站会时间\n\n每天上午 9:30 开站会。"),
        ]
    };
    for (r, t, s, d, ef, b) in pages { put(r, t, s, d, ef, b); }

    let psv_p = zones::path(&vault, "90 系统文件/canonical_sources.psv");
    let q90 = if en {
        format!("Q90|deploy checklist;pre-deploy steps|{}|Before a deploy to production: run the test suite, check the migration plan, tell the channel.\n", zones::real(&vault, "02 经验与方法/Deploy checklist.md"))
    } else {
        format!("Q90|部署清单;发布前检查|{}|发布到生产之前：先跑测试，核对迁移方案，再在群里说一声。\n", zones::real(&vault, "02 经验与方法/部署清单.md"))
    };
    if let Ok(mut prev) = fs::read_to_string(&psv_p) { prev.push_str(&q90); let _ = fs::write(&psv_p, prev); }

    let card_dir = zones::path(&vault, "02 经验与方法/经验卡");
    let _ = fs::create_dir_all(&card_dir);
    let sess_ref = zones::real(&vault, if en { "05 时间日志/会话摘录/2026-11-03｜Billing retries session.md" } else { "05 时间日志/会话摘录/2026-11-03｜计费重试会话.md" });
    let cards: &[(&str, &str, &str)] = if en {
        &[
            ("C01", "When a fix works on one machine but not another, compare environments first.", "works on my machine"),
            ("C02", "When a test fails only on CI, rerun with CI settings locally.", "fails on CI"),
            ("C03", "Keep temporary experiment scripts out of long-term rule notes.", "experiment script"),
        ]
    } else {
        &[
            ("C01", "两台机器上结果不一样时，先比环境，再看代码。", "我这儿没问题"),
            ("C02", "测试只在 CI 上失败时，先用 CI 的原样设置在本地重跑。", "CI上失败"),
            ("C03", "临时验证脚本不要写进长期规则笔记。", "临时脚本"),
        ]
    };
    for &(cid, lesson, when) in cards {
        let _ = fs::write(card_dir.join(format!("{cid}.md")), format!("---\ntitle: \"{cid}\"\ntype: experience-card\nstatus: provisional\ncard_id: {cid}\nwhen: {when}\nsource_ref: \"[[{sess_ref}]]\"\ndate: 2026-11-03\n---\n\n# {cid}\n\n- 处境：{when}\n- 通用说法：{lesson}\n"));
    }
    let uses_p = zones::path(&vault, "90 系统文件/自动化/经验卡使用记录.jsonl");
    if let Some(p) = uses_p.parent() { let _ = fs::create_dir_all(p); }
    let _ = fs::write(&uses_p, format!("{}\n{}\n{}\n{}\n{}\n",
        json!({"at":"2026-11-04T10:02:11","card":"C01","kind":"offered","session":"sess-billing-01","why":"ok"}),
        json!({"at":"2026-11-04T10:02:11","card":"C01","kind":"adopted","session":"sess-billing-01","why":"ok"}),
        json!({"at":"2026-11-05T09:15:00","card":"C01","kind":"again","session":"sess-billing-01","why":"ok"}),
        json!({"at":"2026-11-04T11:00:00","card":"C02","kind":"offered","session":"sess-billing-01","why":"ci"}),
        json!({"at":"2026-11-04T12:00:00","card":"C02","kind":"offered","session":"sess-billing-01","why":"ci"})));
    let _ = fs::create_dir_all(state_dir());
    let corr_p = zones::path(&vault, "90 系统文件/Agent记忆/纠错与取代记录.md");
    if let Some(p) = corr_p.parent() { let _ = fs::create_dir_all(p); }
    let _ = fs::write(&corr_p, if en { "---\ntitle: Corrections ledger\nstatus: active\n---\n\n- 2026-11-08 10:00｜Standup time｜Standups are at 9:30 every day.\n" } else { "---\ntitle: 纠错与取代记录\nstatus: active\n---\n\n- 2026-11-08 10:00｜站会时间｜每天上午 9:30 开站会。\n" });
    let deploy_rel = zones::real(&vault, if en { "02 经验与方法/Deploy checklist.md" } else { "02 经验与方法/部署清单.md" });
    let rollback_rel = zones::real(&vault, if en { "02 经验与方法/Rollback plan.md" } else { "02 经验与方法/回滚方案.md" });
    let retry_rel = zones::real(&vault, if en { "01 项目/示例项目/Billing service retries.md" } else { "01 项目/示例项目/计费服务重试.md" });
    crate::associate::reinforce_cocite(&vault, &[deploy_rel, rollback_rel.clone()], 3.0);
    let lp = zones::path(&vault, "90 系统文件/自动化/下意识触发词-自学习.psv");
    if let Some(p) = lp.parent() { let _ = fs::create_dir_all(p); }
    let _ = fs::write(&lp, format!("{retry_rel}|{}\n{rollback_rel}|{}\n",
        if en { "how many retries does billing get" } else { "计费失败重试几次" },
        if en { "how do we undo a bad migration" } else { "迁移出错了怎么撤回" }));
    let chg_p = zones::path(&vault, "90 系统文件/自动化/记忆变更记录.md");
    if let Some(p) = chg_p.parent() { let _ = fs::create_dir_all(p); }
    let _ = fs::write(&chg_p, if en {
        "## 2026-11-04 03:00 · run 20261104T030000\n- 新增 05 Journal/Sessions/2026-11-03｜Billing retries session.md（会话 `sess-billing-01-retries`）\n\n## 2026-11-05 03:00 · run 20261105T030000\n- 取代 02 Methods/Database choice.md → 02 Methods/Database choice, revisited.md（改用 SQLite）\n"
    } else {
        "## 2026-11-04 03:00 · run 20261104T030000\n- 新增 05 时间日志/会话摘录/2026-11-03｜计费重试会话.md（会话 `sess-billing-01-retries`）\n\n## 2026-11-05 03:00 · run 20261105T030000\n- 取代 02 经验与方法/数据库选型.md → 02 经验与方法/数据库选型（复议）.md（改用 SQLite）\n"
    });
    let rp = zones::path(&vault, "90 系统文件/自动化/夜间维护.md");
    if let Some(p) = rp.parent() { let _ = fs::create_dir_all(p); }
    let git_run = |args: &[&str]| {
        let _ = std::process::Command::new("git").arg("-C").arg(&vault)
            .args(["-c", "user.name=sample", "-c", "user.email=sample@local"]).args(args)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    };
    git_run(&["init", "-q"]);
    for &(day, st, lane, body) in &[
        ("2026-11-06", "ok", "cli claude", "| import_sessions | off | 0 次 / 0 字 | 2s | 会话导入没开（import_sessions.py --consent 开启） |\n| cocite | ok | 0 次 / 0 字 | 1s | |\n"),
        ("2026-11-07", "skipped", "none", "| import_sessions | off | 0 次 / 0 字 | 2s | 会话导入没开（import_sessions.py --consent 开启） |\n| reconsolidate | skipped | 0 次 / 0 字 | 0s | no model lane |\n"),
        ("2026-11-08", "ok", "cli claude", "| import_sessions | off | 0 次 / 0 字 | 2s | 会话导入没开（import_sessions.py --consent 开启） |\n| reconsolidate | ok | 0 次 / 0 字 | 2s | |\n| answer_cards | ok | 0 次 / 0 字 | 1s | |\n| cocite | ok | 0 次 / 0 字 | 1s | |\n| backup | off | 0 次 / 0 字 | 0s | 备份没开（backup.py init --dir <会同步到别处的文件夹> 开启） |\n"),
    ] {
        let _ = fs::write(&rp, format!("---\ntitle: 夜间维护\nstatus: generated\nnightly: {st}\nnightly_at: {day}T03:00:12\nlane: {lane}\n---\n\n# 夜间维护\n\n| 步骤 | 状态 | 调用 | 耗时 | 说明 |\n|---|---|---|---|---|\n{body}"));
        git_run(&["add", "-A"]);
        git_run(&["commit", "-qm", &format!("Lmemory nightly {day}")]);
    }
    vault
}

pub fn create_temp_viewer_sample_vault(lang: &str) -> Result<PathBuf, String> {
    let root = env::temp_dir().join(format!("lmemory-demo-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    fs::create_dir(&root).map_err(|e| format!("Cannot create demo directory: {e}"))?;
    env::set_var("LMEMORY_STATE_DIR", root.join("state"));
    env::set_var("LMEMORY_CACHE_DIR", root.join("cache"));
    env::set_var("LMEMORY_NO_QUERY_LOG", "1");
    Ok(build_viewer_sample_vault(&root, lang))
}

pub fn cli_demo(lang: &str, keep: bool) -> i32 {
    let is_zh = lang == "zh";
    let root = env::temp_dir().join(format!("lmemory-demo-{}-{}", std::process::id(), Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    let _ = fs::create_dir_all(&root);
    let saved = [("LMEMORY_NO_QUERY_LOG", env::var("LMEMORY_NO_QUERY_LOG").ok()), ("LMEMORY_CACHE_DIR", env::var("LMEMORY_CACHE_DIR").ok()), ("LMEMORY_STATE_DIR", env::var("LMEMORY_STATE_DIR").ok())];
    env::set_var("LMEMORY_NO_QUERY_LOG", "1");
    env::set_var("LMEMORY_CACHE_DIR", root.join("cache"));
    env::set_var("LMEMORY_STATE_DIR", root.join("state"));
    let vault = build_demo_vault(&root, if is_zh { "zh" } else { "en" });
    println!("Lmemory demo: {}\n", vault.display());
    let qs: &[&str] = if is_zh { &["我们哪天发版", "还是周五发版吗", "值班表是怎么排的"] } else { &["when do we ship releases", "do we still ship releases on friday", "what is our on-call rotation"] };
    if let Ok(mut con) = index::connect(&index::cache_path(&vault)) {
        let _ = index::refresh(&vault, &mut con, true);
        let rows = canonical::load_rows(&vault);
        for &q in qs {
            println!("? {q}");
            if let Ok(Some(lh)) = canonical::try_lock(&vault, q, &rows) { println!("  -> {} ({})\n", lh.anchor, lh.rel); continue; }
            let res = recall::recall(&vault, &mut con, q, "", DEFAULT_LIMIT, 1, false, true);
            if let Some(top) = res.hits.iter().find(|h| h.tier != "dead" && h.status != "superseded").filter(|_| res.confidence != "none") {
                println!("  -> {} ({})", top.how, top.rel);
            } else { println!("  -> recall: none"); }
            println!();
        }
    }
    for (k, v) in saved { if let Some(val) = v { env::set_var(k, val); } else { env::remove_var(k); } }
    if !keep { let _ = fs::remove_dir_all(&root); } else { println!("Kept: {}", vault.display()); }
    0
}
