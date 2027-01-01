//! Local, project-scoped observations from the executing agent. They never
//! grant authority to edit a manual skill, retire a skill or write a global rule.
use super::*;
use crate::{extract::SkillAction, import};
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Workflow {
    project: String,
    session: String,
    name: String,
    trigger: String,
    steps: Vec<String>,
    verification: String,
    result: String,
    outcome: String,
    #[serde(default)]
    pitfalls: Vec<String>,
}
// Keep procedural suggestions separate from the evidence ranking. Ambiguous
// matches abstain. Recent negative feedback is scoped to exactly one revision.
fn feedback_path(v: &Path, root: &str, sk: &SkillDoc) -> PathBuf {
    let key = sha256_hex(format!("{root}/{}@{}", sk.id, sk.version).as_bytes());
    crate::config::vault_state_dir(v)
        .join("live")
        .join(format!("{key}.review"))
}
fn best(v: &Path, root: &str, q: &str) -> Option<SkillDoc> {
    if root.is_empty() || !skills_on() || import::excluded_project(root) {
        return None;
    }
    let q_slice: String = q.trim().chars().take(240).collect();
    let norm = compact_norm(&q_slice);
    if norm.chars().count() < 3 {
        return None;
    }
    let (qt, qg) = corr_words(&q_slice);
    let mut found = Vec::new();
    for s in load_skills(v, false) {
        if s.status != "active" || s.name.trim().is_empty() {
            continue;
        }
        let is_project = s.scope == "project" && project_scope_matches("project", &s.project_root, root);
        let is_global = s.scope == "global";
        if !is_project && !is_global {
            continue;
        }
        let score = s
            .use_when
            .split('|')
            .chain([s.name.as_str()])
            .map(|part| {
                let words = compact_norm(part);
                if words.chars().count() < 3 {
                    return 0;
                }
                if words == norm {
                    return 100;
                }
                if norm.contains(&words) {
                    return 95;
                }
                let (t, g) = corr_words(part);
                let common = t.intersection(&qt).count() + g.intersection(&qg).count();
                if common < 2 {
                    return 0;
                }
                200 * common / (t.len() + g.len() + qt.len() + qg.len()).max(1)
            })
            .max()
            .unwrap_or(0);
        if score < 45 || feedback_path(v, root, &s).exists() {
            continue;
        }
        let allowed = if is_project {
            if s.managed == "auto" {
                local_project_skill(v, &s, root)
            } else {
                allowed_in_model_prompt(v, &s.rel)
            }
        } else {
            allowed_in_model_prompt(v, &s.rel)
        };
        if allowed {
            found.push((is_project, score, s));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    if found.len() > 1 && found[0].0 == found[1].0 && found[0].1 == found[1].1 {
        return None;
    }
    found.into_iter().next().map(|r| r.2)
}
pub(crate) fn suggest(v: &Path, root: &str, q: &str) -> Option<String> {
    let sk = best(v, root, q)?;
    let label = if sk.scope == "project" { "project_skill" } else { "skill" };
    Some(format!(
        "{label}: {}@v{} {} (lmemory_skill id={} cwd={root})",
        sk.id, sk.version, sk.name, sk.id
    ))
}
fn verify_recall(v: &Path, root: &str, trigger: &str, rel: &str) -> Result<Value, String> {
    let mut db = crate::index::connect(&crate::index::cache_path(v)).map_err(|e| e.to_string())?;
    crate::index::refresh_with_embed(v, &mut db, false, false).map_err(|e| e.to_string())?;
    Ok(json!(best(v, root, trigger)
        .filter(|s| s.rel == rel)
        .map(|_| 1)))
}
pub(crate) fn submit(v: &Path, args: &serde_json::Map<String, Value>) -> Result<String, String> {
    submit_bound(v, args, None)
}
fn submit_bound(
    v: &Path,
    args: &serde_json::Map<String, Value>,
    bound: Option<&Value>,
) -> Result<String, String> {
    if !skills_on()
        || crate::config::strict_mode(v)
        || crate::config::no_query_log()
        || crate::config::env_flag_on("LMEMORY_IN_DISTILL", false)
    {
        return Err("local reflection disabled".into());
    }
    let raw = Value::Object(args.clone());
    if raw.to_string().len() > 16000 {
        return Err("workflow too large".into());
    }
    let w: Workflow = serde_json::from_value(raw).map_err(|_| "invalid workflow fields")?;
    let root = crate::config::project_root(&w.project);
    if !Path::new(&w.project).is_absolute()
        || !Path::new(&root).is_dir()
        || root.contains(['\n', '\r'])
    {
        return Err("absolute project required".into());
    }
    let fields = [&w.name, &w.trigger, &w.result, &w.verification]
        .into_iter()
        .chain(&w.steps)
        .chain(&w.pitfalls);
    for field in fields {
        if field.trim().is_empty()
            || field.len() > 1600
            || field.contains(['\n', '\r', '\0'])
            || crate::redact::contains_raw_secret(field)
            || crate::redact::redact_secrets_always(field) != *field
            || import::has_no_capture_marker(field)
        {
            return Err("unsafe, multiline or empty workflow field".into());
        }
    }
    if !matches!(w.outcome.as_str(), "verified" | "failed")
        || !(2..=12).contains(&w.steps.len())
        || w.pitfalls.len() > 8
    {
        return Err("provide 2–12 steps, up to 8 pitfalls and a verified or failed outcome".into());
    }
    let (turns, origin) = import::live::authorize(v, &root, &w.session, bound)?;
    let evidence = compact_norm(&w.result);
    let verified = turns.last().is_some_and(|anchor| {
        let failed = [
            "未通过",
            "未完成",
            "未验证",
            "验证失败",
            "无法",
            "尚未",
            "failed",
            "not verified",
            "not passed",
            "unsuccessful",
        ]
        .iter()
        .any(|k| w.result.to_lowercase().contains(k));
        if (w.outcome == "failed") != failed {
            return false;
        }
        let is_ok_action = |a: &str| !a.split("[exit=").skip(1).any(|rest| !rest.starts_with("0]"));
        if !failed && anchor.actions.iter().any(|a| !is_ok_action(a)) {
            return false;
        }
        if !failed
            && [
                "未通过",
                "验证失败",
                "没有完成",
                "verification failed",
                "not verified",
            ]
            .iter()
            .any(|k| anchor.answer.to_lowercase().contains(k))
        {
            return false;
        }
        if evidence.chars().count() < 5 || !compact_norm(&anchor.answer).contains(&evidence) {
            return false;
        }
        // An anchor turn may run a CLI omitted by is_high_signal_shell_cmd (e.g. `lmemory capture recent`)
        // while earlier turns of the same authorized session hold the high-signal steps.
        if turns.iter().all(|t| t.actions.is_empty()) {
            return false;
        }
        let ok_actions: Vec<&str> = turns
            .iter()
            .flat_map(|t| t.actions.iter().map(String::as_str))
            .filter(|a| is_ok_action(a))
            .collect();
        if !failed && ok_actions.is_empty() {
            return false;
        }
        let mut corpus_actions: Vec<&str> = ok_actions;
        if failed {
            for a in &anchor.actions {
                if !is_ok_action(a) {
                    corpus_actions.push(a.as_str());
                }
            }
        }
        let action_words = corpus_actions
            .iter()
            .map(|s| s.replace(['/', '.', ':'], " "))
            .collect::<Vec<_>>()
            .join(" ");
        let (t1, g1) = corr_words(&action_words);
        let (t2, g2) = corr_words(&w.steps.join(" "));
        if t1.intersection(&t2).count() + g1.intersection(&g2).count() < 2 {
            return false;
        }
        let actions = corpus_actions.join(" ");
        let answers = turns
            .iter()
            .enumerate()
            .filter(|(idx, t)| *idx + 1 == turns.len() || t.actions.iter().any(|a| is_ok_action(a)))
            .map(|(_, t)| t.answer.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let (words, grams) = corr_words(&format!(
            "{} {} {}",
            actions,
            actions.replace(['/', '.', ':'], " "),
            answers
        ));
        let matches = |text: &str| {
            let (t, g) = corr_words(text);
            t.intersection(&words).count() + g.intersection(&grams).count() >= 2
        };
        w.steps.iter().all(|s| matches(s)) && matches(&w.verification)
    });
    let fingerprint =
        sha256_hex(format!("{root}/{}/{}", w.session, origin["generation"]).as_bytes());
    let local = w.session.starts_with("opencode:") && import::local_only_agent("opencode");
    let source = format!(
        "{}:{}",
        if local { "reflect-local" } else { "reflect" },
        &fingerprint[..20]
    );
    let _g = crate::config::acquire_named_lock("live-reflect").map_err(|e| e.to_string())?;
    let matches = || -> Result<Option<SkillDoc>, String> {
        let mut selected = read_skills(v, false)?
            .into_iter()
            .filter(|s| s.scope == "project" && s.project_root == root && s.name == w.name);
        let one = selected.next();
        if selected.next().is_some() {
            return Err("ambiguous workflow".into());
        }
        Ok(one)
    };
    let prior = matches()?;
    if prior
        .as_ref()
        .is_some_and(|s| s.managed != "auto" || !local_project_skill(v, &s, &root))
    {
        return Err("manual or protected skill".into());
    }
    let failed = w.outcome == "failed";
    if !verified {
        let id = sha256_hex(format!("{}:{}", source, Value::Object(args.clone())).as_bytes());
        let path = crate::config::vault_state_dir(v).join("live").join(format!(
            "{}-{id}.candidate",
            sha256_hex(w.session.as_bytes())
        ));
        if bound.is_none() {
            import::write_verified(
                &path,
                json!({"args":args,"source":origin}).to_string().as_bytes(),
            )?;
        }
        return Ok(
            json!({"readback":"pending","status":"needs_evidence","candidate":id}).to_string(),
        );
    }
    let report = if failed {
        SkillLifecycleReport::default()
    } else {
        let action = SkillAction::Create {
            slug: String::new(),
            name: w.name.clone(),
            scope: "project".into(),
            use_when: w.trigger.clone(),
            steps: w.steps.clone(),
            pitfalls: w.pitfalls.clone(),
            verify_cmd: w.verification.clone(),
            confidence: "high".into(),
        };
        apply_dated_skill_actions(
            v,
            &[action],
            &root,
            &root,
            Some(&source),
            false,
            Some(&effective_today().to_string()),
        )
    };
    if report.failed > 0 {
        return Err("skill write incomplete, check readback before retry".into());
    }
    let current = matches()?.or_else(|| {
        read_skills(v, false)
            .ok()?
            .into_iter()
            .find(|s| s.project_root == root && report.touched.contains(&s.rel))
    });
    let Some(sk) = current else {
        return Err("no matching managed workflow, review required".into());
    };
    let raw = fs::read_to_string(&sk.path).map_err(|e| e.to_string())?;
    let (meta, body) = split_frontmatter(&raw);
    let (steps, pits, verify, _) = parse_skill_sections(body);
    if meta.get("project_root") != Some(&root) || meta.get("skill_id") != Some(&sk.id) {
        return Err("scope readback failed".into());
    }
    let complete = w.steps.iter().all(|s| steps.contains(s))
        && w.pitfalls.iter().all(|s| pits.contains(s))
        && verify.trim_matches('`') == w.verification.trim_matches('`');
    let status = if failed || !complete {
        "needs_review"
    } else {
        "verified"
    };
    let record = json!({"source":source,"skill":sk.id,"version":sk.version,"outcome":w.outcome,"result":w.result,"readback":status});
    let receipt = crate::config::vault_state_dir(v).join("live").join(format!(
        "{}.outcome",
        sha256_hex(record.to_string().as_bytes())
    ));
    import::write_verified(&receipt, record.to_string().as_bytes())?;
    if failed {
        import::write_verified(&feedback_path(v, &root, &sk), record.to_string().as_bytes())?;
    }
    let rank = if !failed && complete {
        verify_recall(v, &root, &w.trigger, &sk.rel)?
    } else {
        Value::Null
    };
    Ok(json!({"skill":sk.id,"version":sk.version,"status":sk.status,"readback":status,"created":report.created,
        "updated":report.updated,"skill_rank":rank,"trigger_verified":rank==1}).to_string())
}

pub(crate) fn finish(v: &Path, session: &str) -> Result<(), String> {
    let key = sha256_hex(session.as_bytes());
    let folder = crate::config::vault_state_dir(v).join("live");
    for p in fs::read_dir(&folder).map_err(|e| e.to_string())? {
        let p = p.map_err(|e| e.to_string())?.path();
        if !p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&key) && n.ends_with(".candidate"))
        {
            continue;
        }
        if p.is_symlink() || fs::metadata(&p).map_err(|e| e.to_string())?.len() > 49152 {
            return Err("invalid candidate".into());
        }
        let args = serde_json::from_slice::<Value>(&fs::read(&p).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let bound = args.get("source").ok_or("missing candidate source")?;
        let args = &args["args"];
        if args["session"] != session {
            return Err("invalid candidate source".into());
        }
        let result = submit_bound(v, args.as_object().ok_or("invalid candidate")?, Some(bound));
        if let Err(e) = &result {
            if !matches!(
                e.as_str(),
                "no matching managed workflow, review required"
                    | "manual or protected skill"
                    | "unauthorized session"
                    | "ambiguous workflow"
            ) {
                return Err(e.clone());
            }
        }
        let verified = result
            .as_ref()
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .is_some_and(|v| v["readback"] == "verified");
        if verified {
            fs::remove_file(p).map_err(|e| e.to_string())?
        } else {
            if let Err(e) = result {
                eprintln!("lmemory: workflow needs review: {e}");
            }
            fs::rename(&p, p.with_extension("review")).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reflect_multiturn_session_promotes_and_enforces_anchor_boundaries() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-reflect-multiturn-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        let _ = fs::remove_dir_all(&base);
        let (vault, state, cache, brain) = (
            base.join("vault"),
            base.join("state"),
            base.join("cache"),
            base.join("brain"),
        );
        let proj = env::current_dir().unwrap();
        let sid = "b32751d7-2738-46df-9099-7db6041254fe";
        let logs = brain.join(sid).join(".system_generated/logs");
        for d in [
            vault.join("02 经验与方法/技能"),
            vault.join("05 时间日志/会话摘录"),
            state.clone(),
            cache.clone(),
            logs.clone(),
        ] {
            fs::create_dir_all(&d).unwrap();
        }
        _env.set("LMEMORY_STATE_DIR", state.to_string_lossy().into_owned());
        _env.set("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned());
        _env.set("LMEMORY_ANTIGRAVITY_BRAIN", brain.to_string_lossy().into_owned());
        _env.set("LMEMORY_NO_QUERY_LOG", "");
        _env.set("LMEMORY_NO_CAPTURE", "");
        _env.set("ZEROGROK_CHILD_RUN", "");
        _env.set("LMEMORY_IN_DISTILL", "");
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "0");
        _env.set("LMEMORY_EMBED", "0");
        import::save_import_state(&import::ImportState {
            consent: true,
            distill: false,
            ..Default::default()
        })
        .unwrap();

        let tf = logs.join("transcript_full.jsonl");
        let proj_str = proj.to_string_lossy().into_owned();
        let anchor_ask = "运行 doctor 和 capture recent 核验收敛状态";
        let write_turns = |rows: &[Value]| {
            fs::write(
                &tf,
                rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
            )
            .unwrap();
        };
        let base_rows = vec![
            // Turn 1: pure chat (no tool calls) claiming a fake step
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:10:00Z","content":format!("<USER_REQUEST>\n讨论部署计划\n</USER_REQUEST>\nCommand Working Directory: {proj_str}")}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"也许可以执行 fake_deploy_step --magic 来处理。"}),
            // Turn 2: real atomic replace + drain restart actions
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:20:00Z","content":"<USER_REQUEST>\n备份并原子替换二进制，排空重启共享 MCP\n</USER_REQUEST>"}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"cp target/release/lmemory /tmp/new && chmod 700 /tmp/new && mv -f /tmp/new ~/.local/bin/lmemory && python3 extras/shared-mcp/install.py restart"}}]}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"已完成原子替换并经 install.py restart 重启共享 MCP；阶段结果：atomic_replace_done。"}),
            // Turn 3 (anchor): runs doctor + capture recent, quotes verified result
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:30:00Z","content":format!("<USER_REQUEST>\n{anchor_ask}\n</USER_REQUEST>")}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"lmemory doctor && lmemory capture recent"}}]}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"已执行 lmemory doctor 与 lmemory capture recent，验收完成：共享服务：本地共享套接字运行正常"}),
            // Turn 4 (future turn AFTER anchor): must never be visible to Turn 3
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:40:00Z","content":"<USER_REQUEST>\n后续无关操作\n</USER_REQUEST>"}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"future_only_cmd --do-not-leak"}}]}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"future_only_cmd 已执行"}),
        ];
        write_turns(&base_rows);

        // Seed live .source bound to Turn 3
        let session = format!("antigravity:{sid}");
        let enq_id = import::live::enqueue(
            &vault,
            "antigravity",
            sid,
            &tf.to_string_lossy(),
            &proj_str,
            "prompt",
            anchor_ask,
        )
        .unwrap()
        .expect("enqueue source");
        let live_dir = crate::config::vault_state_dir(&vault).join("live");
        let bound: Value = serde_json::from_slice(
            &fs::read(live_dir.join(format!("{enq_id}.source"))).unwrap(),
        )
        .unwrap();

        let make_args = |steps: Vec<&str>, result: &str| -> serde_json::Map<String, Value> {
            json!({
                "project": proj_str,
                "session": session,
                "name": "原子替换 Lmemory 并重启共享 MCP",
                "trigger": "更新本机 Lmemory 二进制并重启共享 MCP",
                "steps": steps,
                "verification": "lmemory doctor && lmemory capture recent",
                "result": result,
                "outcome": "verified",
                "pitfalls": ["禁止原地覆盖运行中的二进制"]
            })
            .as_object()
            .unwrap()
            .clone()
        };

        // Negative 1: result quote only in Turn 2 (not anchor Turn 3) -> needs_evidence
        let r_neg_quote = submit_bound(
            &vault,
            &make_args(
                vec!["使用 chmod 700 与 mv -f 原子替换 lmemory", "运行 lmemory doctor 和 capture recent"],
                "atomic_replace_done",
            ),
            Some(&bound),
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r_neg_quote).unwrap()["status"], "needs_evidence");

        // Negative 2: step referencing Turn 4 (future turn after anchor) -> needs_evidence
        let r_neg_future = submit_bound(
            &vault,
            &make_args(
                vec!["使用 chmod 700 与 mv -f 原子替换 lmemory", "执行 future_only_cmd --do-not-leak"],
                "共享服务：本地共享套接字运行正常",
            ),
            Some(&bound),
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r_neg_future).unwrap()["status"], "needs_evidence");

        // Negative 3: step referencing Turn 1 (pure chat with 0 tool actions) -> needs_evidence
        let r_neg_chat = submit_bound(
            &vault,
            &make_args(
                vec!["执行 fake_deploy_step --magic", "运行 lmemory doctor 和 capture recent"],
                "共享服务：本地共享套接字运行正常",
            ),
            Some(&bound),
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r_neg_chat).unwrap()["status"], "needs_evidence");

        // Positive: multi-turn workflow spanning Turn 2 & Turn 3 promotes via finish()
        let pos_args = make_args(
            vec![
                "使用 chmod 700 与 mv -f 原子替换 ~/.local/bin/lmemory",
                "运行 python3 extras/shared-mcp/install.py restart 重启共享 MCP",
                "运行 lmemory doctor 与 lmemory capture recent 验证",
            ],
            "共享服务：本地共享套接字运行正常",
        );
        let cand_res: Value = serde_json::from_str(
            &submit_bound(&vault, &pos_args, Some(&bound)).unwrap(),
        )
        .unwrap();
        assert_eq!(cand_res["readback"], "verified", "got {cand_res}");
        let skill_files: Vec<_> = fs::read_dir(vault.join("02 经验与方法/技能"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(skill_files.len(), 1);
        let evos = recent_evolutions(&vault, 5, None);
        assert!(evos.iter().any(|e| e.kind == "skill" && e.title == "原子替换 Lmemory 并重启共享 MCP"));

        // Verify finish() removes a matching .candidate file after promotion
        let cand_path = live_dir.join(format!(
            "{}-deadbeef.candidate",
            sha256_hex(session.as_bytes())
        ));
        fs::write(&cand_path, json!({"args": pos_args, "source": bound}).to_string()).unwrap();
        finish(&vault, &session).unwrap();
        assert!(!cand_path.exists());
        assert!(!cand_path.with_extension("review").exists());

        // Negative 4: repeated generic prompt matching source.prompt_hash -> empty turns -> needs_evidence
        let mut dup_rows = base_rows.clone();
        dup_rows.push(json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-12-29T06:50:00Z","content":format!("<USER_REQUEST>\n{anchor_ask}\n</USER_REQUEST>")}));
        dup_rows.push(json!({"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"python3 check.py"}}]}));
        dup_rows.push(json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"共享服务：本地共享套接字运行正常"}));
        write_turns(&dup_rows);
        let r_dup: Value = serde_json::from_str(&submit_bound(&vault, &pos_args, Some(&bound)).unwrap()).unwrap();
        assert_eq!(r_dup["status"], "needs_evidence");

        // Negative 5: real Codex transcript with [exit=1] rejects outcome=verified
        let codex_dir = base.join("codex-sessions");
        fs::create_dir_all(&codex_dir).unwrap();
        _env.set("LMEMORY_CODEX_SESSIONS", codex_dir.to_string_lossy().into_owned());
        let csid = "11111111-2222-3333-4444-555555555555";
        let cfile = codex_dir.join(format!("rollout-2026-12-29T07-00-00-{csid}.jsonl"));
        let c_ask = "执行共享服务重启验证脚本";
        let codex_rows = [
            json!({"type":"session_meta","payload":{"id":csid,"cwd":proj_str,"source":"vscode"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":c_ask}]}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{\"cmd\":\"python3 extras/shared-mcp/install.py restart\"}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Process exited with code 1\nOutput:\nrestart failed"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"尝试重启：验证失败，exit 1"}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}),
        ];
        fs::write(&cfile, codex_rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let c_id = import::live::enqueue(&vault, "codex", csid, &cfile.to_string_lossy(), &proj_str, "prompt", c_ask).unwrap().expect("enqueue codex");
        let c_bound: Value = serde_json::from_slice(&fs::read(live_dir.join(format!("{c_id}.source"))).unwrap()).unwrap();
        let c_verified_args = json!({
            "project": proj_str,
            "session": format!("codex:{csid}"),
            "name": "原子替换 Lmemory 并重启共享 MCP",
            "trigger": "更新本机 Lmemory 二进制并重启共享 MCP",
            "steps": vec!["运行 python3 extras/shared-mcp/install.py restart", "确认验证重启失败"],
            "verification": "python3 extras/shared-mcp/install.py restart",
            "result": "尝试重启：验证失败",
            "outcome": "verified",
        }).as_object().unwrap().clone();
        let r_c_verified: Value = serde_json::from_str(&submit_bound(&vault, &c_verified_args, Some(&c_bound)).unwrap()).unwrap();
        assert_eq!(r_c_verified["status"], "needs_evidence");

        // Positive failed-outcome check: all-failed [exit=1] anchor with outcome=failed records needs_review (not dead branch)
        let mut c_failed_args = c_verified_args;
        c_failed_args.insert("outcome".into(), json!("failed"));
        let r_c_failed: Value = serde_json::from_str(&submit_bound(&vault, &c_failed_args, Some(&c_bound)).unwrap()).unwrap();
        assert_eq!(r_c_failed["readback"], "needs_review", "got {r_c_failed}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn suggest_supports_long_prompts_global_active_and_project_priority() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-reflect-sug-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(8)));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let repo = base.join("DemoApp");
        fs::create_dir_all(vault.join("02 经验与方法/技能")).unwrap();
        fs::create_dir_all(&repo).unwrap();
        _env.set("LMEMORY_STATE_DIR", base.join("state"));
        _env.set("LMEMORY_CACHE_DIR", base.join("cache"));
        _env.set("LMEMORY_EXPERIENCE", "1");
        _env.set("LMEMORY_SKILLS", "1");
        let repo_s = repo.to_string_lossy().into_owned();

        fs::write(
            vault.join("02 经验与方法/技能/global-db.md"),
            "---\ntitle: 技能｜生产库只读排查\ntype: lmemory-skill\nstatus: active\nscope: global\nskill_id: SG9\nversion: 1\nuse_when: 生产库只读排查与连接验证\n---\n\n步骤\n",
        ).unwrap();
        fs::write(
            vault.join("02 经验与方法/技能/proj-db.md"),
            format!("---\ntitle: 技能｜项目库迁移排查\ntype: lmemory-skill\nstatus: active\nscope: project\nproject: DemoApp\nproject_root: {repo_s}\nskill_id: SP9\nmanaged: auto\nversion: 2\nuse_when: 生产库只读排查与连接验证\n---\n\n步骤\n"),
        ).unwrap();

        // Long prompt (>240 chars) still matches and prefers project skill over global skill.
        let long_q = format!("生产库只读排查与连接验证 {}", "补充日志上下文".repeat(60));
        assert!(long_q.chars().count() > 240);
        let s_proj = suggest(&vault, &repo_s, &long_q).expect("project skill should match");
        assert!(s_proj.starts_with("project_skill: SP9@v2"), "got {s_proj}");

        // Another repo falls back to global active skill with `skill:` prefix.
        let other = base.join("OtherApp");
        fs::create_dir_all(&other).unwrap();
        let s_glob = suggest(&vault, &other.to_string_lossy(), &long_q).expect("global skill should match");
        assert!(s_glob.starts_with("skill: SG9@v1"), "got {s_glob}");

        let _ = fs::remove_dir_all(&base);
    }
}
