//! Reconcile only importer-owned evidence. A local review never sends text or
//! silently infers a speaker from a timestamp, a title, or a fuzzy match.
use super::*;
use crate::config::{acquire_vault_lock, cas_write_file, sha256_hex};
use crate::extract::{bind_item, MemoryItem, RawTurnRef};
use crate::markdown::{in_force, ParsedTurn, ASK_LINE_RE, ITEM_META_RE};
use crate::ops::{managed_vault_path, set_frontmatter_fields};
use serde_json::json;

fn metadata(line: &str) -> Option<Value> {
    let captures = ITEM_META_RE.captures(line)?;
    serde_json::from_str(&captures[1]).ok()
}

pub(super) use crate::markdown::pending_evidence as unverified;

pub(super) fn machine_archive(meta: &BTreeMap<String, String>) -> bool {
    meta.get("status").is_some_and(|s| s == "archived")
        && meta
            .get("review_reason")
            .is_some_and(|s| s == "machine_only")
}

// A second review can phrase the slot or label differently for the same quote.
pub(super) fn add_item(lines: &mut Vec<String>, item: &crate::extract::MemoryItem) -> bool {
    let bullet = crate::extract::format_item_bullet(item);
    for line in lines.iter() {
        if *line == bullet {
            return false;
        }
        let Some(existing) = metadata(line) else {
            continue;
        };
        if existing["val"] != item.value
            || existing["kind"] != item.kind
            || existing["old"].as_str().unwrap_or("") != item.old_value
        {
            continue;
        }
        if existing["evidence_status"] != "needs_review"
            && existing["turn_idx"] == item.turn_idx
            && existing["source_role"] == item.source_role
        {
            return false;
        }
    }
    lines.push(bullet);
    true
}

#[derive(Default, Serialize)]
struct Review {
    scanned: usize,
    changed: usize,
    cleaned_questions: usize,
    machine_turns: usize,
    archived_pages: usize,
    bound: usize,
    unverifiable: usize,
    protected: usize,
    protected_ordinals: usize,
}

// Check recorded coordinates only after the whole excerpt yielded a unique match.
fn conflict(item: &Value, turn: usize, role: &str, hm: &str, coverage: usize) -> Option<&'static str> {
    if item.get("turn_idx").is_some_and(|n| n.as_u64() != Some(turn as u64)) {
        Some("turn_conflict")
    } else if item.get("source_role").is_some_and(|r| r != role)
        || (role == "assistant" && item["kind"] != "fact") {
        Some("role_conflict")
    } else if item.get("ts").is_some_and(|ts| ts != "" && ts != hm) {
        Some("time_conflict")
    } else if role == "assistant" && item["scope"] == "global" {
        Some("scope_conflict")
    } else if turn > coverage {
        Some("outside_coverage")
    } else {
        None
    }
}

// Diagnostic matches can locate a passage, but never authorize a binding.
fn review_hint(item: &Value, turns: &[ParsedTurn], coverage: usize) -> Value {
    use crate::tokenize::{extract_anchors, identifier_position};
    let value = item["val"].as_str().unwrap_or("").trim();
    let needle = value.trim_end_matches(['。', '.', '！', '!']);
    if needle.is_empty() || needle.contains("<redacted>") || crate::redact::contains_raw_secret(value) {
        return json!({"reason":"protected"});
    }
    let tokens = extract_anchors(value);
    // A filename and its stem are one clue. Counts and dates alone cannot locate evidence.
    let anchors: Vec<_> = tokens.iter().filter(|a| a.bytes().any(|b| b.is_ascii_alphabetic())
        && !tokens.iter().any(|b| b.len() > a.len() && b.contains(a.as_str()))).collect();
    let mut explicit = None;
    let mut technical = None;
    let mut ambiguous = false;
    for (i, turn) in turns.iter().enumerate() {
        for (role, text, line) in [
            ("user", turn.ask_raw.as_str(), turn.ask_line),
            ("assistant", turn.ans_raw.as_str(), turn.ans_line),
        ] {
            if text.contains(needle) {
                if explicit.is_some() || text.matches(needle).nth(1).is_some() {
                    return json!({"reason":"ambiguous"});
                }
                let list = text.lines().any(|l| ["- ", "* ", "+ "].iter()
                    .any(|prefix| l.strip_prefix(prefix) == Some(value)));
                explicit = Some((i, role, line, text, if list { "list_line" } else { "literal" }));
            } else if anchors.len() >= 2 && explicit.is_none() && !ambiguous {
                for row in text.lines().filter(|s| anchors.iter().all(|a| identifier_position(s, a).is_some())) {
                    if technical.is_some() {
                        ambiguous = true;
                        break;
                    }
                    technical = Some((i, role, line, row, "identifiers"));
                }
            }
        }
    }
    let Some((i, role, line, text, kind)) = explicit.or(technical.filter(|_| !ambiguous)) else {
        return json!({"reason":"no_unique_match"});
    };
    let reason = conflict(item, i + 1, role, &turns[i].hm, coverage).unwrap_or_else(|| {
        if item["entity"].as_str().is_some_and(|e| !e.is_empty() && !text.contains(e)) { "entity_missing" }
        else if item["old"].as_str().is_some_and(|o| !o.is_empty() && !text.contains(o)) { "old_value_missing" }
        else { "needs_context" }
    });
    json!({"reason":reason, "match":kind, "turn":i+1, "role":role, "source_line":line})
}

fn bind_legacy(line: &str, turns: &[RawTurnRef<'_>], project: &str, agent: &str, coverage: usize, report: &mut Review) -> String {
    let Some(caps) = ITEM_META_RE.captures(line) else {
        return line.into();
    };
    let Ok(mut item) = serde_json::from_str::<Value>(&caps[1]) else {
        return line.into();
    };
    let Some(value) = item["val"].as_str() else {
        return line.into();
    };
    if value.trim().is_empty()
        || (item["turn_idx"].as_u64().is_some_and(|t| t > 0)
            && matches!(item["source_role"].as_str(), Some("user" | "assistant")))
    {
        return line.into();
    }
    let mut claim = MemoryItem {
        value: value.to_string(),
        entity: item["entity"].as_str().unwrap_or_default().into(),
        kind: item["kind"].as_str().unwrap_or_default().into(),
        old_value: item["old"].as_str().unwrap_or_default().into(),
        scope: item["scope"].as_str().unwrap_or_default().into(),
        ..Default::default()
    };
    if matches!(
        claim.kind.as_str(),
        "decision" | "preference" | "fact" | "correction"
    ) && bind_item(&mut claim, turns, 0, turns.len(), project, agent)
        && conflict(&item, claim.turn_idx, &claim.source_role, &claim.ts, coverage).is_none()
        && claim.entity == item["entity"].as_str().unwrap_or_default()
        && claim.old_value == item["old"].as_str().unwrap_or_default()
        && claim.scope == item["scope"].as_str().unwrap_or("project")
    {
        item["turn_idx"] = json!(claim.turn_idx);
        item["source_role"] = json!(claim.source_role);
        item["evidence_status"] = json!("verified");
        report.bound += 1;
    } else {
        report.unverifiable += 1;
        if item["evidence_status"] == "needs_review" {
            return line.into();
        }
        item["evidence_status"] = json!("needs_review");
    }
    let m = caps.get(1).unwrap();
    format!("{}{}{}", &line[..m.start()], item, &line[m.end()..])
}

fn clean_page(
    raw: &str,
    meta: &BTreeMap<String, String>,
    referenced: bool,
    trace: bool,
    report: &mut Review,
) -> String {
    let mut lines: Vec<String> = raw.split('\n').map(String::from).collect();
    let mut start = None;
    let mut end = lines.len();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("## ") {
            if start.is_some() {
                end = i;
                break;
            }
            if line.starts_with("## 摘录") || line.starts_with("## Excerpt") {
                start = Some(i);
            } else if !line.starts_with("## 定了什么")
                && !line.starts_with("## What was decided")
                && !line.starts_with("## 现在有效的")
            {
                break;
            }
        }
    }
    let Some(start) = start else {
        return raw.into();
    };
    // Only operate on complete question blocks. Preserve Markdown indentation
    // and blank lines in real requests, including code blocks.
    let manual = end < lines.len();
    let mut positions: Vec<usize> = (start + 1..end)
        .filter(|&i| ASK_LINE_RE.is_match(&lines[i]))
        .collect();
    if positions.is_empty()
        || meta.get("turns").and_then(|n| n.parse().ok()) != Some(positions.len())
    {
        return raw.into();
    }
    let total = positions.len();
    let coverage = meta
        .get("digest_turns")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0usize);
    let multipart = meta.get("title").is_some_and(|s| s.contains("(part "));
    // Changing ordinal positions would invalidate citations on other pages.
    let fixed_ordinals = referenced || multipart || raw.contains("\"turn_idx\"");
    let mut removed = 0;
    let mut removed_covered = 0;
    let mut changed = false;
    positions.push(end);
    for (idx, pair) in positions.windows(2).enumerate().rev() {
        // Only the importer can replace a role whose source text has been fingerprinted.
        if meta.contains_key("turn_evidence") { break; }
        let (first, limit) = (pair[0], pair[1]);
        let Some(cap) = ASK_LINE_RE.captures(&lines[first]) else {
            continue;
        };
        let content = cap.get(2).unwrap();
        let prefix = lines[first][..content.start()].to_owned();
        let mut ask = content.as_str().to_owned();
        let mut stop = first + 1;
        while stop < limit {
            let line = &lines[stop];
            if line.starts_with("  **答**")
                || line.starts_with("  **A**")
                || line.starts_with("  **Assistant**")
            {
                break;
            }
            if !line.trim().is_empty() && !line.starts_with("  ") {
                break;
            }
            ask.push('\n');
            ask.push_str(line.strip_prefix("  ").unwrap_or(line));
            stop += 1;
        }
        let clean = crate::redact::strip_host_prompt(ask.trim());
        if clean.is_empty() || is_automated_prompt(clean) {
            if fixed_ordinals {
                report.protected_ordinals += 1;
                continue;
            }
            // Never truncate or discard the sole original copy. The previous
            // generated page is checkpointed outside the searchable vault.
            lines.drain(first..limit);
            removed += 1;
            removed_covered += usize::from(idx < coverage);
            report.machine_turns += 1;
            changed = true;
        } else if clean != ask.trim() {
            lines.splice(
                first..stop,
                [format!("{prefix}{}", format_role_lines(clean))],
            );
            report.cleaned_questions += 1;
            changed = true;
        }
    }
    if removed == total
        && (manual || start > 0 && lines[..start].iter().any(|l| l.starts_with("## ")))
    {
        // Manual sections and previously distilled content require a human review.
        report.protected_ordinals += 1;
        return raw.to_owned();
    }
    if removed == total {
        report.archived_pages += 1;
        return set_frontmatter_fields(
            raw,
            &[
                ("status", "archived".into()),
                ("review_reason", "machine_only".into()),
            ],
        );
    }
    let mut attrs = Vec::new();
    if removed > 0 {
        attrs.push(("turns", (total - removed).to_string()));
        if coverage > 0 {
            attrs.push((
                "digest_turns",
                coverage.saturating_sub(removed_covered).to_string(),
            ));
        }
        let phrase = if lines[start].starts_with("## Excerpt") {
            "turns"
        } else {
            "轮"
        };
        lines[start] = lines[start].replace(
            &format!(" · {total} {phrase}"),
            &format!(" · {} {phrase}", total - removed),
        );
    }
    // The section after the generated excerpt can contain manual Q/A in any language.
    let generated_end = lines[start+1..].iter().position(|l| l.starts_with("## "))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let mut turns: Vec<_> = parse_page_turns(meta, &lines[..generated_end].join("\n"))
        .into_iter()
        .filter(|t| !t.is_digest_bullet)
        .collect();
    if multipart || turns.len() != total - removed {
        // A digest on part one may refer to later parts. Rebind only on a full review.
        turns.clear();
    }
    let evidence: Vec<_> = turns
        .iter()
        .map(|t| RawTurnRef {
            hm: &t.hm,
            ask: &t.ask_raw,
            answer: &t.ans_raw,
            actions: &[],
        })
        .collect();
    let mut digest = false;
    let mut pending = false;
    let page = trace.then(|| sha256_hex(raw.as_bytes()));
    for (idx, line) in lines[..start].iter_mut().enumerate() {
        if line.starts_with("## ") {
            digest = line.starts_with("## 定了什么")
                || line.starts_with("## What was decided")
                || line.starts_with("## 现在有效的");
        } else if digest && line.starts_with("- ") && line.contains("lmemory-item:") {
            *line = bind_legacy(
                line,
                &evidence,
                meta.get("project").map_or("", String::as_str),
                meta.get("agent").map_or("", String::as_str),
                coverage.saturating_sub(removed_covered),
                report,
            );
            pending |= unverified(line);
            if let Some(page) = &page {
                if let Some(item) = metadata(line).filter(|m| m["evidence_status"] == "needs_review") {
                    let hint = if multipart { json!({"reason":"multipart"}) }
                        else if turns.is_empty() { json!({"reason":"turns_mismatch"}) }
                        else if changed { json!({"reason":"source_edited"}) }
                        else { review_hint(&item, &turns, coverage) };
                    emit_progress(&json!({"page_sha256":page,"claim_line":idx+1,"hint":hint}).to_string());
                }
            }
        }
    }
    if let Some(first) = turns.first().filter(|_| changed || pending) {
        let title = safe_title_slug(&first.ask_raw, 40).replace('"', "'");
        if changed {
            attrs.push(("title", format!("\"{title}\"")));
            if let Some(heading) = lines[..start].iter_mut().find(|s| s.starts_with("# ")) {
                *heading = format!("# {title}");
            }
        }
        let label = if lines[start].starts_with("## Excerpt") {
            "Session excerpt"
        } else {
            "会话摘录"
        };
        let already_generic = meta.get("how").is_some_and(|how| {
            how.starts_with("会话摘录")
                || how.starts_with("Session excerpt")
                || how.starts_with("session excerpt")
        });
        if changed
            || (!already_generic
                && !lines[..start]
                    .iter()
                    .any(|line| line.starts_with("- ") && !unverified(line)))
        {
            attrs.push(("how", format!("\"{label} · {title}\"")));
        }
    }
    let edited = lines.join("\n");
    if attrs.is_empty() {
        edited
    } else {
        set_frontmatter_fields(&edited, &attrs)
    }
}

fn excerpts(vault: &Path, policy: &ImportState, dry: bool) -> Result<Review, String> {
    let mut report = Review::default();
    let trace = dry && env::var("LMEMORY_PROGRESS").as_deref() == Ok("1");
    let mut cited = HashSet::new();
    let rules = managed_vault_path(vault, &zones::guardrails_rel(vault))?;
    if rules.try_exists().map_err(|e| e.to_string())? {
        for entry in WalkDir::new(rules) {
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.file_type().is_file() || entry.path().extension().is_none_or(|e| e != "md") {
                continue;
            }
            let rule = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
            if rule.contains("evidence_turn:") {
                cited.extend(crate::markdown::extract_wikilinks(&rule));
            }
        }
    }
    let folder = managed_vault_path(vault, &zones::real(vault, FOLDER_DEFAULT))?;
    let today = crate::ops::effective_today().to_string();
    let log_root = folder
        .parent()
        .filter(|root| *root != vault)
        .unwrap_or(&folder);
    if !log_root.try_exists().map_err(|e| e.to_string())? {
        return Ok(report);
    }
    // Older Pi imports may occupy a separate folder under the same log zone.
    // Require explicit importer ownership before touching any such page.
    let depth = if log_root == folder { 1 } else { 2 };
    for entry in WalkDir::new(log_root)
        .min_depth(depth)
        .max_depth(depth)
        .into_iter()
        .filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.into_path();
        if path.is_symlink() || !path.is_file() || path.extension().is_none_or(|s| s != "md") {
            continue;
        }
        let bytes =
            crate::mcp::read_regular_md_bounded(&path).map_err(|_| "cannot read history page")?;
        let raw = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
        let (meta, _) = split_frontmatter(raw);
        let field = |key: &str| meta.get(key).map_or("", String::as_str);
        if field("type") != "session-excerpt"
            || !matches!(field("source"), MARK_SOURCE | "krouter-import")
            || field("status") != "imported"
            || meta.contains_key("manual")
            || (path.parent() != Some(&folder)
                && (field("agent") != "pi" || field("excerpt_format") != "role-lines-v2"))
            || field("session").is_empty()
            || NaiveDate::parse_from_str(field("date"), "%Y-%m-%d").is_err()
            || !in_force(&meta, &today)
        {
            continue;
        }
        if !policy.includes(field("agent"))
            || !CHANNELS.contains(&canonical_agent(field("agent")))
            || is_eval_or_temp_cwd(field("project_root"))
            || matches_exclusion(field("project_root"), &policy.exclude_roots)
            || crate::capture::session_opt_out_status(field("agent"), field("session"))?
            || crate::redact::is_outbound_secret_page(&path.to_string_lossy(), &meta)
            || !evidence_intact(raw, None, false)
        {
            report.protected += 1;
            continue;
        }
        report.scanned += 1;
        let rel = path
            .strip_prefix(vault)
            .map_err(|_| "invalid history path")?
            .to_string_lossy()
            .replace('\\', "/");
        let referenced = cited.contains(&rel) || cited.contains(rel.trim_end_matches(".md"));
        managed_vault_path(vault, &rel)?;
        let updated = clean_page(raw, &meta, referenced, trace, &mut report);
        if updated == raw {
            continue;
        }
        report.changed += 1;
        if dry {
            continue;
        }
        let sha = sha256_hex(&bytes);
        rules::backup(vault, &bytes)?;
        let _guard = acquire_vault_lock(vault).map_err(|e| e.to_string())?;
        cas_write_file(&path, Some(&sha), updated.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(report)
}

pub(super) fn run(vault: &Path, dry: bool) -> Result<Value, String> {
    if !vault.is_dir() {
        return Err("missing vault".into());
    }
    let _lock = if dry {
        None
    } else {
        Some(acquire_named_lock("import").map_err(|e| e.to_string())?)
    };
    let policy = read_import_state()?;
    if !policy.applies_to(vault) {
        return Err("different vault".into());
    }
    let rules = rules::review(vault, dry)?;
    let excerpts = excerpts(vault, &policy, dry)?;
    Ok(json!({"import": if dry {"dry-run"} else {"reviewed"},"rules":rules,"excerpts":excerpts}))
}
