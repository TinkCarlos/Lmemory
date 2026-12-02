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
    (
        "01 项目/示例项目/示例项目.md",
        include_str!("../template/01 项目/示例项目/示例项目.md"),
    ),
    ("01 项目/项目.md", include_str!("../template/01 项目/项目.md")),
    (
        "02 经验与方法/Agent/用户偏好与工作约束.md",
        include_str!("../template/02 经验与方法/Agent/用户偏好与工作约束.md"),
    ),
    (
        "02 经验与方法/Automation/Seal the day from the log file.md",
        include_str!("../template/02 经验与方法/Automation/Seal the day from the log file.md"),
    ),
    (
        "02 经验与方法/准经验/A timer that fired is not a product.md",
        include_str!("../template/02 经验与方法/准经验/A timer that fired is not a product.md"),
    ),
    (
        "02 经验与方法/准经验/准经验入口.md",
        include_str!("../template/02 经验与方法/准经验/准经验入口.md"),
    ),
    (
        "02 经验与方法/经验与方法.md",
        include_str!("../template/02 经验与方法/经验与方法.md"),
    ),
    (
        "03 资料与证据/资料与证据.md",
        include_str!("../template/03 资料与证据/资料与证据.md"),
    ),
    (
        "04 已完成与复盘/已完成与复盘.md",
        include_str!("../template/04 已完成与复盘/已完成与复盘.md"),
    ),
    (
        "05 时间日志/2026-01/01｜示例日.md",
        include_str!("../template/05 时间日志/2026-01/01｜示例日.md"),
    ),
    (
        "05 时间日志/时间日志入口.md",
        include_str!("../template/05 时间日志/时间日志入口.md"),
    ),
    (
        "90 系统文件/Agent记忆/可靠记忆索引.md",
        include_str!("../template/90 系统文件/Agent记忆/可靠记忆索引.md"),
    ),
    (
        "90 系统文件/Agent记忆/纠错与取代记录.md",
        include_str!("../template/90 系统文件/Agent记忆/纠错与取代记录.md"),
    ),
    (
        "90 系统文件/Clippings 整理记录.json",
        include_str!("../template/90 系统文件/Clippings 整理记录.json"),
    ),
    (
        "90 系统文件/状态.md",
        include_str!("../template/90 系统文件/状态.md"),
    ),
    (
        "90 系统文件/自动化/日更健康.md",
        include_str!("../template/90 系统文件/自动化/日更健康.md"),
    ),
    (
        "90 系统文件/自动化/自进化钥匙.md",
        include_str!("../template/90 系统文件/自动化/自进化钥匙.md"),
    ),
    (
        "Agent第二大脑.md",
        include_str!("../template/Agent第二大脑.md"),
    ),
];

const TEMPLATE_ZH_FILES: &[(&str, &str)] = &[
    (
        "01 项目/示例项目/示例项目.md",
        include_str!("../template-zh/01 项目/示例项目/示例项目.md"),
    ),
    (
        "01 项目/项目.md",
        include_str!("../template-zh/01 项目/项目.md"),
    ),
    (
        "02 经验与方法/Agent/用户偏好与工作约束.md",
        include_str!("../template-zh/02 经验与方法/Agent/用户偏好与工作约束.md"),
    ),
    (
        "02 经验与方法/准经验/准经验入口.md",
        include_str!("../template-zh/02 经验与方法/准经验/准经验入口.md"),
    ),
    (
        "02 经验与方法/准经验/定时器响了不等于活干完了.md",
        include_str!("../template-zh/02 经验与方法/准经验/定时器响了不等于活干完了.md"),
    ),
    (
        "02 经验与方法/经验与方法.md",
        include_str!("../template-zh/02 经验与方法/经验与方法.md"),
    ),
    (
        "02 经验与方法/自动化/按日志文件判断封账.md",
        include_str!("../template-zh/02 经验与方法/自动化/按日志文件判断封账.md"),
    ),
    (
        "03 资料与证据/资料与证据.md",
        include_str!("../template-zh/03 资料与证据/资料与证据.md"),
    ),
    (
        "04 已完成与复盘/已完成与复盘.md",
        include_str!("../template-zh/04 已完成与复盘/已完成与复盘.md"),
    ),
    (
        "05 时间日志/2026-01/01｜示例日.md",
        include_str!("../template-zh/05 时间日志/2026-01/01｜示例日.md"),
    ),
    (
        "05 时间日志/时间日志入口.md",
        include_str!("../template-zh/05 时间日志/时间日志入口.md"),
    ),
    (
        "90 系统文件/Agent记忆/可靠记忆索引.md",
        include_str!("../template-zh/90 系统文件/Agent记忆/可靠记忆索引.md"),
    ),
    (
        "90 系统文件/Agent记忆/纠错与取代记录.md",
        include_str!("../template-zh/90 系统文件/Agent记忆/纠错与取代记录.md"),
    ),
    (
        "90 系统文件/Clippings 整理记录.json",
        include_str!("../template-zh/90 系统文件/Clippings 整理记录.json"),
    ),
    (
        "90 系统文件/canonical_sources.psv",
        include_str!("../template-zh/90 系统文件/canonical_sources.psv"),
    ),
    (
        "90 系统文件/状态.md",
        include_str!("../template-zh/90 系统文件/状态.md"),
    ),
    (
        "90 系统文件/自动化/日更健康.md",
        include_str!("../template-zh/90 系统文件/自动化/日更健康.md"),
    ),
    (
        "90 系统文件/自动化/自进化钥匙.md",
        include_str!("../template-zh/90 系统文件/自动化/自进化钥匙.md"),
    ),
    (
        "Agent第二大脑.md",
        include_str!("../template-zh/Agent第二大脑.md"),
    ),
];

fn write_rel_file(vault: &Path, rel: &str, content: &str) {
    let dst = vault.join(rel);
    if let Some(p) = dst.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::write(dst, content);
}

fn rewrite_template_links(text: &str, pairs: &[(String, String)]) -> String {
    let mut subs: Vec<(String, String)> = Vec::new();
    for (a, b) in pairs {
        subs.push((a.clone(), b.clone()));
        if let (Some(a_no_ext), Some(b_no_ext)) = (a.strip_suffix(".md"), b.strip_suffix(".md")) {
            subs.push((a_no_ext.to_string(), b_no_ext.to_string()));
        }
        if let (Some(a_stem), Some(b_stem)) = (
            Path::new(a).file_stem().and_then(|s| s.to_str()),
            Path::new(b).file_stem().and_then(|s| s.to_str()),
        ) {
            if a.ends_with(".md") {
                subs.push((a_stem.to_string(), b_stem.to_string()));
            }
        }
        if let (Some(a_name), Some(b_name)) = (
            Path::new(a).file_name().and_then(|s| s.to_str()),
            Path::new(b).file_name().and_then(|s| s.to_str()),
        ) {
            if a.ends_with(".md") {
                subs.push((a_name.to_string(), b_name.to_string()));
            }
        }
    }
    subs.sort_by(|x, y| y.0.len().cmp(&x.0.len()).then_with(|| x.0.cmp(&y.0)));
    subs.dedup();
    let mut out = text.to_string();
    for (src, dst) in subs {
        if !src.is_empty() {
            out = out.replace(&src, &dst);
        }
    }
    out
}

fn map_sample_aliases_en(raw: &str, zt: &ZoneTable) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() == 4 && !line.starts_with('#') {
            let aliases = parts[1]
                .split(';')
                .filter(|a| !a.is_empty() && !a.chars().any(is_cjk))
                .collect::<Vec<_>>()
                .join(";");
            let mapped = zt.real(parts[2].trim());
            out.push(format!("{}|{}|{}|{}", parts[0], aliases, mapped, parts[3]));
        } else {
            out.push(line.to_string());
        }
    }
    format!("{}\n", out.join("\n"))
}

pub fn build_demo_vault(root: &Path, lang: &str) -> PathBuf {
    let vault = root.join("vault");
    let _ = fs::create_dir_all(&vault);
    let is_zh = lang == "zh";

    if is_zh {
        for &(rel, body) in TEMPLATE_ZH_FILES {
            write_rel_file(&vault, rel, body);
        }
    } else {
        let zt = ZoneTable::parse(ZONES_EN_PSV);
        write_rel_file(&vault, "lmemory-zones.psv", ZONES_EN_PSV);
        for &(src_rel, body) in TEMPLATE_EN_FILES {
            let dst_rel = zt.real(src_rel);
            if src_rel.ends_with(".md") {
                let rewritten = rewrite_template_links(body, &zt.pairs);
                write_rel_file(&vault, &dst_rel, &rewritten);
            } else {
                write_rel_file(&vault, &dst_rel, body);
            }
        }
        let alias_rel = zt.real("90 系统文件/canonical_sources.psv");
        let mapped_psv = map_sample_aliases_en(DEFAULT_CANONICAL_PSV, &zt);
        write_rel_file(&vault, &alias_rel, &mapped_psv);
    }

    let rules_dir = zones::path(&vault, "02 经验与方法");
    let _ = fs::create_dir_all(&rules_dir);

    let pages: &[(&str, &str, &str, &str, &str)] = if is_zh {
        &[
            (
                "发版日.md",
                "发版日",
                "superseded",
                "2026-11-02",
                "周一 2026-11-02：每周五下午发版。",
            ),
            (
                "发版日（改）.md",
                "发版日（改）",
                "active",
                "2026-11-04",
                "周三 2026-11-04：发版改到每周二上午，不再周五，因为测试周一才跑完。",
            ),
        ]
    } else {
        &[
            (
                "Release day.md",
                "Release day",
                "superseded",
                "2026-11-02",
                "Monday 2026-11-02: we ship a release every Friday afternoon.",
            ),
            (
                "Release day, changed.md",
                "Release day, changed",
                "active",
                "2026-11-04",
                "Wednesday 2026-11-04: releases now ship every Tuesday morning, not Friday, because QA runs on Mondays.",
            ),
        ]
    };

    for (idx, &(fname, title, status, day, body)) in pages.iter().enumerate() {
        let mut fm = format!("---\ntitle: {title}\nstatus: {status}\ndate: {day}\n");
        if idx == 1 {
            let old_title = pages[0].1;
            fm.push_str(&format!("supersedes:\n  - \"[[{old_title}]]\"\n"));
        }
        let full = format!("{fm}---\n\n# {title}\n\n{body}\n");
        let _ = fs::write(rules_dir.join(fname), full);
    }

    vault
}

/// Rich sample memory for `lmemory view --demo` (includes links, conflicts, sessions, cards, triggers, and nightly report).
pub fn build_viewer_sample_vault(root: &Path, lang: &str) -> PathBuf {
    let is_zh = lang == "zh";
    let en = !is_zh;
    let vault = build_demo_vault(root, if is_zh { "zh" } else { "en" });

    let put_page = |default_rel: &str, fm_lines: &[(&str, &str)], body: &str| {
        let p = zones::path(&vault, default_rel);
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut head = String::from("---\n");
        for (k, v) in fm_lines {
            head.push_str(&format!("{k}: {v}\n"));
        }
        head.push_str("---\n\n");
        head.push_str(body.trim());
        head.push('\n');
        let _ = fs::write(p, head);
    };

    if en {
        put_page(
            "02 经验与方法/Deploy checklist.md",
            &[("title", "Deploy checklist"), ("status", "active"), ("date", "2026-10-20")],
            "# Deploy checklist\n\nBefore a deploy to production: run the test suite, check the migration plan, tell the channel. Releases follow [[Release day, changed]]. If anything looks wrong, use the [[Rollback plan]].",
        );
        put_page(
            "02 经验与方法/Rollback plan.md",
            &[("title", "Rollback plan"), ("status", "active"), ("date", "2026-10-22")],
            "# Rollback plan\n\nTo roll back, redeploy the previous tag and restore the last database snapshot. Whoever deployed does the rollback.",
        );
        put_page(
            "02 经验与方法/QA runs on Mondays.md",
            &[("title", "QA runs on Mondays"), ("status", "active"), ("date", "2026-11-01")],
            "# QA runs on Mondays\n\nQA finishes its full pass on Monday, which is why releases wait for Tuesday. See [[Release day, changed]].",
        );
        put_page(
            "02 经验与方法/Database choice.md",
            &[("title", "Database choice"), ("status", "active"), ("date", "2026-03-01")],
            "# Database choice\n\nThe billing service keeps its data in PostgreSQL. One managed instance, nightly backups.",
        );
        put_page(
            "02 经验与方法/Database choice, revisited.md",
            &[("title", "Database choice, revisited"), ("status", "active"), ("date", "2026-10-05")],
            "# Database choice, revisited\n\nWe switched from PostgreSQL to SQLite for the billing service database: one file, no server to run, the volume is small.",
        );
        put_page(
            "01 项目/示例项目/Billing service retries.md",
            &[("title", "Billing service retries"), ("status", "active"), ("date", "2026-11-03")],
            "# Billing service retries\n\nRetry a failed charge three times with a growing delay, then give up and mark the invoice overdue. Discussed in [[2026-11-03｜Billing retries session]].",
        );
        put_page(
            "05 时间日志/会话摘录/2026-11-03｜Billing retries session.md",
            &[
                ("title", "2026-11-03｜Billing retries session"),
                ("date", "2026-11-03"),
                ("session", "sess-billing-01"),
                ("status", "generated"),
            ],
            "# Billing retries session\n\nQuestion: how many times should a failed charge be retried?\n\nAnswer: three times, with a growing delay, then mark the invoice overdue.",
        );
        put_page(
            "05 时间日志/会话摘录/2026-11-03｜Rollback drill session.md",
            &[
                ("title", "2026-11-03｜Rollback drill session"),
                ("date", "2026-11-03"),
                ("session", "sess-billing-01"),
                ("status", "generated"),
            ],
            "# Rollback drill session\n\nWe practised restoring the database snapshot after a bad billing migration.",
        );
        put_page(
            "02 经验与方法/主题档案/Topic releases.md",
            &[("title", "Topic releases"), ("status", "provisional"), ("date", "2026-11-06")],
            "# Topic releases\n\nEverything about shipping: [[Release day, changed]], the [[Deploy checklist]], [[QA runs on Mondays]].",
        );
        put_page(
            "02 经验与方法/Standup time.md",
            &[("title", "Standup time"), ("status", "active"), ("date", "2026-11-08")],
            "# Standup time\n\nStandups are at 9:30 every day.",
        );
    } else {
        put_page(
            "02 经验与方法/部署清单.md",
            &[("title", "部署清单"), ("status", "active"), ("date", "2026-10-20")],
            "# 部署清单\n\n发布到生产之前：先跑测试，核对迁移方案，再在群里说一声。发版时间见 [[发版日（改）]]。出了问题就按 [[回滚方案]] 来。",
        );
        put_page(
            "02 经验与方法/回滚方案.md",
            &[("title", "回滚方案"), ("status", "active"), ("date", "2026-10-22")],
            "# 回滚方案\n\n回滚就是重新部署上一个标签，并恢复最近一次数据库快照。谁发的版谁回滚。",
        );
        put_page(
            "02 经验与方法/测试周一跑.md",
            &[("title", "测试周一跑"), ("status", "active"), ("date", "2026-11-01")],
            "# 测试周一跑\n\n测试周一才能跑完一整轮，所以发版要等到周二。见 [[发版日（改）]]。",
        );
        put_page(
            "02 经验与方法/数据库选型.md",
            &[("title", "数据库选型"), ("status", "active"), ("date", "2026-03-01")],
            "# 数据库选型\n\n计费服务的数据放在 PostgreSQL，一个托管实例，每晚备份。",
        );
        put_page(
            "02 经验与方法/数据库选型（复议）.md",
            &[("title", "数据库选型（复议）"), ("status", "active"), ("date", "2026-10-05")],
            "# 数据库选型（复议）\n\n计费服务的数据库从 PostgreSQL 改成了 SQLite：一个文件，不用跑服务，数据量小。",
        );
        put_page(
            "01 项目/示例项目/计费服务重试.md",
            &[("title", "计费服务重试"), ("status", "active"), ("date", "2026-11-03")],
            "# 计费服务重试\n\n扣款失败重试三次，间隔越来越长，之后放弃并把发票标为逾期。讨论见 [[2026-11-03｜计费重试会话]]。",
        );
        put_page(
            "05 时间日志/会话摘录/2026-11-03｜计费重试会话.md",
            &[
                ("title", "2026-11-03｜计费重试会话"),
                ("date", "2026-11-03"),
                ("session", "sess-billing-01"),
                ("status", "generated"),
            ],
            "# 计费重试会话\n\n问：扣款失败该重试几次？\n\n答：三次，间隔越来越长，之后把发票标为逾期。",
        );
        put_page(
            "05 时间日志/会话摘录/2026-11-03｜回滚演练会话.md",
            &[
                ("title", "2026-11-03｜回滚演练会话"),
                ("date", "2026-11-03"),
                ("session", "sess-billing-01"),
                ("status", "generated"),
            ],
            "# 回滚演练会话\n\n演练了计费迁移出错之后恢复数据库快照。",
        );
        put_page(
            "02 经验与方法/主题档案/主题｜发版.md",
            &[("title", "主题｜发版"), ("status", "provisional"), ("date", "2026-11-06")],
            "# 主题｜发版\n\n发版相关的一切：[[发版日（改）]]、[[部署清单]]、[[测试周一跑]]。",
        );
        put_page(
            "02 经验与方法/站会时间.md",
            &[("title", "站会时间"), ("status", "active"), ("date", "2026-11-08")],
            "# 站会时间\n\n每天上午 9:30 开站会。",
        );
    }

    // Alias lock row Q90
    let psv_path = zones::path(&vault, "90 系统文件/canonical_sources.psv");
    let q90 = if en {
        let r = zones::real(&vault, "02 经验与方法/Deploy checklist.md");
        format!("Q90|deploy checklist;pre-deploy steps|{r}|Before a deploy to production: run the test suite, check the migration plan, tell the channel.\n")
    } else {
        let r = zones::real(&vault, "02 经验与方法/部署清单.md");
        format!("Q90|部署清单;发布前检查|{r}|发布到生产之前：先跑测试，核对迁移方案，再在群里说一声。\n")
    };
    if let Ok(mut prev) = fs::read_to_string(&psv_path) {
        prev.push_str(&q90);
        let _ = fs::write(&psv_path, prev);
    }

    // Experience cards + usage log
    let card_dir = zones::path(&vault, "02 经验与方法/经验卡");
    let _ = fs::create_dir_all(&card_dir);
    let sample_cards: &[(&str, &str, &str)] = if en {
        &[
            (
                "C01",
                "When a fix works on one machine but not another, compare the environments before the code.",
                "works on my machine; differs between machines",
            ),
            (
                "C02",
                "When a test fails only on CI, rerun it locally with the CI's exact settings before guessing.",
                "fails on CI; passes locally",
            ),
            (
                "C03",
                "When a dish tastes flat as a whole, add a little of the opposite.",
                "flat; no depth",
            ),
        ]
    } else {
        &[
            ("C01", "两台机器上结果不一样时，先比环境，再看代码。", "我这儿没问题; 机器之间不一致"),
            ("C02", "测试只在 CI 上失败时，先用 CI 的原样设置在本地重跑，再猜原因。", "CI上失败; 本地通过"),
            ("C03", "整体发平、没有层次时，加一点点反差的东西。", "发平; 没有层次"),
        ]
    };
    let sess_ref = if en {
        zones::real(&vault, "05 时间日志/会话摘录/2026-11-03｜Billing retries session.md")
    } else {
        zones::real(&vault, "05 时间日志/会话摘录/2026-11-03｜计费重试会话.md")
    };
    for &(cid, lesson, when) in sample_cards {
        let title = if en {
            format!("Lesson: {}", lesson.split(',').next().unwrap_or(lesson))
        } else {
            format!("经验｜{}", lesson.split('，').next().unwrap_or(lesson))
        };
        let card_body = if en {
            format!(
                "---\ntitle: \"{title}\"\ntype: experience-card\nstatus: provisional\ncard_id: {cid}\nwhen: {when}\nsource_ref: \"[[{sess_ref}]]\"\ndate: 2026-11-03\n---\n\n# {title}\n\n- Situation: {when}\n- Action: see the lesson\n- Result: it worked\n- Lesson: {lesson}\n"
            )
        } else {
            format!(
                "---\ntitle: \"{title}\"\ntype: experience-card\nstatus: provisional\ncard_id: {cid}\nwhen: {when}\nsource_ref: \"[[{sess_ref}]]\"\ndate: 2026-11-03\n---\n\n# {title}\n\n- 处境：{when}\n- 做法：见通用说法\n- 结果：管用\n- 通用说法：{lesson}\n"
            )
        };
        let _ = fs::write(card_dir.join(format!("{cid}.md")), card_body);
    }

    let uses_path = zones::path(&vault, "90 系统文件/自动化/经验卡使用记录.jsonl");
    if let Some(p) = uses_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let uses_rows = [
        json!({"at": "2026-11-04T10:02:11", "card": "C01", "kind": "offered", "session": "sess-billing-01", "why": if en { "reply carried the id" } else { "回复里带了编号" }}),
        json!({"at": "2026-11-04T10:02:11", "card": "C01", "kind": "adopted", "session": "sess-billing-01", "why": if en { "the next line said it worked" } else { "下一句说「管用」" }}),
        json!({"at": "2026-11-07T09:30:00", "card": "C01", "kind": "again", "session": "sess-billing-01", "why": if en { "same lesson, another session" } else { "别的会话里又遇到" }}),
        json!({"at": "2026-11-05T15:40:00", "card": "C02", "kind": "offered", "session": "sess-billing-01", "why": if en { "reply carried the id" } else { "回复里带了编号" }}),
        json!({"at": "2026-11-06T11:00:00", "card": "C02", "kind": "offered", "session": "sess-billing-01", "why": if en { "reply carried the id" } else { "回复里带了编号" }}),
    ];
    let uses_text = uses_rows
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let _ = fs::write(&uses_path, uses_text);

    // Co-citation
    let deploy_rel = zones::real(
        &vault,
        if en {
            "02 经验与方法/Deploy checklist.md"
        } else {
            "02 经验与方法/部署清单.md"
        },
    );
    let rollback_rel = zones::real(
        &vault,
        if en {
            "02 经验与方法/Rollback plan.md"
        } else {
            "02 经验与方法/回滚方案.md"
        },
    );
    let _ = fs::create_dir_all(state_dir());
    crate::associate::reinforce_cocite(&vault, &[deploy_rel, rollback_rel.clone()], 3.0);

    // Learned triggers
    let learned_path = zones::path(&vault, "90 系统文件/自动化/下意识触发词-自学习.psv");
    if let Some(p) = learned_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let retry_rel = zones::real(
        &vault,
        if en {
            "01 项目/示例项目/Billing service retries.md"
        } else {
            "01 项目/示例项目/计费服务重试.md"
        },
    );
    let learned_txt = if en {
        format!("{retry_rel}|how many retries does billing get\n{rollback_rel}|how do we undo a bad migration\n")
    } else {
        format!("{retry_rel}|计费失败重试几次\n{rollback_rel}|迁移出错了怎么撤回\n")
    };
    let _ = fs::write(&learned_path, learned_txt);

    // Sample nightly report
    let report_path = zones::path(&vault, "90 系统文件/自动化/夜间维护.md");
    if let Some(p) = report_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let report_md = "---\ntitle: 夜间维护\nstatus: generated\nnightly: ok\nnightly_at: 2026-11-08T03:00:12\nlane: cli claude\n---\n\n# 夜间维护\n\n| 步骤 | 结果 | 模型调用 | 秒 | 原因 |\n|---|---|---|---|---|\n| import_sessions | off | 0 次 / 0 字 | 1 | 会话导入没开（import_sessions.py --consent 开启） |\n| reconsolidate | ok | 1 次 / 420 字 | 2 | |\n| answer_cards | ok | 1 次 / 380 字 | 2 | |\n| cocite | ok | 0 次 / 0 字 | 1 | |\n";
    let _ = fs::write(&report_path, report_md);

    vault
}

pub fn cli_demo(lang: &str, keep: bool) -> i32 {
    let is_zh = lang == "zh";
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let root = env::temp_dir().join(format!("lmemory-demo-{}-{nanos}", std::process::id()));
    let _ = fs::create_dir_all(&root);

    let saved_vars = [
        ("LMEMORY_NO_QUERY_LOG", env::var("LMEMORY_NO_QUERY_LOG").ok()),
        ("LMEMORY_CACHE_DIR", env::var("LMEMORY_CACHE_DIR").ok()),
        ("LMEMORY_STATE_DIR", env::var("LMEMORY_STATE_DIR").ok()),
    ];
    env::set_var("LMEMORY_NO_QUERY_LOG", "1");
    env::set_var("LMEMORY_CACHE_DIR", root.join("cache"));
    env::set_var("LMEMORY_STATE_DIR", root.join("state"));

    let vault = build_demo_vault(&root, if is_zh { "zh" } else { "en" });

    if is_zh {
        println!("Lmemory 演示：临时记忆库在 {}\n", vault.display());
        println!("  周一 2026-11-02：每周五下午发版。");
        println!("  周三 2026-11-04：发版改到每周二上午，不再周五，因为测试周一才跑完。\n");
    } else {
        println!("Lmemory demo: a throwaway memory in {}\n", vault.display());
        println!("  Monday 2026-11-02: we ship a release every Friday afternoon.");
        println!("  Wednesday 2026-11-04: releases now ship every Tuesday morning, not Friday, because QA runs on Mondays.\n");
    }

    let questions: &[&str] = if is_zh {
        &["我们哪天发版", "还是周五发版吗", "值班表是怎么排的"]
    } else {
        &[
            "when do we ship releases",
            "do we still ship releases on friday",
            "what is our on-call rotation",
        ]
    };

    let db_path = index::cache_path(&vault);
    if let Ok(mut con) = index::connect(&db_path) {
        let _ = index::refresh(&vault, &mut con, true);
        let alias_rows = canonical::load_rows(&vault);
        for &q in questions {
            if is_zh {
                println!("？{q}");
            } else {
                println!("? {q}");
            }

            if let Ok(Some(lock_hit)) = canonical::try_lock(&vault, q, &alias_rows) {
                if is_zh {
                    println!("  → {}\n    出处：{}", lock_hit.anchor, lock_hit.rel);
                } else {
                    println!("  → {}\n    from: {}", lock_hit.anchor, lock_hit.rel);
                }
                println!();
                continue;
            }

            let res = recall::recall(&vault, &mut con, q, "", DEFAULT_LIMIT, 1, false, true);
            let top_live = res
                .hits
                .iter()
                .find(|h| h.tier != "dead" && h.status != "superseded");

            if res.confidence == "none" || top_live.is_none() {
                if is_zh {
                    println!("  → recall: none。记忆里没有，直说不知道，不拿差不多的凑数。");
                } else {
                    println!("  → recall: none. The memory says it does not know instead of guessing.");
                }
            } else if let Some(top) = top_live {
                if is_zh {
                    println!("  → {}\n    出处：{}", top.how, top.rel);
                } else {
                    println!("  → {}\n    from: {}", top.how, top.rel);
                }
                for h in &res.hits {
                    if h.status == "superseded" {
                        if is_zh {
                            println!("    已被取代，只列出来、不当答案：{}", h.rel);
                        } else {
                            println!("    replaced, shown but not the answer: {}", h.rel);
                        }
                    }
                }
            }
            println!();
        }
    }

    if keep {
        if is_zh {
            println!(
                "保留在：{}（纯 Markdown 文件夹，用任何编辑器或 Obsidian 打开看）。",
                vault.display()
            );
        } else {
            println!(
                "Kept: {} (a plain Markdown folder: open it in any editor, or in Obsidian).",
                vault.display()
            );
        }
    } else {
        if is_zh {
            println!("演示用的库已删除。下一步：README 的快速开始。");
        } else {
            println!("Deleted the demo memory. Next: the quick start in the README.");
        }
    }

    for (k, val_opt) in saved_vars {
        match val_opt {
            Some(v) => env::set_var(k, v),
            None => env::remove_var(k),
        }
    }
    if !keep {
        let _ = fs::remove_dir_all(&root);
    }
    0
}
