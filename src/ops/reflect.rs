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
    if root.is_empty() || !skills_on() || q.chars().count() > 240 || import::excluded_project(root)
    {
        return None;
    }
    let norm = compact_norm(q);
    if norm.chars().count() < 3 {
        return None;
    }
    let (qt, qg) = corr_words(q);
    let mut found = Vec::new();
    for s in load_skills(v, false) {
        if s.scope != "project"
            || s.project_root != root
            || s.status != "active"
            || s.managed != "auto"
        {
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
        if score >= 62 && local_project_skill(v, &s, &root) && !feedback_path(v, root, &s).exists()
        {
            found.push((score, s));
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.0));
    if found.len() > 1 && found[0].0 == found[1].0 {
        return None;
    }
    found.into_iter().next().map(|r| r.1)
}
pub(crate) fn suggest(v: &Path, root: &str, q: &str) -> Option<String> {
    let sk = best(v, root, q)?;
    Some(format!(
        "project_skill: {}@v{} {} (lmemory_skill id={} cwd={root})",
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
    let verified = turns.last().is_some_and(|t| {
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
        if !failed
            && t.actions
                .iter()
                .any(|a| a.contains("[exit=") && !a.contains("[exit=0]"))
        {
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
            .any(|k| t.answer.to_lowercase().contains(k))
        {
            return false;
        }
        let action_words = t
            .actions
            .iter()
            .filter(|a| !a.contains("[exit=") || a.contains("[exit=0]"))
            .map(|s| s.replace(['/', '.', ':'], " "))
            .collect::<Vec<_>>()
            .join(" ");
        let (t1, g1) = corr_words(&action_words);
        let (t2, g2) = corr_words(&w.steps.join(" "));
        if t1.intersection(&t2).count() + g1.intersection(&g2).count() < 2 {
            return false;
        }
        if evidence.chars().count() < 5
            || t.actions.is_empty()
            || !compact_norm(&t.answer).contains(&evidence)
        {
            return false;
        }
        let actions = t.actions.join(" ");
        let (words, grams) = corr_words(&format!(
            "{} {} {}",
            actions,
            actions.replace(['/', '.', ':'], " "),
            t.answer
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
