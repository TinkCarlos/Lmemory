//! Local review of generated rules. A link to another project is not permission
//! to install a rule in that project, and a summary is never a user's statement.
use super::*;
use crate::config::{acquire_vault_lock, cas_write_file, norm_root_str, sha256_hex, vault_state_dir};
use crate::markdown::{extract_wikilinks, in_force, model_source_allowed, page_scope};
use crate::mcp::{percent_decode_strict, read_regular_md_bounded, resolve_safe_vault_md};
use crate::ops::{
    effective_today, extract_guardrail_fields_from_page, managed_vault_path, set_frontmatter_fields,
};
use serde_json::json;

enum Decision {
    Keep,
    Review(&'static str),
    Retire(&'static str, String),
}

// Compare encoded workspace URIs and local roots without treating escaped
// separators as directory boundaries or following a path supplied by a page.
fn normalized_root(raw: &str) -> Option<String> {
    let root = norm_root_str(raw);
    if !Path::new(&root).is_absolute() {
        return None;
    }
    let mut decoded = Vec::new();
    for segment in root.split('/') {
        let name = percent_decode_strict(segment).ok()?;
        if name.contains(['/', '\\']) || matches!(name.as_str(), "." | "..") {
            return None;
        }
        decoded.push(name);
    }
    Some(norm_root_str(&decoded.join("/")))
}

fn same_name(name: &str, source: &str) -> bool {
    if name.eq_ignore_ascii_case(source) {
        return true;
    }
    // The stored slug may have been shortened before the URI was decoded.
    let matches = |value: &str| {
        !value.contains(['/', '\\'])
            && !value.starts_with('~')
            && crate::ops::resolve_guardrail_scope(Some("project"), "", "", "", Some(value), None, false)
                .2
                .eq_ignore_ascii_case(name)
    };
    matches(source)
        || percent_decode_strict(source).is_ok_and(|decoded| matches(&decoded))
        || percent_decode_strict(name).is_ok_and(|decoded| decoded.eq_ignore_ascii_case(source))
}

fn project_check(name: &str, root: &str, source_name: &str, origin: &str, evidence: &[u8]) -> Decision {
    let stored_leaf = root.rsplit('/').next().unwrap_or_default();
    let (Some(root), Some(origin)) = (normalized_root(root), normalized_root(origin)) else {
        return Decision::Review("unverified_project_root");
    };
    if name.is_empty() || source_name.is_empty() {
        return Decision::Review("missing_project_name");
    }
    let same = same_name(name, source_name);
    if root != origin {
        if same || root.rsplit('/').next() == origin.rsplit('/').next() {
            return Decision::Review("ambiguous_project");
        }
        return Decision::Retire("source_project_mismatch", sha256_hex(evidence));
    }
    // Older generated names could stop in the middle of a percent escape.
    // Resolve those only when the full roots and both leaf names agree.
    let encoded_alias = stored_leaf.contains('%') && same_name(name, stored_leaf)
        && origin.rsplit('/').next().is_some_and(|s| s.eq_ignore_ascii_case(source_name));
    if !same && !encoded_alias {
        return Decision::Review("project_name_mismatch");
    }
    Decision::Keep
}

fn assess(vault: &Path, rel: &str, raw: &str, today: &str) -> Result<Decision, String> {
    use Decision::*;
    let (meta, body) = split_frontmatter(raw);
    let field = |k: &str| meta.get(k).map_or("", String::as_str);
    let project = page_scope(rel, &meta) == "project";
    if project && field("project_root").is_empty() {
        return Ok(Review("missing_project_root"));
    }
    if !matches!(field("source"), "lmemory-distill" | "lmemory-session-reflect" | "lmemory-guardrails-extract") {
        return Ok(Keep);
    }
    if field("occurrences") != "1"
        || ["author", "updated_at", "supersedes", "valid_from", "invalid_at", "manual"]
            .iter()
            .any(|k| meta.contains_key(*k))
        || body.matches("[[").count() != 1
        || body.lines().any(|line| line.starts_with("## "))
    {
        return Ok(Review("multiple_or_edited"));
    }
    let source_lines: Vec<_> =
        body.lines().filter(|l| l.starts_with("- 出处：来自 [[") || l.starts_with("- Source: from [[")).collect();
    let [line] = source_lines.as_slice() else {
        return Ok(Review("unverified_source"));
    };
    let targets = extract_wikilinks(line);
    let [link] = targets.as_slice() else {
        return Ok(Review("unverified_source"));
    };
    let source = format!("{}.md", link.strip_suffix(".md").unwrap_or(link));
    let Ok((path, _, canon)) = resolve_safe_vault_md(vault, &source) else {
        return Ok(Review("source_unavailable"));
    };
    if Path::new(&canon).parent() != Some(Path::new(FOLDER_DEFAULT)) || !path.is_file() {
        return Ok(Review("unverified_source"));
    }
    let bytes = read_regular_md_bounded(&path).map_err(|_| "cannot read rule evidence")?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "invalid rule evidence")?;
    let (src, _) = split_frontmatter(text);
    let attr = |k: &str| src.get(k).map_or("", String::as_str);
    if attr("type") != "session-excerpt"
        || !matches!(attr("source"), MARK_SOURCE | "krouter-import")
        || attr("status") != "imported"
        || attr("session").is_empty()
        || !CHANNELS.contains(&canonical_agent(attr("agent")))
        || NaiveDate::parse_from_str(attr("date"), "%Y-%m-%d").is_err()
        || !in_force(&src, today)
        || !model_source_allowed(&canon, &src, true)
        || is_eval_or_temp_cwd(attr("project_root"))
    {
        return Ok(Review("unverified_source"));
    }
    let turns: Vec<_> = parse_page_turns(&src, text.split("\n## 补录原对话").next().unwrap_or(text))
        .into_iter()
        .filter(|t| !t.is_digest_bullet)
        .collect();
    if turns.is_empty()
        || attr("turns").parse().ok() != Some(turns.len())
        || turns.iter().any(|t| has_no_capture_marker(&t.ask_raw) || is_eval_prompt_text(&t.ask_raw))
    {
        return Ok(Review("unverified_turns"));
    }
    let (_, _, rule, _) = extract_guardrail_fields_from_page(raw);
    if rule.is_empty()
        || crate::redact::contains_raw_secret(&rule)
        || !body.lines().any(|l| {
            l.strip_prefix("# 防错规则：").or_else(|| l.strip_prefix("# Guardrail: ")) == Some(rule.as_str())
        })
        || !field("how").ends_with(&rule.replace('"', "'"))
    {
        return Ok(Review("unverified_rule"));
    }
    if project {
        let origin =
            project_check(field("project"), field("project_root"), attr("project"), attr("project_root"), &bytes);
        if !matches!(origin, Keep) {
            return Ok(origin);
        }
    }
    // evidence_turn is one-based within the linked part. Exclude digest bullets
    // and supplemental notes; never search assistant text for a matching rule.
    let Some(idx) = field("evidence_turn").parse::<usize>().ok().and_then(|n| n.checked_sub(1)) else {
        if turns.iter().any(|t| t.ans_raw.contains(&rule)) && !turns.iter().any(|t| t.ask_raw.contains(&rule)) {
            return Ok(Review("assistant_only"));
        }
        return Ok(Review("legacy_unbound"));
    };
    let Some(turn) = turns.get(idx) else {
        return Ok(Review("turn_unavailable"));
    };
    let ask = turn.ask_raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let at = field("evidence_at");
    if ask != rule || (at != attr("date") && at != format!("{}T{}", attr("date"), turn.hm)) {
        return Ok(Review("turn_changed"));
    }
    if crate::extract::automatic_rule_category(&turn.ask_raw).is_none() {
        if field("scope_confidence") == "uncertain" {
            return Ok(Retire("unsupported_activation", sha256_hex(&bytes)));
        }
        return Ok(Review("uncertain_intent"));
    }
    Ok(Keep)
}

// Keep the local index private: even the filename of an old page can contain
// the beginning of a personal message. Only counts and a digest leave here.
fn archive(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let rel = file.strip_prefix(state_dir()).map_err(|_| "invalid history report path")?;
    let path = managed_vault_path(&state_dir(), &rel.to_string_lossy())?;
    let dir = path.parent().ok_or("missing history report directory")?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&fs::metadata(dir).map_err(|e| e.to_string())?.permissions())
        & 0o077
        != 0
    {
        return Err("history report directory must be private".into());
    }
    if !path.try_exists().map_err(|e| e.to_string())? {
        match cas_write_file(&path, None, bytes) {
            Ok(()) | Err(crate::config::CasWriteError::AlreadyExists) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    if fs::read(path).map_err(|e| e.to_string())? != bytes {
        return Err("history review readback failed".into());
    }
    Ok(())
}

pub(super) fn backup(vault: &Path, bytes: &[u8]) -> Result<(), String> {
    let file = vault_state_dir(vault).join("review-originals").join(format!("{}.md", sha256_hex(bytes)));
    archive(&file, bytes)
}

pub(super) fn review(vault: &Path, dry_run: bool) -> Result<Value, String> {
    let _guard = if dry_run { None } else { Some(acquire_vault_lock(vault).map_err(|e| e.to_string())?) };
    let today = effective_today().to_string();
    let dir = managed_vault_path(vault, &zones::guardrails_rel(vault))?;
    let mut findings = Vec::new();
    let mut reasons = BTreeMap::<&str, usize>::new();
    let mut scanned = 0;
    let mut changes = Vec::new();
    if dir.try_exists().map_err(|e| e.to_string())? {
        for entry in WalkDir::new(&dir).sort_by_file_name() {
            let entry = entry.map_err(|_| "cannot scan guardrails")?;
            if entry.file_type().is_symlink() {
                return Err("linked guardrail".into());
            }
            if !entry.file_type().is_file() || entry.path().extension().is_none_or(|s| s != "md") {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(vault)
                .map_err(|_| "external guardrail")?
                .to_string_lossy()
                .replace('\\', "/");
            let path = managed_vault_path(vault, &rel)?;
            let bytes = read_regular_md_bounded(&path).map_err(|_| "cannot read guardrail")?;
            let raw = std::str::from_utf8(&bytes).map_err(|_| "invalid guardrail")?;
            let meta = split_frontmatter(raw).0;
            let canon = zones::canon(vault, &rel);
            if meta.get("type").is_none_or(|t| t != "guardrail")
                || meta.get("status").is_none_or(|s| s != "active")
                || !in_force(&meta, &today)
                || !model_source_allowed(&canon, &meta, true)
            {
                continue;
            }
            scanned += 1;
            let (reason, evidence) = match assess(vault, &canon, raw, &today)? {
                Decision::Keep => continue,
                Decision::Review(reason) => (reason, None),
                Decision::Retire(reason, digest) => (reason, Some(digest)),
            };
            *reasons.entry(reason).or_default() += 1;
            let sha = sha256_hex(&bytes);
            findings.push(json!({"page":rel,"sha256":sha,"reason":reason,"retire":evidence.is_some(),"evidence_sha256":evidence}));
            if let Some(digest) = evidence {
                changes.push((rel, sha, reason, digest));
            }
        }
    }
    let report = serde_json::to_vec(&findings).map_err(|e| e.to_string())?;
    let id = sha256_hex(&report);
    if !dry_run && !findings.is_empty() {
        archive(&vault_state_dir(vault).join("rule-review/history").join(format!("{id}.json")), &report)?;
        for (rel, sha, reason, digest) in &changes {
            let path = managed_vault_path(vault, rel)?;
            let bytes = read_regular_md_bounded(&path).map_err(|_| "cannot reread guardrail")?;
            let raw = std::str::from_utf8(&bytes).map_err(|_| "invalid guardrail")?;
            let decision = assess(vault, &zones::canon(vault, rel), raw, &today)?;
            if sha256_hex(&bytes) != *sha
                || !matches!(decision, Decision::Retire(r, d) if r == *reason && d == *digest)
            {
                return Err("rule or source changed during review".into());
            }
            backup(vault, &bytes)?;
            let updated = set_frontmatter_fields(
                raw,
                &[("status", "retired".into()), ("retired", today.clone()), ("review_reason", (*reason).into())],
            );
            cas_write_file(&path, Some(sha), updated.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    Ok(json!({"scanned":scanned,"reasons":reasons,"report_id":id,
        "needs_review":findings.len(),"would_retire":changes.len(),"retired":if dry_run {0} else {changes.len()}}))
}
