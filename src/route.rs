use crate::canonical;
use crate::config::{env_flag_on, expand_tilde, no_query_log, sha256_hex, state_dir, strict_mode, ROUTES};
use crate::index;
use crate::markdown::split_frontmatter;
use crate::recall::{self, KbHit, RecallProjectCtx, RecallResult, COMPACT_LIMIT, DEFAULT_LIMIT};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{compact_norm, fold_latin};
use crate::zones;
use chrono::Utc;
use rusqlite::Connection;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use walkdir::WalkDir;

pub const RECEIPT_VERSION: &str = "knowledge-route-v2";

fn scope_for_route(vault: &Path, route: &str) -> String {
    match route {
        "preference" => zones::real(vault, "02 经验与方法/Agent/用户偏好与工作约束.md"),
        "correction" => zones::guardrails_rel(vault),
        "memory" => zones::real(vault, "90 系统文件/Agent记忆/可靠记忆索引.md"),
        "project" => zones::real(vault, "01 项目"),
        _ => String::new(),
    }
}

fn hit_belongs_to_other_project(
    vault: &Path,
    rel: &str,
    query: &str,
    project_ctx: Option<&RecallProjectCtx>,
    only_guardrail: bool,
) -> bool {
    let Some(ctx) = project_ctx else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(vault.join(rel)) else {
        return false;
    };
    let (meta, _) = split_frontmatter(&raw);
    let doc_type = meta.get("type").map(String::as_str).unwrap_or("");
    let doc_scope = meta.get("scope").map(|s| s.trim().to_lowercase()).unwrap_or_default();
    if only_guardrail {
        if doc_type != "guardrail" || doc_scope != "project" {
            return false;
        }
    } else if doc_scope == "global" {
        return false;
    }
    let doc_proj = meta.get("project").map(String::as_str).unwrap_or("");
    let doc_root = meta.get("project_root").map(String::as_str).unwrap_or("");
    if only_guardrail {
        if ctx.matches_doc(doc_proj, doc_root) {
            return false;
        }
    } else {
        if doc_proj.is_empty() && doc_root.is_empty() {
            return false;
        }
        if ctx.matches_doc(doc_proj, doc_root) {
            return false;
        }
    }
    let explicitly_asked = !doc_proj.is_empty()
        && query.to_lowercase().contains(&doc_proj.to_lowercase());
    !explicitly_asked
}

fn log_query(route: &str, query: &str, status: &str, top: &str, conf: &str, pages: &[String]) {
    if no_query_log() || query.trim().is_empty() {
        return;
    }
    let dir = state_dir();
    let _ = fs::create_dir_all(&dir);
    let p = dir.join("queries.jsonl");
    let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut obj = serde_json::json!({
        "ts": ts,
        "route": route,
        "q": redact(query),
        "status": status,
        "top": top,
        "confidence": conf,
    });
    if !pages.is_empty() {
        obj["pages"] = serde_json::json!(pages);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}", obj);
    }
}

fn format_kb_block(out: &mut Vec<String>, kb: &[KbHit], lang: &str, max_lines: usize) {
    if kb.is_empty() {
        return;
    }
    if lang == "en" {
        out.push("knowledge_base: reference material someone else wrote (a source to cite, not your own decision)".to_string());
    } else {
        out.push("knowledge_base: 别人写的参考资料（可引用出处，不算你定过的事）".to_string());
    }
    for k in kb {
        out.push(format!("- {} kb={} score={}", k.rel, k.kb, k.score));
        if !k.title.is_empty() {
            out.push(format!("  title: {}", k.title));
        }
        if !k.source.is_empty() {
            out.push(format!("  source: {}", k.source));
        }
        for sn in k.snippets.iter().take(max_lines) {
            out.push(format!("  L{}: {}", sn.line, sn.text));
        }
    }
}

fn emit_full_receipt_header(
    out: &mut Vec<String>,
    vault: &Path,
    route: &str,
    query: &str,
    retrieval_status: &str,
    source_abs: Option<&Path>,
) {
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    out.push(format!("receipt_version: {RECEIPT_VERSION}"));
    out.push(format!("observed_at: {now}"));
    out.push(format!("requested_route: {route}"));
    out.push(format!("query: {}", redact(query)));
    out.push(format!("retrieval_status: {retrieval_status}"));
    if let Some(src) = source_abs {
        out.push(format!("source: {}", src.display()));
        if src.is_file() {
            if let Ok(bytes) = fs::read(src) {
                if let Ok(txt) = std::str::from_utf8(&bytes) {
                    let (meta, _) = split_frontmatter(txt);
                    if let Some(st) = meta.get("status") {
                        out.push(format!("source_status: {st}"));
                    }
                    if let Some(va) = meta.get("verified_at") {
                        out.push(format!("source_verified_at: {va}"));
                    }
                }
                out.push(format!("source_sha256: {}", sha256_hex(&bytes)));
            }
        }
    } else {
        out.push(format!("source: {}", vault.display()));
    }
    let (mp, mp_exists) = canonical::map_path_for(vault);
    if mp_exists {
        out.push(format!("canonical_map: {}", mp.display()));
        if let Ok(b) = fs::read(&mp) {
            out.push(format!("canonical_map_sha256: {}", sha256_hex(&b)));
        }
    }
    let sub_p = zones::path(vault, "90 系统文件/自动化/下意识.md");
    if sub_p.is_file() {
        out.push(format!("subconscious: {}", sub_p.display()));
        if let Ok(b) = fs::read(&sub_p) {
            out.push(format!("subconscious_sha256: {}", sha256_hex(&b)));
            let qrows = String::from_utf8_lossy(&b)
                .lines()
                .filter(|l| l.starts_with("| Q") || l.starts_with("Q"))
                .count();
            out.push(format!("subconscious_rows: {qrows}"));
        }
    } else {
        out.push("subconscious: missing".to_string());
    }
}

fn bounded_literal_fallback(
    vault: &Path,
    query: &str,
    asked: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|w| w.chars().count() >= 3)
        .take(3)
        .map(fold_latin)
        .collect();
    if terms.is_empty() {
        return out;
    }
    let exp_dir = zones::experience_rel(vault);
    let sk_dir = zones::skills_rel(vault);
    for e in WalkDir::new(vault)
        .into_iter()
        .filter_entry(|d| {
            let n = d.file_name().to_string_lossy();
            d.depth() == 0
                || (!n.starts_with('.')
                    && !matches!(n.as_ref(), "Clippings" | "迁移备份" | "node_modules" | "target"))
        })
        .flatten()
    {
        if !e.file_type().is_file() || e.path().extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Ok(rp) = e.path().strip_prefix(vault) else {
            continue;
        };
        let rel = rp.to_string_lossy().replace('\\', "/");
        if asked.contains(&rel)
            || rel.starts_with(&format!("{exp_dir}/"))
            || rel.starts_with(&format!("{sk_dir}/"))
            || crate::kb::is_kb_rel(vault, &rel)
        {
            continue;
        }
        let Ok(txt) = fs::read_to_string(e.path()) else {
            continue;
        };
        let (meta, _) = split_frontmatter(&txt);
        let canon = zones::canon(vault, &rel);
        if is_secret_page(&canon, &meta) {
            continue;
        }
        let mut file_hits = 0usize;
        for (idx, line) in txt.lines().enumerate() {
            let low = fold_latin(line);
            if terms.iter().any(|t| low.contains(t)) {
                out.push(format!("{rel}:{}: {}", idx + 1, redact(line.trim())));
                file_hits += 1;
                if file_hits >= 4 || out.len() >= 24 {
                    break;
                }
            }
        }
        if out.len() >= 24 {
            out.push("[truncated after 24 lines]".to_string());
            break;
        }
    }
    out
}

pub fn run_status_route(vault: &Path) -> String {
    let mut lines = Vec::new();
    lines.push(format!("receipt_version: {RECEIPT_VERSION}"));
    lines.push(format!(
        "observed_at: {}",
        Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
    ));
    lines.push(format!("vault: {}", vault.display()));
    lines.push("status: active".to_string());

    let home = zones::path(vault, "Agent第二大脑.md");
    if let Ok(txt) = fs::read_to_string(&home) {
        let (meta, _) = split_frontmatter(&txt);
        for k in ["status", "updated", "owner"] {
            if let Some(v) = meta.get(k) {
                lines.push(format!("home_{k}: {v}"));
            }
        }
    }
    let health_p = zones::path(vault, "90 系统文件/自动化/日更健康.md");
    if let Ok(txt) = fs::read_to_string(&health_p) {
        let (meta, _) = split_frontmatter(&txt);
        for k in [
            "health",
            "lamp",
            "self_evolution_key",
            "lmemory_writer",
            "daily_seal_status",
            "daily_seal_target",
            "daily_seal_at",
            "daily_seal_last_ok",
            "nightly",
            "nightly_at",
            "nightly_last_ok_at",
            "host_action",
        ] {
            if let Some(v) = meta.get(k) {
                lines.push(format!("{k}: {v}"));
            }
        }
    } else {
        lines.push("lamp: unused".to_string());
        lines.push("self_evolution_key: missing".to_string());
    }
    let bstat = crate::ops::backup_status_summary();
    lines.push(format!("backup: {bstat}"));
    lines.join("\n")
}

pub fn execute_route(
    vault: &Path,
    con: &mut Connection,
    route: &str,
    query: &str,
    compact: bool,
) -> Result<String, String> {
    execute_route_opts(vault, con, route, query, compact, true)
}

pub fn execute_route_opts(
    vault: &Path,
    con: &mut Connection,
    route: &str,
    query: &str,
    compact: bool,
    refresh_first: bool,
) -> Result<String, String> {
    execute_route_with_project(vault, con, route, query, compact, refresh_first, None)
}

pub fn execute_route_with_project(
    vault: &Path,
    con: &mut Connection,
    route: &str,
    query: &str,
    compact: bool,
    refresh_first: bool,
    project_ctx: Option<&RecallProjectCtx>,
) -> Result<String, String> {
    if route == "status" {
        return Ok(run_status_route(vault));
    }
    if route == "topics" {
        let rows = crate::ops::standing_topics_text(vault, query.trim());
        return Ok(rows);
    }
    if !ROUTES.contains(&route) {
        return Err(format!(
            "route must be one of {}",
            ROUTES.join(", ")
        ));
    }

    let vlang = zones::lang(vault);
    let alias_rows = canonical::load_rows(vault);

    if route == "suggest" {
        let mut out = Vec::new();
        if !compact {
            emit_full_receipt_header(&mut out, vault, route, query, "suggest-complete", None);
        }
        match canonical::try_lock(vault, query, &alias_rows) {
            Err(tie) => {
                out.push("conflict: yes".to_string());
                out.push("conflict_kind: alias_tie".to_string());
                out.push(format!("conflict_left: {} -> {}", tie.left_alias, tie.left_rel));
                out.push(format!(
                    "conflict_right: {} -> {}",
                    tie.right_alias, tie.right_rel
                ));
            }
            Ok(_) => out.push("conflict: no".to_string()),
        }
        out.push("canonical_match: false".to_string());
        let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
        if !sugs.is_empty() {
            out.push("suggestions:".to_string());
            for s in sugs {
                out.push(format!(
                    "- {} alias={} source={} score={}",
                    s.id, s.alias, s.rel, s.score
                ));
            }
        }
        return Ok(out.join("\n"));
    }

    if query.trim().is_empty() {
        return Err("query is required".to_string());
    }

    // 1. Canonical Alias Lock Check
    let mut lock_tie = None;
    match canonical::try_lock(vault, query, &alias_rows) {
        Ok(Some(hit)) => {
            let scope_rel = scope_for_route(vault, route);
            let scope_ok = scope_rel.is_empty()
                || hit.rel == scope_rel
                || hit.rel.starts_with(&format!("{scope_rel}/"));
            if scope_ok && !hit_belongs_to_other_project(vault, &hit.rel, query, project_ctx, true) {
                let mut out = Vec::new();
                if compact {
                    out.push("memory: direct".to_string());
                    out.push("canonical_match: true".to_string());
                    out.push(format!("source: {}", hit.rel));
                    out.push(format!("canonical_source: {}", hit.rel));
                    if hit.correction_first {
                        out.push("correction_first: yes".to_string());
                    }
                    out.push(format!("how: {}", hit.anchor));
                } else {
                    out.push(if vlang == "en" {
                        "memory: direct (your memory states this: answer from the page below and cite it)".to_string()
                    } else {
                        "memory: direct（你的记忆明确记载了这件事：按下面这一页作答并注明出处）".to_string()
                    });
                    let abs_src = vault.join(&hit.rel);
                    emit_full_receipt_header(
                        &mut out,
                        vault,
                        route,
                        query,
                        "canonical-match",
                        Some(&abs_src),
                    );
                    out.push("route: canonical".to_string());
                    out.push(format!("canonical_id: {}", hit.id));
                    out.push(format!("canonical_source: {}", abs_src.display()));
                    out.push("canonical_match: true".to_string());
                    if hit.correction_first {
                        out.push("correction_first: yes".to_string());
                    }
                    out.push(format!("how: {}", hit.anchor));
                    out.push("open_page: only if how does not close the question".to_string());
                }
                log_query(route, query, "canonical-match", &hit.rel, "high", &[hit.rel.clone()]);
                return Ok(out.join("\n"));
            }
        }
        Err(tie) => lock_tie = Some(tie),
        Ok(None) => {}
    }

    // 2. Ranked Multi-Granularity Recall (with automatic widening from narrow route scope to whole vault)
    let limit = if compact { COMPACT_LIMIT } else { DEFAULT_LIMIT };
    let scope_rel = scope_for_route(vault, route);
    let single_file_scope = !scope_rel.is_empty() && scope_rel.ends_with(".md");
    let lines_budget = if single_file_scope { 4 } else { 1 };

    let mut widened = false;
    let mut res: RecallResult = recall::recall_with_project(
        vault,
        con,
        query,
        &scope_rel,
        limit,
        lines_budget,
        refresh_first,
        true,
        project_ctx,
    );
    if route == "correction" && (res.hits.is_empty() || res.confidence == "none") {
        let legacy_corr = zones::real(vault, "90 系统文件/Agent记忆/纠错与取代记录.md");
        let legacy_res = recall::recall_with_project(
            vault,
            con,
            query,
            &legacy_corr,
            limit,
            4,
            false,
            true,
            project_ctx,
        );
        if !legacy_res.hits.is_empty() && legacy_res.confidence != "none" {
            res = legacy_res;
        }
    }
    if (res.hits.is_empty() || res.confidence == "none") && !scope_rel.is_empty() {
        let mut wide_res =
            recall::recall_with_project(vault, con, query, "", limit, 1, false, true, project_ctx);
        if route == "correction" && project_ctx.is_some() {
            wide_res.hits.retain(|h| !hit_belongs_to_other_project(vault, &h.rel, query, project_ctx, false));
            if wide_res.hits.is_empty() {
                wide_res.confidence = "none".to_string();
            }
        }
        if !wide_res.hits.is_empty() && wide_res.confidence != "none" {
            widened = true;
            res = wide_res;
        } else if res.kb.is_empty() && !wide_res.kb.is_empty() {
            res.kb = wide_res.kb;
            res.kb_confidence = wide_res.kb_confidence;
        }
    }
    if project_ctx.is_some() && !res.assoc.is_empty() {
        let only_g = route != "correction";
        res.assoc
            .retain(|a| !hit_belongs_to_other_project(vault, &a.rel, query, project_ctx, only_g));
    }

    let strict = strict_mode(vault);
    let is_single_hist_direct = res.history_matches == Some(1) && !res.hits.is_empty();
    let folded_by_strict =
        strict && res.confidence != "none" && !res.hits.is_empty() && !is_single_hist_direct;

    let mut out = Vec::new();

    if res.confidence == "none" || res.hits.is_empty() || folded_by_strict {
        // Refusal or Strict-Mode Folded Related
        let kb_only = !res.kb.is_empty();
        if compact {
            out.push("memory: none".to_string());
        } else if folded_by_strict {
            out.push(if vlang == "en" {
                "memory: none (strict mode: only related pages matched, not a direct answer; say the memory does not have it)".to_string()
            } else {
                "memory: none（严格模式：只找到相关页，没有直接定论；告诉用户记忆里没有）".to_string()
            });
        } else if kb_only {
            out.push(if vlang == "en" {
                "memory: none (your memory has nothing on this; only reference material in knowledge_base matched)".to_string()
            } else {
                "memory: none（你的记忆里没有这件事；只有 knowledge_base 参考资料对上了）".to_string()
            });
        } else {
            out.push(if vlang == "en" {
                "memory: none (your memory does not have this: tell the user so instead of guessing)".to_string()
            } else {
                "memory: none（你的记忆里没有这件事：直接告诉用户没有，不要猜）".to_string()
            });
        }

        if !compact {
            emit_full_receipt_header(
                &mut out,
                vault,
                route,
                query,
                "bounded-literal-search-complete",
                None,
            );
            out.push(if lock_tie.is_some() {
                "conflict: yes".to_string()
            } else {
                "conflict: no".to_string()
            });
            out.push("canonical_match: false".to_string());
            let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
            if !sugs.is_empty() {
                out.push("suggestions:".to_string());
                for s in sugs {
                    out.push(format!(
                        "- {} alias={} source={} score={}",
                        s.id, s.alias, s.rel, s.score
                    ));
                }
            }
            out.push(format!("route: {route}"));
            let abs_scope = if scope_rel.is_empty() {
                vault.to_path_buf()
            } else {
                vault.join(&scope_rel)
            };
            out.push(format!("scope: {}", abs_scope.display()));
        }

        if !res.asked.is_empty() && !folded_by_strict {
            out.push(format!(
                "recall_note: you asked this before ({}), but no answer was recorded then; that page holds only your question, so it is not evidence. The vault does not know: say so.",
                res.asked.join(", ")
            ));
        }
        if !res.missing_identifiers.is_empty() {
            out.push(format!(
                "recall_note: no matching memory page contains the complete identifiers: {}",
                res.missing_identifiers.join(", ")
            ));
        }

        if compact {
            out.push("recall: none".to_string());
        } else {
            out.push("recall: none (no page covers enough of the question; do not guess)".to_string());
        }

        if folded_by_strict {
            let rel_list: Vec<String> = res
                .hits
                .iter()
                .filter(|h| h.tier != "dead")
                .map(|h| h.rel.clone())
                .collect();
            if !rel_list.is_empty() {
                if vlang == "en" {
                    out.push(format!(
                        "related_pages: {} (strict mode: not evidence; say the memory does not have it)",
                        rel_list.join("; ")
                    ));
                } else {
                    out.push(format!(
                        "related_pages: {}（严格模式：不算直接证据；告诉用户记忆里没有）",
                        rel_list.join("; ")
                    ));
                }
            }
        } else if env_flag_on("LMEMORY_NEAREST", false) {
            let opened = recall::recall(vault, con, query, "", 5, 0, false, false);
            let near: Vec<String> = opened
                .hits
                .into_iter()
                .filter(|h| matches!(h.tier.as_str(), "rule" | "project" | "topic"))
                .map(|h| h.rel)
                .collect();
            if !near.is_empty() {
                out.push(format!("nearest_pages: {}", near.join("; ")));
            }
        }

        format_kb_block(&mut out, &res.kb, vlang, 2);

        if !compact && !folded_by_strict {
            let lit = bounded_literal_fallback(vault, query, &res.asked);
            if !lit.is_empty() {
                out.extend(lit);
            }
        }

        log_query(route, query, "bounded-literal-search-complete", "", "none", &[]);
        return Ok(out.join("\n"));
    }

    // 3. Active Recall Hit (`direct` if single verified history match, else `related`)
    if is_single_hist_direct {
        out.push(if compact {
            "memory: direct".to_string()
        } else if vlang == "en" {
            "memory: direct (verified recorded answer for this exact question and date)".to_string()
        } else {
            "memory: direct（库里记下了这一天对同一问题的明确回答）".to_string()
        });
    } else if compact {
        out.push("memory: related (quote matching line; if snippet is partial, read listed vault page to verify before saying not in memory)".to_string());
    } else if vlang == "en" {
        out.push("memory: related (your memory has no direct answer to this, only related pages. Answer only if one of the pages below has a sentence that answers the question outright: quote that sentence and its page. If none does, tell the user the memory does not have it.)".to_string());
    } else {
        out.push("memory: related（你的记忆里没有这件事的直接答案，只有相关的页。只有当下面某一页里有一句话直接回答了问题时才作答，并引出那一句和出处；引不出这样一句，就告诉用户记忆里没有。）".to_string());
    }

    if !compact {
        emit_full_receipt_header(
            &mut out,
            vault,
            route,
            query,
            if widened {
                "ranked-recall-complete+widened"
            } else {
                "ranked-recall-complete"
            },
            None,
        );
        out.push(if lock_tie.is_some() {
            "conflict: yes".to_string()
        } else {
            "conflict: no".to_string()
        });
        out.push("canonical_match: false".to_string());
        let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
        if !sugs.is_empty() {
            out.push("suggestions:".to_string());
            for s in sugs {
                out.push(format!(
                    "- {} alias={} source={} score={}",
                    s.id, s.alias, s.rel, s.score
                ));
            }
        }
        out.push(format!("route: {route}"));
        let abs_scope = if scope_rel.is_empty() || widened {
            vault.to_path_buf()
        } else {
            vault.join(&scope_rel)
        };
        out.push(format!("scope: {}", abs_scope.display()));
    }

    if widened {
        out.push(if compact {
            "scope_widened: vault".to_string()
        } else {
            "scope_widened: vault (the route scope had no page covering this question)".to_string()
        });
    }

    if !compact {
        out.push(format!("recall_confidence: {}", res.confidence));
        out.push(format!("recall_margin: {}", res.margin));
        out.push(format!("recall_strong_terms: {}", res.strong));
    }

    if let Some(ref note) = res.unseen_note {
        out.push(format!("recall_note: {note}"));
    } else if res.partial {
        out.push("recall_note: partial match (only one content word matched; verify carefully)".to_string());
    }

    if let Some(ref ci) = res.conflict {
        out.push(format!(
            "recall_conflict: {} ({}) is newer than {} ({}); answer from the newer page",
            ci.newer, ci.newer_day, ci.older, ci.older_day
        ));
    }

    out.push("recall:".to_string());
    for h in &res.hits {
        let mut head = format!("- {} tier={}", h.rel, h.tier);
        if !h.status.is_empty() {
            head.push_str(&format!(" status={}", h.status));
        }
        if let Some(ref cf) = h.conflict {
            head.push_str(&format!(" conflict={cf}"));
        }
        head.push_str(&format!(" score={}", h.score));
        out.push(head);

        if let Some(ref ga) = h.generated_answer {
            out.push(format!("  answer (generated): {ga}"));
        }
        if !h.how.is_empty() {
            out.push(format!("  how: {}", h.how));
        }
        let norm_how = compact_norm(&h.how);
        for sn in &h.snippets {
            if compact && !norm_how.is_empty() && compact_norm(&sn.text) == norm_how {
                continue;
            }
            if let Some(end_l) = sn.end_line {
                out.push(format!("  L{} (passage L{}-L{}): {}", sn.line, sn.line, end_l, sn.text));
            } else {
                out.push(format!("  L{}: {}", sn.line, sn.text));
            }
        }
    }

    if !res.assoc.is_empty() {
        let assoc_take = if compact { 1 } else { res.assoc.len() };
        if compact {
            out.push("associated:".to_string());
        } else {
            out.push("associated: pages connected to the hits above that the question did not name; read one only if the hits leave part of the question open".to_string());
        }
        for a in res.assoc.iter().take(assoc_take) {
            let mut head = format!("- {} tier={}", a.rel, a.tier);
            if !a.status.is_empty() {
                head.push_str(&format!(" status={}", a.status));
            }
            head.push_str(&format!(" assoc={}", a.score));
            out.push(head);
            let via_str: Vec<String> = a
                .via
                .iter()
                .map(|v| match v.kind.as_str() {
                    "link" => format!("linked with {}", v.from),
                    "supersedes" => format!("replaces or replaced by {}", v.from),
                    "session" => format!("same session as {}", v.from),
                    "day" => format!("same day as {}", v.from),
                    "cocite" => format!("co-cited with {}", v.from),
                    "words" => format!("shares words with {} ({})", v.from, v.words.join(", ")),
                    other => format!("{other} {}", v.from),
                })
                .collect();
            if !via_str.is_empty() {
                out.push(format!("  via: {}", via_str.join("; ")));
            }
            if !a.how.is_empty() {
                out.push(format!("  how: {}", a.how));
            }
        }
    }

    format_kb_block(&mut out, &res.kb, vlang, 1);

    if compact {
        out.push("open_page: read top hit in vault if snippet leaves part of the question open".to_string());
    } else {
        out.push("open_page: read any relevant listed page needed to verify a sentence that answers the question".to_string());
    }

    let live_pages: Vec<String> = res
        .hits
        .iter()
        .filter(|h| h.tier != "dead")
        .map(|h| h.rel.clone())
        .collect();
    let top_rel = live_pages.first().map(String::as_str).unwrap_or("");
    log_query(
        route,
        query,
        if widened {
            "ranked-recall-complete+widened"
        } else {
            "ranked-recall-complete"
        },
        top_rel,
        &res.confidence,
        &live_pages,
    );

    Ok(out.join("\n"))
}

pub fn cli_route(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut compact = env::var("LMEMORY_COMPACT").ok().as_deref() == Some("1");
    let mut proj_arg = String::new();
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--compact" => {
                compact = true;
                i += 1;
            }
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--project" | "--cwd" if i + 1 < args.len() => {
                proj_arg = args[i + 1].clone();
                i += 2;
            }
            other => {
                pos.push(other.to_string());
                i += 1;
            }
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("No vault configured: set LMEMORY_VAULT or pass --vault");
        return 2;
    };
    if !v.is_dir() {
        eprintln!("Vault directory not found: {}", v.display());
        return 1;
    }
    let Some(route_name) = pos.first().map(String::as_str) else {
        eprintln!("usage: lmemory route [--compact] <route> [query]");
        return 2;
    };
    if route_name == "topics" && env::var("LMEMORY_TOPICS").ok().as_deref() != Some("1") {
        eprintln!("topics route disabled (set LMEMORY_TOPICS=1)");
        return 2;
    }
    let query = if pos.len() > 1 {
        pos[1..].join(" ")
    } else {
        String::new()
    };

    let db_path = index::cache_path(&v);
    let Ok(mut con) = index::connect(&db_path) else {
        eprintln!("failed to open index db");
        return 1;
    };

    let proj_ctx = RecallProjectCtx::from_arg(&proj_arg);
    match execute_route_with_project(&v, &mut con, route_name, &query, compact, true, proj_ctx.as_ref()) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(msg) => {
            eprintln!("{msg}");
            2
        }
    }
}
