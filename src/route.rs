use crate::canonical;
use crate::config::{env_flag_on, expand_tilde, no_query_log, sha256_hex, strict_mode, ROUTES};
use crate::index;
use crate::markdown::split_frontmatter;
use crate::recall::{self, KbHit, RecallProjectCtx, DEFAULT_LIMIT, DIRECT_FIRST};
use crate::redact::{is_secret_page, redact};
use crate::tokenize::{compact_norm, fold_latin};
use crate::zones;
use chrono::Utc;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

pub const RECEIPT_VERSION: &str = "knowledge-route-v2";
pub(crate) const LONG_PAGE_LINES: usize = 60;
const RESOURCE_LINE_PAD: usize = 20;
const MAX_RESOURCE_URI_LEN: usize = 4096;
const MODEL_KEY_CANON: &str = "90 系统文件/自动化/自进化钥匙.md";
const EVIDENCE_OPEN_PAGE: &str = "open_page: verify by line; repeat with route=search for context";
const PARTIAL_HISTORY_LINE: &str = "\nhistory: partial (索引仍在后台增量同步，仅核对部分历史)";

pub(crate) fn is_all_projects_arg(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty() || t.eq_ignore_ascii_case("all") || t == "*"
}

pub(crate) fn execute_raw_route(
    vault: &Path,
    query: &str,
    project_ctx: Option<&RecallProjectCtx>,
    all_projects: bool,
    is_http: bool,
) -> Result<String, String> {
    if query.trim().is_empty() {
        return Err("query is required".into());
    }
    if is_http {
        return Err(
            "route=raw is disabled on HTTP/team server (local transcripts are never exposed remotely)"
                .into(),
        );
    }
    crate::transcripts::query(
        vault,
        query,
        crate::transcripts::QueryOpts {
            project_ctx: project_ctx.cloned(),
            all_projects: all_projects || project_ctx.is_none(),
            budget: Some(std::time::Duration::from_millis(
                crate::transcripts::RAW_ROUTE_BUDGET_MS,
            )),
            limit: 5,
            spawn_bg: true,
            is_http,
        },
    )
    .map(|res| crate::transcripts::render_raw_route(&res))
    .map_err(|d| d.message().to_string())
}

fn retained_none_lines(output: &str) -> Vec<&str> {
    let mut kept = Vec::new();
    let mut in_kb = false;
    for line in output.lines() {
        if line.starts_with("knowledge_base:") {
            in_kb = true;
            kept.push(line);
        } else if in_kb && (line.starts_with("- ") || line.starts_with("  ")) {
            kept.push(line);
        } else {
            in_kb = false;
            if line.starts_with("scope_note:")
                || line.starts_with("recall_note:")
                || line.starts_with("project_skill:")
                || line.starts_with("skill:")
            {
                kept.push(line);
            }
        }
    }
    kept
}

pub(crate) fn apply_raw_fallback(
    vault: &Path,
    project_ctx: Option<&RecallProjectCtx>,
    query: &str,
    plan: &crate::import::live::history::Plan,
    is_http: bool,
    output: &mut String,
) {
    if !plan.raw_fallback || is_http {
        return;
    }
    let Ok(res) = crate::transcripts::query(
        vault,
        query,
        crate::transcripts::QueryOpts {
            project_ctx: project_ctx.cloned(),
            all_projects: project_ctx.is_none(),
            budget: Some(std::time::Duration::from_millis(
                crate::transcripts::FALLBACK_BUDGET_MS,
            )),
            limit: 5,
            spawn_bg: true,
            is_http,
        },
    ) else {
        return;
    };
    if !res.hits.is_empty() {
        let block = crate::transcripts::render_fallback_block(&res);
        if plan.vault_was_none {
            let mut upgraded = format!(
                "{}\n{}",
                crate::transcripts::FALLBACK_MEMORY_HEADER,
                block
            );
            for line in retained_none_lines(output) {
                upgraded.push('\n');
                upgraded.push_str(line);
            }
            upgraded.push('\n');
            upgraded.push_str(crate::transcripts::FALLBACK_OPEN_PAGE);
            *output = upgraded;
        } else {
            let addition = format!("\n{block}");
            if let Some(pos) = output.find("\nopen_page:") {
                output.insert_str(pos, &addition);
            } else {
                output.push_str(&addition);
                if plan.is_evidence {
                    output.push('\n');
                    output.push_str(EVIDENCE_OPEN_PAGE);
                }
            }
        }
    } else if res.partial {
        let marker = if plan.vault_was_none && output.contains("\nrecall: none") {
            "\nrecall: none"
        } else {
            "\nopen_page:"
        };
        if let Some(pos) = output.find(marker) {
            output.insert_str(pos, PARTIAL_HISTORY_LINE);
        } else {
            output.push_str(PARTIAL_HISTORY_LINE);
        }
    }
}

pub(crate) fn percent_encode_vault_rel(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len() + 16);
    for &b in rel.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn best_anchor_snippet(snippets: &[recall::SnippetLine]) -> Option<&recall::SnippetLine> {
    snippets.iter()
        .rfind(|s| s.text.starts_with("**答**") || s.text.starts_with("**A**"))
        .or_else(|| snippets.iter().find(|s| !s.text.starts_with("- **问**") && !s.text.starts_with("- **Q**")))
        .or_else(|| snippets.first())
}

pub(crate) fn vault_resource_uri(real_rel: &str, line: Option<usize>, total_lines: usize) -> Option<String> {
    if total_lines == 0 || real_rel.is_empty() || real_rel.starts_with('/') || real_rel.contains('\\') || real_rel.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = real_rel.split('/').collect();
    if parts.iter().any(|s| s.is_empty() || *s == "." || *s == ".." || s.starts_with('.')) {
        return None;
    }
    if !parts.last().is_some_and(|f| f.ends_with(".md")) {
        return None;
    }
    let enc = percent_encode_vault_rel(real_rel);
    let uri = if let Some(ln) = line.filter(|&l| l > 0) {
        let anchor = ln.min(total_lines);
        let start = anchor.saturating_sub(RESOURCE_LINE_PAD).max(1);
        let end = anchor.saturating_add(RESOURCE_LINE_PAD).min(total_lines);
        format!("lmemory://vault/{enc}?view=lines&start_line={start}&end_line={end}")
    } else if total_lines > LONG_PAGE_LINES {
        format!("lmemory://vault/{enc}?view=outline")
    } else {
        return None;
    };
    (uri.len() <= MAX_RESOURCE_URI_LEN).then_some(uri)
}

pub(crate) fn safe_vault_resource_uri(
    vault: &Path,
    real_rel: &str,
    meta: &BTreeMap<String, String>,
    total_lines: usize,
    line: Option<usize>,
    allow_short: bool,
) -> Option<String> {
    if total_lines == 0 || (!allow_short && total_lines <= LONG_PAGE_LINES) {
        return None;
    }
    let uri = vault_resource_uri(real_rel, line, total_lines)?;
    // Mirror src/mcp.rs resolve_safe_vault_md & unconditional key-page / secret denial.
    let canon_vault = fs::canonicalize(vault).ok()?;
    let mut cur = vault.to_path_buf();
    for seg in real_rel.split('/') {
        cur.push(seg);
        let smeta = fs::symlink_metadata(&cur).ok()?;
        if smeta.file_type().is_symlink() {
            return None;
        }
    }
    let canon_target = fs::canonicalize(&cur).ok()?;
    if !canon_target.starts_with(&canon_vault) {
        return None;
    }
    let canon_rel = zones::canon(vault, real_rel);
    let key_page = zones::path(vault, MODEL_KEY_CANON);
    if canon_rel == MODEL_KEY_CANON
        || fs::canonicalize(&key_page).is_ok_and(|kp| kp == canon_target)
        || is_secret_page(&canon_rel, meta)
    {
        return None;
    }
    let mut uri=uri;
    if project_bound_resource(&canon_rel,meta) {
        let root=meta.get("project_root").or_else(||meta.get("project"))?;
        uri.push_str("&project=");
        uri.push_str(&percent_encode_vault_rel(root).replace('&',"%26").replace('=',"%3D"));
    }
    (uri.len()<=MAX_RESOURCE_URI_LEN).then_some(uri)
}
pub(crate) fn project_bound_resource(canon:&str,meta:&BTreeMap<String,String>)->bool{
    meta.get("project_evidence").is_some_and(|v|v=="true") ||
       (matches!(meta.get("type").map(String::as_str),Some("guardrail"|"lmemory-skill")) && crate::markdown::page_scope(canon,meta)!="global")
}

fn long_page_resource_uri(vault: &Path, real_rel: &str, line: Option<usize>) -> Option<String> {
    let raw = fs::read_to_string(vault.join(real_rel)).ok()?;
    let total_lines = raw.lines().count();
    let (meta, _) = split_frontmatter(&raw);
    safe_vault_resource_uri(vault, real_rel, &meta, total_lines, line, false)
}

fn scope_for_route(vault: &Path, route: &str) -> String {
    match route {
        "preference" => zones::real(vault, "02 经验与方法/Agent/用户偏好与工作约束.md"),
        "correction" => zones::guardrails_rel(vault),
        "memory" => zones::real(vault, "90 系统文件/Agent记忆/可靠记忆索引.md"),
        "project" => zones::real(vault, "01 项目"),
        _ => String::new(),
    }
}

pub(crate) fn scoped_aliases(vault: &Path, _query: &str, ctx: Option<&RecallProjectCtx>) -> Vec<canonical::AliasRow> {
    let mut rows = canonical::load_rows(vault);
    rows.retain(|r| {
        // Keep missing and expired ordinary alias pages so `why::explain_lock` still reports state="gone"/"dead"
        // regardless of whether the caller is inside a Git repo; filter only secret pages and foreign project guardrails.
        let Ok(raw) = fs::read_to_string(vault.join(&r.rel)) else { return true; };
        let meta = split_frontmatter(&raw).0;
        let canon = zones::canon(vault, &r.rel);
        if is_secret_page(&canon, &meta) { return false; }
        if meta.get("project_evidence").is_some_and(|s|s=="true") || (matches!(meta.get("type").map(String::as_str), Some("guardrail"|"lmemory-skill")) && crate::markdown::page_scope(&canon, &meta) != "global") {
            let p = meta.get("project").map_or("", String::as_str);
            let pr = meta.get("project_root").map_or("", String::as_str);
            return ctx.is_some_and(|c| c.matches_rule(p, pr));
        }
        true
    });
    rows
}

pub(crate) fn hit_belongs_to_other_project(vault: &Path, rel: &str, query: &str, project_ctx: Option<&RecallProjectCtx>, only_guardrail: bool) -> bool {
    let Ok(raw) = fs::read_to_string(vault.join(rel)) else { return true; };
    let meta = split_frontmatter(&raw).0;
    let doc_type = meta.get("type").map(String::as_str).unwrap_or("");
    let canon = zones::canon(vault,rel);
    if !crate::markdown::in_force(&meta, &crate::ops::effective_today().to_string())
        || crate::import::privacy::hidden(vault,&meta)
        || is_secret_page(&canon, &meta)
        || (doc_type == "guardrail" && meta.get("status").is_none_or(|s| s != "active")) { return true; }
    let doc_scope = crate::markdown::page_scope(&canon,&meta);
    if project_bound_resource(&canon,&meta) {
        let Some(ctx) = project_ctx else { return true; };
        return !ctx.matches_rule(meta.get("project").map_or("", String::as_str),
            meta.get("project_root").map_or("", String::as_str));
    }
    let Some(ctx) = project_ctx else { return false; };
    if only_guardrail {
        return false;
    } else if doc_scope == "global" {
        return false;
    }
    let doc_proj = meta.get("project").map(String::as_str).unwrap_or("");
    let doc_root = meta.get("project_root").map(String::as_str).unwrap_or("");
    if ctx.matches_doc(doc_proj, doc_root) {
        return false;
    }
    if !ctx.project_root.is_empty() && !doc_root.is_empty() {
        if ctx.project_name.eq_ignore_ascii_case(doc_proj) { return true; }
        return recall::project::outside_request(ctx, doc_root, query);
    }
    if doc_proj.is_empty() && doc_root.is_empty() { return false; }
    !(!doc_proj.is_empty() && query.to_lowercase().contains(&doc_proj.to_lowercase()))
}

fn log_query(
    vault: &Path,
    route: &str,
    query: &str,
    status: &str,
    top: &str,
    conf: &str,
    pages: &[String],
    project_ctx: Option<&recall::RecallProjectCtx>,
    top_score: Option<f64>,
) {
    if no_query_log() || query.trim().is_empty() { return; }
    let mut obj = json!({
        "ts": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "route": route,
        "q": redact(query),
        "status": status,
        "top": top,
        "confidence": conf,
        "hit_count": pages.len(),
    });
    if let Some(root) = project_ctx.map(|c| c.project_root.trim()).filter(|s| !s.is_empty()) {
        obj["project_id"] = json!(&sha256_hex(root.as_bytes())[..16]);
    }
    if let Some(sc) = top_score {
        obj["top_score"] = json!((sc * 1000.0).round() / 1000.0);
    }
    if !pages.is_empty() { obj["pages"] = json!(pages); }
    if let Err(e) = crate::config::append_event(vault, "queries.jsonl", &obj) {
        eprintln!("lmemory: query log not written: {e}");
    }
}

fn format_kb_block(out: &mut Vec<String>, kb: &[KbHit], lang: &str, max_lines: usize) {
    if kb.is_empty() { return; }
    out.push(if lang == "en" { "knowledge_base: reference material someone else wrote (a source to cite, not your own decision)" } else { "knowledge_base: 别人写的参考资料（可引用出处，不算你定过的事）" }.into());
    for k in kb {
        out.push(format!("- {} kb={} score={}", k.rel, k.kb, k.score));
        if !k.title.is_empty() { out.push(format!("  title: {}", k.title)); }
        if !k.source.is_empty() { out.push(format!("  source: {}", k.source)); }
        for sn in k.snippets.iter().take(max_lines) { out.push(format!("  L{}: {}", sn.line, sn.text)); }
    }
}

fn emit_full_receipt_header(out: &mut Vec<String>, vault: &Path, route: &str, query: &str, status: &str, source_abs: Option<&Path>) {
    // The SDKs parse one field per line, including Python's Unicode line separators.
    let display_query = redact(query).replace(['\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}'], " ");
    out.extend([
        format!("receipt_version: {RECEIPT_VERSION}"),
        format!("observed_at: {}", Utc::now().format("%Y-%m-%dT%H:%M:%SZ")),
        format!("requested_route: {route}"),
        format!("query: {display_query}"),
        format!("retrieval_status: {status}"),
    ]);
    if let Some(src) = source_abs {
        out.push(format!("source: {}", src.display()));
        if src.is_file() {
            if let Ok(bytes) = fs::read(src) {
                if let Ok(txt) = std::str::from_utf8(&bytes) {
                    let meta = split_frontmatter(txt).0;
                    if let Some(st) = meta.get("status") { out.push(format!("source_status: {st}")); }
                    if let Some(va) = meta.get("verified_at") { out.push(format!("source_verified_at: {va}")); }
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
        if let Ok(b) = fs::read(&mp) { out.push(format!("canonical_map_sha256: {}", sha256_hex(&b))); }
    }
    let sub_p = zones::path(vault, "90 系统文件/自动化/下意识.md");
    if sub_p.is_file() {
        out.push(format!("subconscious: {}", sub_p.display()));
        if let Ok(b) = fs::read(&sub_p) {
            out.push(format!("subconscious_sha256: {}", sha256_hex(&b)));
            out.push(format!("subconscious_rows: {}", String::from_utf8_lossy(&b).lines().filter(|l| l.starts_with("| Q") || l.starts_with('Q')).count()));
        }
    } else {
        out.push("subconscious: missing".into());
    }
}

fn bounded_literal_fallback(vault: &Path, query: &str, asked: &[String], ctx: Option<&RecallProjectCtx>) -> Vec<String> {
    let terms: Vec<String> = query.split_whitespace().filter(|w| w.chars().count() >= 3).take(3).map(fold_latin).collect();
    if terms.is_empty() { return Vec::new(); }
    let (exp_dir, sk_dir, mut out) = (zones::experience_rel(vault), zones::skills_rel(vault), Vec::new());
    for e in WalkDir::new(vault).into_iter().filter_entry(|d| {
        let n = d.file_name().to_string_lossy();
        d.depth() == 0 || (!n.starts_with('.') && !matches!(n.as_ref(), "Clippings" | "迁移备份" | "node_modules" | "target"))
    }).flatten() {
        if !e.file_type().is_file() || e.path().extension().and_then(|s| s.to_str()) != Some("md") { continue; }
        let Ok(rp) = e.path().strip_prefix(vault) else { continue; };
        let rel = rp.to_string_lossy().replace('\\', "/");
        if asked.contains(&rel) || rel.starts_with(&format!("{exp_dir}/")) || rel.starts_with(&format!("{sk_dir}/")) || crate::kb::is_kb_rel(vault, &rel) { continue; }
        let Ok(txt) = fs::read_to_string(e.path()) else { continue; };
        let canon = zones::canon(vault, &rel);
        let meta = split_frontmatter(&txt).0;
        if is_secret_page(&canon, &meta) || !crate::markdown::in_force(&meta, &crate::ops::effective_today().to_string())
            || (meta.get("type").is_some_and(|t| t == "guardrail")
            && (meta.get("status").is_none_or(|s| s != "active")
                || hit_belongs_to_other_project(vault, &rel, query, ctx, true))) { continue; }
        let mut fh = 0usize;
        let skipped = recall::corrected_lines(&txt,query);
        for (idx, line) in txt.lines().enumerate() {
            if skipped.contains(&(idx+1)) { continue; }
            let low = fold_latin(line);
            if terms.iter().any(|t| low.contains(t)) {
                out.push(format!("{rel}:{}: {}", idx + 1, redact(line.trim())));
                fh += 1;
                if fh >= 4 || out.len() >= 24 { break; }
            }
        }
        if out.len() >= 24 { out.push("[truncated after 24 lines]".into()); break; }
    }
    out
}

pub fn run_status_route(vault: &Path) -> String {
    let mut lines = vec![
        format!("receipt_version: {RECEIPT_VERSION}"),
        format!("observed_at: {}", Utc::now().format("%Y-%m-%dT%H:%M:%SZ")),
        format!("vault: {}", vault.display()),
        "status: active".into(),
        "route: status".into(),
    ];
    let live=crate::import::live::status(vault);
    if live["last_capture"].as_object().is_some_and(|x|!x.is_empty()) || live["queue"].as_object().is_some_and(|x|!x.is_empty()) {
        lines.push(format!("live_capture: {live}"));
        if ["retry","waiting_source","waiting_snapshot","invalid","unknown","received","prior_unknown","prior_received","skill_review"].iter().any(|k|live["queue"][*k].as_u64().unwrap_or(0)>0) {
            lines.push("host_action: Review live capture status. Do not replay unknown model requests.".into());
        }
    }
    let home = zones::path(vault, "Agent第二大脑.md");
    lines.push(format!("source: {}", home.display()));
    if let Ok(bytes) = fs::read(&home) {
        let txt = String::from_utf8_lossy(&bytes);
        let meta = split_frontmatter(&txt).0;
        if let Some(st) = meta.get("status") { lines.push(format!("source_status: {st}")); }
        lines.push(format!("source_sha256: {}", sha256_hex(&bytes)));
        for k in ["status", "updated", "owner"] { if let Some(v) = meta.get(k) { lines.push(format!("home_{k}: {v}")); } }
    }
    let health = fs::read_to_string(zones::path(vault, "90 系统文件/自动化/日更健康.md"));
    let meta = split_frontmatter(health.as_deref().unwrap_or("")).0;
    if health.is_ok() {
        for k in ["health", "lamp", "self_evolution_key", "lmemory_writer", "daily_seal_status", "daily_seal_target", "daily_seal_at", "daily_seal_last_ok", "host_action"] {
            if let Some(v) = meta.get(k) { lines.push(format!("{k}: {v}")); }
        }
        if !meta.contains_key("host_action") {
            let seal = meta.get("daily_seal_status").map(String::as_str).unwrap_or("");
            if matches!(seal, "failed" | "deferred") {
                lines.push(format!("host_action: Daily seal {seal} for {}; see the daily job output.", meta.get("daily_seal_target").map(String::as_str).unwrap_or("?")));
            }
            if meta.get("self_evolution_key").map(String::as_str) != Some("present") || meta.get("lmemory_writer").map(String::as_str) != Some("present") {
                lines.push(format!("host_action: Distill needs a callable model. Configure {} or log in a local CLI. Do not print secrets.", zones::real(vault, "90 系统文件/自动化/自进化钥匙.md")));
            }
        }
    } else {
        lines.extend(["lamp: unused".into(), "self_evolution_key: missing".into()]);
    }
    let timing = crate::nightly::maintenance_status(vault, &meta, false);
    if meta.contains_key("nightly") || meta.contains_key("nightly_last_ok_at") || timing["last_ok_at"].is_string() {
        for (key, field) in [("nightly","state"), ("nightly_at","at"), ("nightly_last_ok_at","last_ok_at")] {
            if let Some(value) = timing[field].as_str() { lines.push(format!("{key}: {value}")); }
        }
        if timing["state"] == "unknown" {
            lines.push("host_action: Nightly upkeep outcome unverified. Check the health record and nightly report.".into());
        }
    }
    let receipts = crate::nightly::open_receipts(vault);
    if receipts.as_object().is_some_and(|steps| !steps.is_empty()) {
        lines.push(format!("nightly_open_receipts: {receipts}"));
        lines.push("host_action: Check nightly receipts before retrying. Do not resend unresolved requests.".into());
    }
    lines.push(format!("backup: {}", crate::ops::backup_status_summary()));
    lines.join("\n")
}

pub fn execute_route(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool) -> Result<String, String> {
    execute_route_opts(vault, con, route, query, compact, true)
}

pub fn execute_route_opts(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool, refresh_first: bool) -> Result<String, String> {
    execute_route_with_project(vault, con, route, query, compact, refresh_first, None)
}

pub fn execute_route_with_project(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool, refresh_first: bool, project_ctx: Option<&RecallProjectCtx>) -> Result<String, String> {
    execute_route_with_project_status(vault, con, route, query, compact, refresh_first, project_ctx).map(|(text, _)| text)
}

pub(crate) fn execute_route_lexical(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool) -> Result<String, String> {
    route_inner(vault, con, route, query, compact, false, None, false, &mut Default::default()).map(|(text, _)| text)
}

pub(crate) fn execute_route_with_project_status(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool, refresh_first: bool, project_ctx: Option<&RecallProjectCtx>) -> Result<(String, bool), String> {
    let mut plan=crate::import::live::history::Plan::default();
    let (mut text,stale)=route_and_plan(vault,con,route,query,compact,refresh_first,project_ctx,&mut plan)?;
    apply_raw_fallback(vault,project_ctx,query,&plan,false,&mut text);
    crate::import::live::history::finish_backfill(vault,project_ctx,query,&plan,None,&mut text);
    if !plan.current(vault){return Err("source or access changed during lookup".into());}
    Ok((text,stale))
}

pub(crate) fn route_and_plan(vault:&Path,con:&mut Connection,route:&str,query:&str,compact:bool,refresh_first:bool,project_ctx:Option<&RecallProjectCtx>,plan:&mut crate::import::live::history::Plan)->Result<(String,bool),String>{
    let mut run = || route_inner(vault, con, route, query, compact, refresh_first, project_ctx, true, plan);
    let (mut text,used)=if recall::private_query(query, project_ctx) {
        crate::config::without_query_log(run)
    } else { run() }?;
    if matches!(route,"search"|"project") {
        if let Some(ctx)=project_ctx {
            if let Some(s)=crate::ops::reflect::suggest(vault,&ctx.project_root,query) {
                text.push_str(&format!("\n{s}"));
            }
        }
    }
    Ok((text,used))
}

fn route_inner(vault: &Path, con: &mut Connection, route: &str, query: &str, compact: bool, refresh_first: bool, project_ctx: Option<&RecallProjectCtx>, use_models: bool,plan:&mut crate::import::live::history::Plan) -> Result<(String, bool), String> {
    // Evidence is an opt-in view of search; expanding it re-runs the same scope and permission checks.
    let evidence = route == "evidence";
    let compact = compact || evidence;
    if route == "status" { return Ok((run_status_route(vault), false)); }
    if route == "topics" { return Ok((crate::ops::standing_topics_text(vault, query.trim()), false)); }
    if !ROUTES.contains(&route) { return Err(format!("route must be one of {}", ROUTES.join(", "))); }
    if route == "raw" {
        return execute_raw_route(vault, query, project_ctx, project_ctx.is_none(), false)
            .map(|t| (t, false));
    }

    let (vlang, alias_rows) = (zones::lang(vault), scoped_aliases(vault, query, project_ctx));
    if route == "suggest" {
        let mut out = Vec::new();
        if !compact { emit_full_receipt_header(&mut out, vault, route, query, "suggest-complete", None); }
        match canonical::try_lock(vault, query, &alias_rows) {
            Err(tie) => out.extend(["conflict: yes".into(), "conflict_kind: alias_tie".into(), format!("conflict_left: {} -> {}", tie.left_alias, tie.left_rel), format!("conflict_right: {} -> {}", tie.right_alias, tie.right_rel)]),
            Ok(_) => out.push("conflict: no".into()),
        }
        out.push("canonical_match: false".into());
        let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
        if !sugs.is_empty() {
            out.push("suggestions:".into());
            for s in sugs { out.push(format!("- {} alias={} source={} score={}", s.id, s.alias, s.rel, s.score)); }
        }
        return Ok((out.join("\n"), false));
    }
    if query.trim().is_empty() { return Err("query is required".into()); }

    let mut lock_tie = None;
    match canonical::try_lock(vault, query, &alias_rows) {
        Ok(Some(hit)) => {
            let scope_rel = scope_for_route(vault, route);
            let scope_ok = scope_rel.is_empty()
                || hit.rel == scope_rel
                || hit.rel.starts_with(&format!("{scope_rel}/"))
                || (route == "correction" && hit.rel == zones::real(vault, "90 系统文件/Agent记忆/纠错与取代记录.md"));
            if scope_ok && !hit_belongs_to_other_project(vault, &hit.rel, query, project_ctx, true) {
                let mut out = Vec::new();
                if compact {
                    out.extend(["memory: direct".into(), "canonical_match: true".into(), format!("source: {}", hit.rel), format!("canonical_source: {}", hit.rel)]);
                } else {
                    out.push(if vlang == "en" { "memory: direct (your memory states this: answer from the page below and cite it)" } else { "memory: direct（你的记忆明确记载了这件事：按下面这一页作答并注明出处）" }.into());
                    let abs_src = vault.join(&hit.rel);
                    emit_full_receipt_header(&mut out, vault, route, query, "canonical-match", Some(&abs_src));
                    out.extend(["route: canonical".into(), format!("canonical_id: {}", hit.id), format!("canonical_source: {}", abs_src.display()), "canonical_match: true".into()]);
                }
                plan.cited.push(hit.rel.clone());
                if hit.correction_first { out.push("correction_first: yes".into()); }
                out.push(format!("how: {}", hit.anchor));
                if !compact { out.push("open_page: only if how does not close the question".into()); }
                log_query(vault, route, query, "canonical-match", &hit.rel, "high", &[hit.rel.clone()], project_ctx, None);
                return Ok((out.join("\n"), false));
            }
        }
        Err(tie) => lock_tie = Some(tie),
        Ok(None) => {}
    }

    let slots = (DEFAULT_LIMIT, if compact { DEFAULT_LIMIT } else { DIRECT_FIRST });
    let scope_rel = scope_for_route(vault, route);
    let lines_budget = if !scope_rel.is_empty() && scope_rel.ends_with(".md") { 4 } else { 1 };
    let mut widened = false;
    if refresh_first { index::refresh(vault,con,false).map_err(|e| format!("index refresh failed: {e}"))?; }
    let mut res = recall::recall_view_opts(vault, con, query, &scope_rel, slots, lines_budget, false, true, project_ctx, evidence, use_models);
    let mut supplemented = res.present_rule_supplement();
    let mut stale_detected = res.stale_index_detected;
    let mut unknown_proj_cnt = res.project_context_unknown_excluded;
    if route == "correction" && (res.hits.is_empty() || res.confidence == "none") {
        let legacy_corr = zones::real(vault, "90 系统文件/Agent记忆/纠错与取代记录.md");
        let legacy_res = recall::recall_with_models(vault, con, query, &legacy_corr, slots, 4, false, true, project_ctx, use_models);
        stale_detected |= legacy_res.stale_index_detected;
        unknown_proj_cnt = unknown_proj_cnt.max(legacy_res.project_context_unknown_excluded);
        if !legacy_res.hits.is_empty() && legacy_res.confidence != "none" { res = legacy_res; }
    }
    if (res.hits.is_empty() || res.confidence == "none") && !scope_rel.is_empty() {
        let mut wide = recall::recall_with_models(vault, con, query, "", slots, 1, false, true, project_ctx, use_models);
        let wide_supplement = wide.present_rule_supplement();
        stale_detected |= wide.stale_index_detected;
        unknown_proj_cnt = unknown_proj_cnt.max(wide.project_context_unknown_excluded);
        if route == "correction" && project_ctx.is_some() {
            wide.hits.retain(|h| !hit_belongs_to_other_project(vault, &h.rel, query, project_ctx, false));
            if wide.hits.is_empty() { wide.confidence = "none".into(); }
        }
        if !wide.hits.is_empty() && wide.confidence != "none" { widened = true; supplemented = wide_supplement; res = wide; }
        else if res.kb.is_empty() && !wide.kb.is_empty() { res.kb = wide.kb; res.kb_confidence = wide.kb_confidence; }
    }
    let show_scope_note = project_ctx.is_none() && unknown_proj_cnt > 0 && matches!(route, "correction" | "project");
    let multi = query.trim_end_matches(['?', '？']).contains(['?', '？', ';', '；'])
        || query.contains("，为什么") || query.contains("，为何");
    // Scope only compact history lookups, after conflict resolution and before citation.
    // Keep named projects, multi-subject results and conflicts intact. A correction
    // within a foreign session does not make that session relevant here.
    let scoped = res.other_project_logs.as_ref().filter(|_| compact && matches!(route, "search" | "evidence")
        && !stale_detected && res.history_matches.is_none() && !strict_mode(vault));
    let scoped_history = scoped.is_some();
    let mut excluded_lead = false;
    if let Some(logs) = scoped.filter(|s| !s.is_empty()) {
        let foreign = |h: &recall::RecallHit| logs.contains(&h.rel)
            && h.identifier.is_none() && h.conflict.is_none() && h.generated_answer.is_none();
        excluded_lead = res.hits.first().is_some_and(foreign);
        let removed: std::collections::HashSet<_> = res.hits.iter()
            .filter(|h| foreign(h)).map(|h| h.rel.clone()).collect();
        res.hits.retain(|h| !removed.contains(&h.rel));
        res.assoc.retain(|a| !a.via.iter().any(|v| removed.contains(&v.from)));
        if excluded_lead {
            if !res.hits.iter().any(|h| h.tier != "dead" && h.status != "superseded") {
                res.hits.clear();
                res.assoc.clear();
            }
            // Confidence, linked reports and whole-question matches describe the old lead.
            res.whole_question = false;
            res.project_report = None;
            res.focus = None;
            res.confidence = if res.hits.is_empty() { "none" } else { "low" }.into();
        }
    }
    if !res.assoc.is_empty() {
        res.assoc.retain(|a| !hit_belongs_to_other_project(vault, &a.rel, query, project_ctx, route != "correction" && !scoped_history));
    }
    if compact { res.assoc.truncate(1); }
    if res.conflict.as_ref().is_some_and(|c| [&c.older,&c.newer].iter().any(|rel|
        !res.hits.iter().any(|h| &h.rel == *rel) && !res.assoc.iter().any(|h| &h.rel == *rel))) {
        res.conflict = None;
        for h in &mut res.hits { h.conflict = None; }
    }

    for rel in &res.recheck_cards {
        if res.hits.iter().any(|h| h.rel == *rel && h.tier != "dead") {
            log_query(vault, route, query, "answer-card-recheck", rel, "none", &[], project_ctx, None);
        }
    }
    plan.cited.extend(res.hits.iter().filter(|h|matches!(h.doc_type.as_str(),"session-excerpt"|"guardrail")).map(|h|h.rel.clone()));
    plan.cited.extend(res.assoc.iter().map(|a|a.rel.clone()));
    let strict = strict_mode(vault);
    if matches!(route, "search" | "evidence") && use_models && !strict && !stale_detected && !excluded_lead && lock_tie.is_none() && !crate::config::no_query_log() {
        plan.classify(&res, evidence, supplemented);
    }
    let is_single_hist_direct = res.history_matches == Some(1) && !res.hits.is_empty();
    let folded_by_strict = strict && res.confidence != "none" && !res.hits.is_empty() && !is_single_hist_direct;
    let mut out = Vec::new();

    let scope_notice = if query.chars().any(crate::tokenize::is_cjk) {
        "scope_note: 最强匹配属于其他项目，已排除。缺少本项目原答时不能确认。"
    } else {
        "scope_note: Top match excluded as off-project. Without a matching project reply the result is unknown."
    };
    if res.confidence == "none" || res.hits.is_empty() || folded_by_strict {
        let kb_only = !res.kb.is_empty();
        out.push(if compact { "memory: none".into() }
            else if folded_by_strict { (if vlang == "en" { "memory: none (strict mode: only related pages matched, not a direct answer; say the memory does not have it)" } else { "memory: none（严格模式：只找到相关页，没有直接定论；告诉用户记忆里没有）" }).into() }
            else if kb_only { (if vlang == "en" { "memory: none (your memory has nothing on this; only reference material in knowledge_base matched)" } else { "memory: none（你的记忆里没有这件事；只有 knowledge_base 参考资料对上了）" }).into() }
            else { (if vlang == "en" { "memory: none (your memory does not have this: tell the user so instead of guessing)" } else { "memory: none（你的记忆里没有这件事：直接告诉用户没有，不要猜）" }).into() });
        if !compact {
            emit_full_receipt_header(&mut out, vault, route, query, "bounded-literal-search-complete", None);
            out.push(if lock_tie.is_some() { "conflict: yes" } else { "conflict: no" }.into());
            out.push("canonical_match: false".into());
            let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
            if !sugs.is_empty() {
                out.push("suggestions:".into());
                for s in sugs { out.push(format!("- {} alias={} source={} score={}", s.id, s.alias, s.rel, s.score)); }
            }
            out.extend([format!("route: {route}"), format!("scope: {}", if scope_rel.is_empty() { vault.to_path_buf() } else { vault.join(&scope_rel) }.display())]);
        }
        if excluded_lead { out.push(scope_notice.into()); }
        if !res.asked.is_empty() && !folded_by_strict {
            out.push(format!("recall_note: you asked this before ({}), but no answer was recorded then; that page holds only your question, so it is not evidence. The vault does not know: say so.", res.asked.join(", ")));
        }
        if !res.missing_identifiers.is_empty() {
            out.push(format!("recall_note: no matching memory page contains the complete identifiers: {}", res.missing_identifiers.join(", ")));
        }
        if show_scope_note {
            out.push("scope_note: project_context_unknown (pass project or cwd to include project-scoped guardrails)".into());
        }
        out.push(if compact { "recall: none" } else { "recall: none (no page covers enough of the question; do not guess)" }.into());
        if folded_by_strict {
            let rels: Vec<String> = res.hits.iter().filter(|h| h.tier != "dead").map(|h| h.rel.clone()).collect();
            if !rels.is_empty() {
                out.push(if vlang == "en" { format!("related_pages: {} (strict mode: not evidence; say the memory does not have it)", rels.join("; ")) } else { format!("related_pages: {}（严格模式：不算直接证据；告诉用户记忆里没有）", rels.join("; ")) });
            }
        } else if env_flag_on("LMEMORY_NEAREST", false) {
            let near: Vec<String> = recall::recall_with_models(vault, con, query, "", (DEFAULT_LIMIT, DIRECT_FIRST), 0, false, false, project_ctx, use_models).hits.into_iter().filter(|h| matches!(h.tier.as_str(), "rule" | "project" | "topic")).map(|h| h.rel).collect();
            if !near.is_empty() { out.push(format!("nearest_pages: {}", near.join("; "))); }
        }
        format_kb_block(&mut out, &res.kb, &vlang, 2);
        if !compact && !folded_by_strict { out.extend(bounded_literal_fallback(vault, query, &res.asked, project_ctx)); }
        log_query(vault, route, query, "bounded-literal-search-complete", "", "none", &[], project_ctx, None);
        return Ok((out.join("\n"), stale_detected));
    }

    out.push(if is_single_hist_direct {
        if compact { "memory: direct" } else if vlang == "en" { "memory: direct (verified recorded answer for this exact question and date)" } else { "memory: direct（库里记下了这一天对同一问题的明确回答）" }
    } else if evidence {
        "memory: related (quote evidence; verify partial answers)"
    } else if compact {
        "memory: related (quote matching line)"
    } else if vlang == "en" {
        "memory: related (your memory has no direct answer to this, only related pages. Answer only if one of the pages below has a sentence that answers the question outright: quote that sentence and its page. If none does, tell the user the memory does not have it.)"
    } else {
        "memory: related（你的记忆里没有这件事的直接答案，只有相关的页。只有当下面某一页里有一句话直接回答了问题时才作答，并引出那一句和出处；引不出这样一句，就告诉用户记忆里没有。）"
    }.into());

    if !compact {
        emit_full_receipt_header(&mut out, vault, route, query, if widened { "ranked-recall-complete+widened" } else { "ranked-recall-complete" }, None);
        out.extend([if lock_tie.is_some() { "conflict: yes" } else { "conflict: no" }.into(), "canonical_match: false".into()]);
        let sugs = canonical::suggestions(vault, query, &alias_rows, 5);
        if !sugs.is_empty() {
            out.push("suggestions:".into());
            for s in sugs { out.push(format!("- {} alias={} source={} score={}", s.id, s.alias, s.rel, s.score)); }
        }
        out.extend([format!("route: {route}"), format!("scope: {}", if scope_rel.is_empty() || widened { vault.to_path_buf() } else { vault.join(&scope_rel) }.display())]);
    }
    if widened { out.push(if compact { "scope_widened: vault" } else { "scope_widened: vault (the route scope had no page covering this question)" }.into()); }
    if show_scope_note { out.push("scope_note: project_context_unknown (pass project or cwd to include project-scoped guardrails)".into()); }
    if !compact { out.extend([format!("recall_confidence: {}", res.confidence), format!("recall_margin: {}", res.margin), format!("recall_strong_terms: {}", res.strong)]); }
    if let Some(ref note) = res.unseen_note { out.push(format!("recall_note: {note}")); }
    else if res.partial { out.push("recall_note: partial match (only one content word matched; verify carefully)".into()); }
    if let Some(ref ci) = res.conflict {
        if ci.sure {
            out.push(format!("recall_supersession: {} ({}) explicitly replaces {} ({}). Keep the earlier wording for historical questions.", ci.newer, ci.newer_day, ci.older, ci.older_day));
        } else {
            out.push(format!("recall_conflict: possible. {} and {} disagree. The current value is unknown pending verification.", ci.older, ci.newer));
        }
    }

    // Filter only compact project receipts with a verified, still-leading source line.
    let focus = (compact && matches!(route,"search"|"evidence") && !strict && !stale_detected
        && lock_tie.is_none() && !supplemented).then(||res.project_focus()).flatten();
    if let Some(f) = focus {
        let zh = query.chars().any(crate::tokenize::is_cjk);
        if let Some((rel,snip))=&f.reference {
            plan.cited.push(rel.clone());
            let label = if zh { "同项目约定（与执行记录分开核对）" } else { "Project guidance (separate from execution)" };
            out.push(format!("policy: {label} [{rel} L{}] {}",snip.line,snip.text));
        }
        let scope = if zh { "先核对原问对象。只引用同一件事的原答，禁止拼接其他记录或把过去当成现在。" }
            else { "Match the original subject. Do not merge unrelated replies or infer current state." };
        out.push(format!("history: L{} {scope} {}", f.line, f.report.guidance(zh)));
    }
    if excluded_lead { out.push(scope_notice.into()); }
    let mut timeline_extra_note = String::new();
    if compact && matches!(route, "search" | "evidence") && !strict && !stale_detected {
        use recall::project::Report;
        let zh = query.chars().any(crate::tokenize::is_cjk);
        let mut dated: Vec<(usize, &str, Report)> = Vec::new();
        let mut unexecuted_notes: Vec<String> = Vec::new();
        for (idx, h) in res.hits.iter().enumerate() {
            if h.tier == "dead" || h.doc_type != "session-excerpt" { continue; }
            let state = if idx == 0 {
                focus.map(|f| f.report)
            } else { None }.unwrap_or_else(|| {
                h.snippets.iter().find_map(|s| s.text.strip_prefix("**答**：").or_else(|| s.text.strip_prefix("**A**: ")))
                    .map_or(Report::Statement, Report::from_answer)
            });
            if h.date.len() == 10 && chrono::NaiveDate::parse_from_str(&h.date, "%Y-%m-%d").is_ok() {
                dated.push((idx + 1, h.date.as_str(), state));
            }
            if matches!(state, Report::Design | Report::Intent) && (idx > 0 || focus.is_none()) {
                let lbl = match (state, zh) {
                    (Report::Design, true) => format!("#{} 仅设计初稿/未实施代码", idx + 1),
                    (Report::Intent, true) => format!("#{} 仅计划/未确认结果", idx + 1),
                    (Report::Design, false) => format!("#{} design draft only", idx + 1),
                    (Report::Intent, false) => format!("#{} plan/intent only", idx + 1),
                    _ => continue,
                };
                unexecuted_notes.push(lbl);
            }
        }
        let distinct_days: std::collections::HashSet<&str> = dated.iter().map(|(_, d, _)| *d).collect();
        if dated.len() >= 2 && distinct_days.len() >= 2 {
            dated.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(&b.0)));
            let latest_day = dated.last().map(|d| d.1);
            let items: Vec<String> = dated.iter().map(|(rk, day, st)| {
                let mut tags = Vec::new();
                if *st == Report::Intent { tags.push(if zh { "仅计划/未执行" } else { "plan/unexecuted" }); }
                else if *st == Report::Design { tags.push(if zh { "仅设计初稿" } else { "design draft" }); }
                if Some(*day) == latest_day { tags.push(if zh { "最新记录" } else { "latest" }); }
                if tags.is_empty() { format!("#{rk}({day})") } else { format!("#{rk}({day}, {})", tags.join("·")) }
            }).collect();
            if zh {
                out.push(format!("timeline: 时间先后 {}。下方列表按相关度而非时间排序；排在后面的较早记录不是“后续”变更，未执行的旧计划不能推翻更新的已执行记录。", items.join(" → ")));
            } else {
                out.push(format!("timeline: Chronological order: {}. Ranked by relevance, not time; earlier entries listed below are not later changes.", items.join(" -> ")));
            }
        } else if !unexecuted_notes.is_empty() {
            timeline_extra_note = if zh {
                format!("（注意：{}）", unexecuted_notes.join("、"))
            } else {
                format!(" (note: {})", unexecuted_notes.join(", "))
            };
        }
    }
    out.push("recall:".into());
    let query_norm = compact_norm(query);
    let defer_context = evidence && res.whole_question && !res.partial && res.confidence != "low" && res.conflict.is_none()
        && res.history_matches.is_none() && res.missing_identifiers.is_empty()
        && res.hits.first().is_some_and(|top| top.doc_type == "session-excerpt"
            && top.snippets.iter().any(|s| s.text.starts_with("**答**") || s.text.starts_with("**A**")))
        && !multi;
    for (rank, h) in res.hits.iter().enumerate() {
        let mut head = format!("- {} tier={}", h.rel, h.tier);
        if !h.status.is_empty() { head.push_str(&format!(" status={}", h.status)); }
        if let Some(ref cf) = h.conflict { head.push_str(&format!(" conflict={cf}")); }
        if defer_context && rank > 0 && h.doc_type == "session-excerpt" && h.tier == "log"
            && h.status != "superseded" && h.conflict.is_none() && h.generated_answer.is_none()
            && h.identifier.is_none() && h.score < res.hits[0].score * 0.5
            && h.snippets.len() == 1 && h.snippets[0].end_line.is_none()
            // Search can merge a duplicate quote into an unnumbered 'how' line.
            && compact_norm(&h.snippets[0].text) != compact_norm(&h.how)
        {
            out.push(format!("{head} L{} (context)", h.snippets[0].line));
            continue;
        }
        out.push(if evidence { head } else { format!("{head} score={}", h.score) });
        if let Some(ref ga) = h.generated_answer { out.push(format!("  answer (generated): {ga}")); }
        let redundant_heading = compact && (rank > 0 || evidence || focus.is_some()) && h.doc_type == "session-excerpt"
            && h.conflict.is_none() && !h.snippets.is_empty()
            && (h.how.starts_with("会话摘录（") || h.how.starts_with("session excerpt ("));
        if !h.how.is_empty() && !redundant_heading { out.push(format!("  how: {}", h.how)); }
        let norm_how = compact_norm(&h.how);
        for sn in &h.snippets {
            if focus.is_some() && rank==0 && (sn.text.starts_with("- **问**：<fork-context")
                || sn.text.starts_with("- **Q**: <fork-context")) { continue; }
            if compact && !redundant_heading && !norm_how.is_empty() && compact_norm(&sn.text) == norm_how { continue; }
            if compact && h.conflict.is_none() && h.snippets.len() > 1 && sn.text
                .strip_prefix("- **问**：").or_else(|| sn.text.strip_prefix("- **Q**: "))
                .is_some_and(|s| compact_norm(s) == query_norm) { continue; }
            out.push(match sn.end_line {
                Some(el) => format!("  L{} (passage L{}-L{}): {}", sn.line, sn.line, el, sn.text),
                None => format!("  L{}: {}", sn.line, sn.text),
            });
        }
        if (rank == 0 || (supplemented && rank == 1)) && h.tier != "dead" {
            let line_hint = best_anchor_snippet(&h.snippets).map(|s| s.line);
            if let Some(uri) = long_page_resource_uri(vault, &h.rel, line_hint) {
                out.push(format!("  read: {uri}"));
            }
        }
    }
    if !res.assoc.is_empty() {
        out.push(if compact { "associated:" } else { "associated: pages connected to the hits above that the question did not name; read one only if the hits leave part of the question open" }.into());
        for a in &res.assoc {
            let mut head = format!("- {} tier={}", a.rel, a.tier);
            if !a.status.is_empty() { head.push_str(&format!(" status={}", a.status)); }
            out.push(format!("{head} assoc={}", a.score));
            let via: Vec<String> = a.via.iter().map(|v| match v.kind.as_str() {
                "link" => format!("linked with {}", v.from),
                "supersedes" => format!("replaces {}", v.from),
                "session" => format!("same session as {}", v.from),
                "day" => format!("same day as {}", v.from),
                "cocite" => format!("co-cited with {}", v.from),
                "words" => format!("shares words with {} ({})", v.from, v.words.join(", ")),
                other => format!("{other} {}", v.from),
            }).collect();
            if !via.is_empty() { out.push(format!("  via: {}", via.join("; "))); }
            if !a.how.is_empty() { out.push(format!("  how: {}", a.how)); }
        }
    }
    format_kb_block(&mut out, &res.kb, &vlang, 1);
    if res.deferred_link { out.push("linked questions: repeat with route=search to check each part (context)".into()); }
    let mut emitted_answer_scope = false;
    if scoped_history {
        if let Some(top) = res.hits.first().filter(|h| h.doc_type == "session-excerpt"
            && h.status == "imported" && h.conflict.is_none() && h.generated_answer.is_none()) {
            let zh = query.chars().any(crate::tokenize::is_cjk);
            // The question and title are never evidence of execution.
            if let Some(answer) = top.snippets.iter().find_map(|s| s.text.strip_prefix("**答**：")
                .or_else(|| s.text.strip_prefix("**A**: "))) {
                use recall::project::Report;
                let state = focus.map_or_else(|| Report::from_answer(answer), |f| f.report);
                let instruction = if matches!(state, Report::Intent | Report::Design) {
                    state.guidance(zh)
                } else if zh {
                    "仅按匹配的原答说明当时情况。提问、计划和规则均不能证明已执行。对象或结果不明就说无法确认，勿补写原因。"
                } else {
                    "Use only the matching reply. Requests, plans and rules do not prove execution. If uncertain, say so."
                };
                out.push(format!("answer_scope: {instruction}{timeline_extra_note}"));
                emitted_answer_scope = true;
            }
        }
    }
    if !emitted_answer_scope && !timeline_extra_note.is_empty() {
        out.push(format!("answer_scope: {}", timeline_extra_note.trim_matches(|c| matches!(c, '（' | '）' | '(' | ')' | ' '))));
    }
    out.push(if evidence { EVIDENCE_OPEN_PAGE }
        else if compact { "open_page: verify gaps in top source before claiming absence" } else { "open_page: read any relevant listed page needed to verify a sentence that answers the question" }.into());
    let live: Vec<String> = res.hits.iter().filter(|h| h.tier != "dead").map(|h| h.rel.clone()).collect();
    let top_sc = res.hits.iter().find(|h| h.tier != "dead").map(|h| h.score);
    log_query(vault, route, query, if widened { "ranked-recall-complete+widened" } else { "ranked-recall-complete" }, live.first().map(String::as_str).unwrap_or(""), &res.confidence, &live, project_ctx, top_sc);
    Ok((out.join("\n"), stale_detected))
}

pub(crate) fn print_reply(text:&str)->i32{
    use std::io::{self,Write};
    let mut stdout=io::stdout().lock();
    match writeln!(stdout,"{text}").and_then(|()|stdout.flush()){
        Ok(())=>0,
        Err(e) if e.kind()==io::ErrorKind::BrokenPipe=>0,
        Err(e)=>{eprintln!("lmemory: cannot write reply: {e}");1}
    }
}

pub fn cli_route(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut compact, mut proj, mut all_projects, mut pos, mut i) = (
        vault_opt.map(Path::to_path_buf),
        env::var("LMEMORY_COMPACT").ok().as_deref() == Some("1"),
        String::new(),
        false,
        Vec::new(),
        0,
    );
    while i < args.len() {
        match args[i].as_str() {
            "--compact" => { compact = true; i += 1; }
            "--full" => { compact = false; i += 1; }
            "--all-projects" => { all_projects = true; i += 1; }
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--project" | "--cwd" if i + 1 < args.len() => { proj = args[i + 1].clone(); i += 2; }
            o => { pos.push(o.to_string()); i += 1; }
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { eprintln!("No vault configured: set LMEMORY_VAULT or pass --vault"); return 2; };
    if !v.is_dir() { eprintln!("Vault directory not found: {}", v.display()); return 1; }
    let Some(rname) = pos.first().map(String::as_str) else { eprintln!("usage: lmemory route [--compact] [--all-projects] <route> [query]"); return 2; };
    if rname == "topics" && env::var("LMEMORY_TOPICS").ok().as_deref() != Some("1") { eprintln!("topics route disabled (set LMEMORY_TOPICS=1)"); return 2; }
    let q = if pos.len() > 1 { pos[1..].join(" ") } else { String::new() };
    if rname == "raw" {
        let all_p = all_projects || is_all_projects_arg(&proj);
        let pctx = if all_p { None } else { RecallProjectCtx::from_arg(&proj) };
        return match execute_raw_route(&v, &q, pctx.as_ref(), all_p, false) {
            Ok(text) => print_reply(&text),
            Err(e) => { eprintln!("{e}"); 2 }
        };
    }
    let Ok(mut con) = index::connect(&index::cache_path(&v)) else { eprintln!("failed to open index db"); return 1; };
    let pctx = crate::import::live::history::context(&v,rname,&proj,None);
    match execute_route_with_project(&v, &mut con, rname, &q, compact, true, pctx.as_ref()) {
        Ok(text) => print_reply(&text),
        Err(e) => { eprintln!("{e}"); 2 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_route_emits_source_hash_and_missing_key_host_action() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-route-st-{nanos}"));
        fs::create_dir_all(root.join("90 系统文件/自动化")).unwrap();
        fs::write(root.join("Agent第二大脑.md"), "---\ntitle: Agent第二大脑\nstatus: active\nupdated: 2026-01-01\n---\n\n# Agent第二大脑\n").unwrap();
        fs::write(root.join("90 系统文件/自动化/日更健康.md"), "---\nlamp: running\nself_evolution_key: missing\nlmemory_writer: missing\n---\n").unwrap();
        let out = run_status_route(&root);
        assert!(out.contains("route: status"));
        assert!(out.contains("source_status: active"));
        assert!(out.contains("source_sha256: "));
        assert!(out.contains("host_action: Distill needs a callable model."));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn long_page_receipt_emits_resource_uri_and_enforces_security_and_session_excerpt_anchor() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-route-uri-{nanos}"));
        let cache = root.join("cache");
        let vault = root.join("vault");
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::create_dir_all(vault.join("90 系统文件/自动化")).unwrap();
        fs::create_dir_all(&cache).unwrap();

        // 1. Real type: session-excerpt with >60-line answer so ask_line (L11) and matched answer line (L78) are >25 lines apart
        let mut sess_body = String::from("---\ntitle: aurora-sync 复盘\ntype: session-excerpt\nstatus: active\ndate: 2026-10-18\n---\n\n# aurora-sync 复盘\n\n## 会话摘录\n\n- **问**：aurora-sync 迁移的最终回滚开关是什么？\n  **答**：下面列出迁移排查流水，末尾给出最终确认参数：\n");
        for i in 1..=65 {
            sess_body.push_str(&format!("  - 补充背景行 #{i}：集群状态核对完成。\n"));
        }
        sess_body.push_str("  - 最终确认 aurora-sync 回滚开关为 AURORA_SYNC_SHADOW_OFF，并发 workers=6。\n");
        let sess_rel = "05 时间日志/会话摘录/2026-10-18｜aurora-sync.md";
        fs::write(vault.join(sess_rel), &sess_body).unwrap();
        fs::write(vault.join("短规范.md"), "---\ntitle: 短规范\nstatus: active\n---\n\n# 短规范\n单文件上传最大 50MB。\n").unwrap();

        // 2. Unconditional key page (>60 lines) must NEVER emit a resource URI even when LMEMORY_REDACT is unset
        let mut key_body = String::from("---\ntitle: 自进化钥匙\nstatus: active\n---\n\n# 自进化钥匙\n");
        for i in 1..=70 {
            key_body.push_str(&format!("- key-entry-{i}: placeholder\n"));
        }
        let key_rel = "90 系统文件/自动化/自进化钥匙.md";
        fs::write(vault.join(key_rel), &key_body).unwrap();

        // 3. Symlinked long page must NEVER emit a resource URI
        let outside = root.join("outside_long.md");
        fs::write(&outside, &sess_body).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, vault.join("symlink_long.md")).unwrap();

        let mut con = index::connect(&cache.join("idx.sqlite")).unwrap();
        index::refresh_with_embed(&vault, &mut con, false, false).unwrap();

        let long_out = execute_route_lexical(&vault, &mut con, "search", "aurora-sync AURORA_SYNC_SHADOW_OFF", true).unwrap();
        let read_line = long_out.lines().find(|l| l.starts_with("  read: ")).expect(&long_out);
        let uri = read_line.trim_start_matches("  read: ");
        assert!(uri.starts_with("lmemory://vault/05%20") && uri.contains("view=lines&start_line="), "uri={uri}");
        // Round-trip directly into real MCP handle_resources_read and verify the answer line is covered
        let resp = crate::mcp::handle_resources_read(json!(1), Some(&vault), uri);
        assert!(resp.get("error").is_none(), "MCP rejected emitted uri: {resp}");
        let payload_text = resp["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(payload_text.contains("AURORA_SYNC_SHADOW_OFF"), "slice missed answer line! payload={payload_text}");

        // Short page omits URI
        let short_out = execute_route_lexical(&vault, &mut con, "search", "单文件上传最大 50MB", true).unwrap();
        assert!(!short_out.contains("  read: lmemory://vault/"), "short page should not emit read uri: {short_out}");

        // Key page & symlink denied unconditionally
        let key_meta = split_frontmatter(&key_body).0;
        assert!(safe_vault_resource_uri(&vault, key_rel, &key_meta, 80, Some(10), true).is_none());
        #[cfg(unix)]
        assert!(safe_vault_resource_uri(&vault, "symlink_long.md", &BTreeMap::new(), 80, Some(10), true).is_none());

        // English vault Model key.md denied unconditionally
        let en_vault = root.join("en_vault");
        fs::create_dir_all(en_vault.join("90 System/Automation")).unwrap();
        fs::write(en_vault.join("lmemory-zones.psv"), zones::ZONES_EN_PSV).unwrap();
        fs::write(en_vault.join("90 System/Automation/Model key.md"), &key_body).unwrap();
        assert!(safe_vault_resource_uri(&en_vault, "90 System/Automation/Model key.md", &key_meta, 80, Some(10), true).is_none());

        // Out-of-bounds line clamped, empty file denied, >4096B URI denied
        let clamped = vault_resource_uri("a.md", Some(120), 70).unwrap();
        assert!(clamped.ends_with("start_line=50&end_line=70"), "clamped={clamped}");
        assert!(vault_resource_uri("a.md", Some(10), 0).is_none());
        let huge_rel = format!("{}.md", "中".repeat(500));
        assert!(vault_resource_uri(&huge_rel, Some(1), 100).is_none());
        assert!(vault_resource_uri("../escape.md", Some(10), 100).is_none());
        assert!(vault_resource_uri(".hidden/a.md", Some(10), 100).is_none());

        // When recall emits [ask, lead_answer, matched_answer_window], best_anchor_snippet must anchor on the latter window
        let dual_ans = vec![
            recall::SnippetLine { line: 10, end_line: None, text: "- **问**：长回复问句".into() },
            recall::SnippetLine { line: 11, end_line: None, text: "**答**：**总体结论**。前段导语...".into() },
            recall::SnippetLine { line: 92, end_line: None, text: "**答**：后段命中窗口真实参数".into() },
        ];
        assert_eq!(best_anchor_snippet(&dual_ans).map(|s| s.line), Some(92));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_b_query_log_project_id_privacy_and_nolog() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-stage-b-route-{}", Utc::now().timestamp_nanos_opt().unwrap_or(3)));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let state = base.join("state");
        let cache = base.join("cache");
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/DemoProj")).unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/DemoProj/2026-12-30｜推送回调规则.md"),
            "---\ntitle: 推送回调规则\ntype: guardrail\nstatus: active\nscope: project\nproject: \"DemoProj\"\nproject_root: /Users/alice/secret-workspace/DemoProj\nhow: \"识别完成后主动推送三方回调\"\n---\n\n- 正确规则：识别完成后主动推送三方回调\n",
        ).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_EMBED", "0");
        _env.remove("LMEMORY_NO_QUERY_LOG");

        let mut con = index::connect(&index::cache_path(&vault)).unwrap();
        index::refresh(&vault, &mut con, true).unwrap();
        let ctx = recall::RecallProjectCtx {
            project_root: "/Users/alice/secret-workspace/DemoProj".into(),
            project_name: "DemoProj".into(),
            ..Default::default()
        };
        let out = execute_route_with_project(&vault, &mut con, "correction", "识别完成后主动推送三方回调", true, false, Some(&ctx)).unwrap();
        assert!(out.contains("识别完成后主动推送三方回调"), "out={out}");
        let qlog_p = crate::config::vault_state_dir(&vault).join("queries.jsonl");
        let qraw = fs::read_to_string(&qlog_p).unwrap();
        assert!(!qraw.contains("/Users/alice/secret-workspace"), "plaintext root leaked: {qraw}");
        let row: serde_json::Value = serde_json::from_str(qraw.lines().last().unwrap()).unwrap();
        assert_eq!(row["project_id"].as_str().unwrap().len(), 16);
        assert!(row["hit_count"].as_u64().unwrap() >= 1);
        assert!(row["top_score"].as_f64().is_some());

        // Under LMEMORY_NO_QUERY_LOG=1, zero additional bytes may be appended.
        let size_before = fs::metadata(&qlog_p).unwrap().len();
        _env.set("LMEMORY_NO_QUERY_LOG", "1");
        let _ = execute_route_with_project(&vault, &mut con, "correction", "识别完成后主动推送三方回调", true, false, Some(&ctx)).unwrap();
        assert_eq!(fs::metadata(&qlog_p).unwrap().len(), size_before);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn stage_c_timeline_and_design_scope_hints() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-stage-c-route-{nanos}"));
        let cache = root.join("cache");
        let vault = root.join("vault");
        let exc = vault.join("05 时间日志/会话摘录");
        fs::create_dir_all(&exc).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::write(
            exc.join("2026-11-19｜上下文改成1M（s1）.md"),
            "---\ntitle: 上下文改成1M\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-11-19\nproject: DemoApp\nproject_root: /opt/demo\nturns: 1\n---\n\n- **问**：把gpt上下文改成1M\n  **答**：我会核对官方规格，看看能否把实际窗口调到1M。\n",
        ).unwrap();
        fs::write(
            exc.join("2026-12-13｜上下文改成500k（s2）.md"),
            "---\ntitle: 上下文改成500k\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-12-13\nproject: DemoApp\nproject_root: /opt/demo\nturns: 1\n---\n\n- **问**：把gpt上下文改成500k\n  **答**：已将本机 68 个模型统一设为 500K，并已通过新进程验证。\n",
        ).unwrap();
        let mut con = index::connect(&cache.join("idx.sqlite")).unwrap();
        index::refresh_with_embed(&vault, &mut con, false, false).unwrap();
        let ctx = RecallProjectCtx::from_arg("/opt/demo").unwrap();
        let out = execute_route_with_project(&vault, &mut con, "search", "gpt上下文窗口改成多少", true, false, Some(&ctx)).unwrap();
        assert!(out.contains("timeline: 时间先后"), "out={out}");
        assert!(out.contains("2026-11-19") && out.contains("2026-12-13") && out.contains("最新记录"), "out={out}");
        assert!(out.contains("仅计划/未执行"), "out={out}");
        let _ = fs::remove_dir_all(&root);
    }

    struct RouteFixture {
        _lock: std::sync::MutexGuard<'static, ()>,
        _env: crate::tests::TestEnvGuard,
        root: std::path::PathBuf,
        vault: std::path::PathBuf,
        claude_dir: std::path::PathBuf,
    }

    impl RouteFixture {
        fn new(tag: &str) -> Self {
            let lock = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut env = crate::tests::TestEnvGuard::new();
            let root = env::temp_dir().join(format!(
                "lmemory-route-{tag}-{}",
                Utc::now().timestamp_nanos_opt().unwrap_or(1)
            ));
            let _ = fs::remove_dir_all(&root);
            let home = root.join("home");
            let xdg_data = root.join("xdg-data");
            let xdg_cfg = root.join("xdg-config");
            let state = root.join("state");
            let cache = root.join("cache");
            let vault = root.join("vault");
            let claude_dir = root.join("claude-projects");
            let codex_dir = root.join("codex-sessions");
            let cursor_dir = root.join("cursor-projects");
            let agy_dir = root.join("agy-brain");
            let pi_dir = root.join("pi-sessions");
            let opencode_db = root.join("opencode/opencode.db");
            let gemini_dir = root.join("gemini-tmp");
            for d in [&home, &xdg_data, &xdg_cfg, &state, &cache, &vault, &claude_dir, &codex_dir, &cursor_dir, &agy_dir, &pi_dir, &gemini_dir] {
                fs::create_dir_all(d).unwrap();
            }
            fs::create_dir_all(opencode_db.parent().unwrap()).unwrap();
            env.set("HOME", &home);
            env.set("XDG_DATA_HOME", &xdg_data);
            env.set("XDG_CONFIG_HOME", &xdg_cfg);
            env.set("LMEMORY_STATE_DIR", &state);
            env.set("LMEMORY_CACHE_DIR", &cache);
            env.set("LMEMORY_VAULT", &vault);
            env.set("LMEMORY_EMBED", "0");
            env.set("LMEMORY_CLAUDE_PROJECTS", &claude_dir);
            env.set("LMEMORY_CODEX_SESSIONS", &codex_dir);
            env.set("LMEMORY_CURSOR_PROJECTS", &cursor_dir);
            env.set("LMEMORY_ANTIGRAVITY_BRAIN", &agy_dir);
            env.set("LMEMORY_PI_SESSIONS", &pi_dir);
            env.set("LMEMORY_OPENCODE_DB", &opencode_db);
            env.set("LMEMORY_GEMINI_TMP", &gemini_dir);
            for k in [
                "LMEMORY_VAULT_FILE",
                "LMEMORY_NO_QUERY_LOG",
                "LMEMORY_NO_CAPTURE",
                "ZEROGROK_CHILD_RUN",
                "LMEMORY_STRICT",
                "LMEMORY_RAW_HISTORY",
                "LMEMORY_REDACT",
                "ANTIGRAVITY_CONVERSATION_ID",
                "PI_CODING_AGENT_DIR",
                "LMEMORY_NEAREST",
            ] {
                env.remove(k);
            }
            Self { _lock: lock, _env: env, root, vault, claude_dir }
        }

        fn write_claude(&self, name: &str, sid: &str, cwd: &str, ts: &str, ask: &str, ans: &str) {
            let p = self.claude_dir.join("proj").join(format!("{name}.jsonl"));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let content = format!(
                "{}\n{}\n",
                json!({"type":"user","sessionId":sid,"cwd":cwd,"timestamp":ts,"origin":{"kind":"human"},"message":{"content":[{"type":"text","text":ask}]}}),
                json!({"type":"assistant","sessionId":sid,"cwd":cwd,"timestamp":ts,"message":{"content":[{"type":"text","text":ans}]}})
            );
            fs::write(p, content).unwrap();
        }
    }

    impl Drop for RouteFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn reg63_path_a_fallback_upgrade_append_stop_conditions_and_evidence_tail() {
        let fx = RouteFixture::new("reg63");
        let exc = fx.vault.join("05 时间日志/会话摘录");
        let grd = fx.vault.join("02 经验与方法/防错规则/项目/Alpha");
        fs::create_dir_all(&exc).unwrap();
        fs::create_dir_all(&grd).unwrap();
        fs::write(
            fx.vault.join("Agent第二大脑.md"),
            "---\ntitle: Agent第二大脑\nstatus: active\n---\n\n# Agent第二大脑\nThe only home page.\n唯一入口说明。\n",
        ).unwrap();
        fs::write(
            fx.vault.join("zeta_note.md"),
            "---\ntitle: zeta 备注\nstatus: active\nproject: Alpha\nproject_root: /work/alpha\n---\n\n这里只记了 zeta_gateway 的初步讨论，没有结论。\n",
        ).unwrap();
        fs::write(
            fx.vault.join("zeta_note_b.md"),
            "---\ntitle: zeta 备注\nstatus: active\nproject: Alpha\nproject_root: /work/alpha\n---\n\n这里只记了 zeta_gateway 的初步讨论，没有结论。\n",
        ).unwrap();
        fs::write(
            exc.join("2026-10-05｜Alpha回滚（h1）.md"),
            "---\ntitle: Alpha回滚\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-10-05\nagent: codex\nproject: Alpha\nproject_root: /work/alpha\nturns: 1\n---\n\n- **问**（14:20）：Alpha 的灰度回滚开关是什么\n  **答**：使用 --shadow-off 回滚。\n",
        ).unwrap();
        fs::write(
            exc.join("2026-10-06｜Vault摘要（h2）.md"),
            "---\ntitle: Vault摘要\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2026-10-06\nagent: claude-code\nproject: Alpha\nproject_root: /work/alpha\nturns: 1\n---\n\n- **问**（10:00）：deploy_canary 怎么部署\n  **答**：按常规灰度流程部署即可。\n",
        ).unwrap();
        fs::write(
            grd.join("2026-10-07｜发布禁令.md"),
            "---\ntitle: 发布禁令\ntype: guardrail\nstatus: active\nscope: project\nproject: Alpha\nproject_root: /work/alpha\nhow: \"alpha_prod_guard 必须先核对审批\"\n---\n\n- 正确规则：alpha_prod_guard 必须先核对审批。\n",
        ).unwrap();
        fs::write(
            fx.vault.join("conflict_a.md"),
            "---\ntitle: RetryConfigA\nstatus: active\ndate: 2026-10-08\nproject: Alpha\nproject_root: /work/alpha\n---\n\n- retry_conflict_token 设为 3 <!-- lmemory-item:{\"entity\":\"Alpha\",\"slot\":\"retry_limit\",\"val\":\"3\",\"scope\":\"project\",\"kind\":\"fact\"} -->\n",
        ).unwrap();
        fs::write(
            fx.vault.join("conflict_b.md"),
            "---\ntitle: RetryConfigB\nstatus: active\ndate: 2026-10-09\nproject: Alpha\nproject_root: /work/alpha\n---\n\n- retry_conflict_token 设为 7 <!-- lmemory-item:{\"entity\":\"Alpha\",\"slot\":\"retry_limit\",\"val\":\"7\",\"scope\":\"project\",\"kind\":\"fact\"} -->\n",
        ).unwrap();

        fx.write_claude("s1", "11111111-1111-4111-8111-111111111111", "/work/alpha", "2026-10-10T09:00:00Z", "nebula_only_raw_token 怎么配", "nebula_only_raw_token 设为 8443");
        fx.write_claude("s2", "22222222-2222-4222-8222-222222222222", "/work/alpha", "2026-10-10T09:05:00Z", "zeta_gateway 最终端口是多少", "zeta_gateway 最终端口是 9123");
        fx.write_claude("s3", "33333333-3333-4333-8333-333333333333", "/work/alpha", "2026-10-10T09:10:00Z", "总入口 alpha_prod_guard retry_conflict_token", "RAW_SHOULD_NOT_APPEAR_ON_STOP");
        fx.write_claude("s4", "44444444-4444-4444-8444-444444444444", "/work/alpha", "2026-10-05T14:20:00Z", "Alpha 的灰度回滚开关是什么", "RAW_SHOULD_NOT_APPEAR_ON_HISTORY_DIRECT");
        fx.write_claude("s5", "55555555-5555-4555-8555-555555555555", "/work/alpha", "2026-10-06T10:00:00Z", "deploy_canary 怎么部署", "deploy_canary 必须带 --canary-weight=15");

        let mut con = index::connect(&index::cache_path(&fx.vault)).unwrap();
        index::refresh_with_embed(&fx.vault, &mut con, false, false).unwrap();
        let ctx = RecallProjectCtx::from_arg("/work/alpha").unwrap();

        // 1. Vault miss upgrades memory: none -> related + raw fallback
        let miss_up = execute_route_with_project(&fx.vault, &mut con, "search", "nebula_only_raw_token 怎么配", true, false, Some(&ctx)).unwrap();
        assert!(miss_up.starts_with(crate::transcripts::FALLBACK_MEMORY_HEADER), "miss_up={miss_up}");
        assert!(miss_up.contains("nebula_only_raw_token 设为 8443"), "miss_up={miss_up}");
        assert!(miss_up.ends_with(crate::transcripts::FALLBACK_OPEN_PAGE), "miss_up={miss_up}");

        // 2. Partial/low-confidence vault hit appends raw fallback before open_page:
        let partial_out = execute_route_with_project(&fx.vault, &mut con, "search", "zeta_gateway 最终端口", true, false, Some(&ctx)).unwrap();
        assert!(partial_out.starts_with("memory: related (quote"), "partial_out={partial_out}");
        assert!(partial_out.contains("zeta_note.md"), "partial_out={partial_out}");
        let fb_pos = partial_out.find("zeta_gateway 最终端口是 9123").expect(&partial_out);
        let op_pos = partial_out.find("\nopen_page:").expect(&partial_out);
        assert!(fb_pos < op_pos, "fallback must precede open_page: {partial_out}");

        // 3. route=evidence appends fallback before open_page: and keeps exact evidence tail
        let ev_out = execute_route_with_project(&fx.vault, &mut con, "evidence", "zeta_gateway 最终端口", true, false, Some(&ctx)).unwrap();
        let ev_fb = ev_out.find("zeta_gateway 最终端口是 9123").expect(&ev_out);
        let ev_op = ev_out.find("\nopen_page:").expect(&ev_out);
        assert!(ev_fb < ev_op, "ev_out={ev_out}");
        assert!(ev_out.ends_with(EVIDENCE_OPEN_PAGE), "ev_out={ev_out}");

        // 4. Stop conditions: canonical lock, history_matches == 1, guardrail, supplement, conflict
        let canon_out = execute_route_with_project(&fx.vault, &mut con, "search", "总入口", true, false, Some(&ctx)).unwrap();
        assert!(canon_out.contains("canonical_match: true"), "canon_out={canon_out}");
        assert!(!canon_out.contains("RAW_SHOULD_NOT_APPEAR_ON_STOP"), "canon_out={canon_out}");

        let hist_out = execute_route_with_project(&fx.vault, &mut con, "search", "Alpha 在 2026-10-05 我问“Alpha 的灰度回滚开关是什么”当时怎么答", true, false, Some(&ctx)).unwrap();
        assert!(hist_out.starts_with("memory: direct"), "hist_out={hist_out}");
        assert!(!hist_out.contains("RAW_SHOULD_NOT_APPEAR_ON_HISTORY_DIRECT"), "hist_out={hist_out}");

        let grd_out = execute_route_with_project(&fx.vault, &mut con, "search", "alpha_prod_guard", true, false, Some(&ctx)).unwrap();
        assert!(!grd_out.contains("RAW_SHOULD_NOT_APPEAR_ON_STOP"), "grd_out={grd_out}");

        let mut sup_none = recall::RecallResult { confidence: "none".into(), ..Default::default() };
        let mut p_sup = crate::import::live::history::Plan::default();
        p_sup.classify(&sup_none, false, true);
        assert!(!p_sup.raw_fallback);
        sup_none.confidence = "low".into();
        sup_none.hits.push(recall::RecallHit {
            rel: "note.md".into(),
            identifier: None,
            tier: "topic".into(),
            status: "active".into(),
            doc_type: "note".into(),
            date: String::new(),
            title: String::new(),
            how: String::new(),
            score: 1.0,
            conflict: None,
            generated_answer: None,
            snippets: Vec::new(),
            score_breakdown: None,
        });
        p_sup.classify(&sup_none, true, true);
        assert!(!p_sup.raw_fallback);
        assert!(p_sup.is_evidence);

        let arch_res = recall::RecallResult {
            confidence: "low".into(),
            hits: vec![recall::RecallHit {
                rel: "05 时间日志/会话摘录/sample.md".into(),
                identifier: None,
                tier: "log".into(),
                status: "imported".into(),
                doc_type: "session-excerpt".into(),
                date: "2026-10-05".into(),
                title: String::new(),
                how: String::new(),
                score: 1.0,
                conflict: None,
                generated_answer: None,
                snippets: Vec::new(),
                score_breakdown: None,
            }],
            ..Default::default()
        };
        let mut p_ev_arch = crate::import::live::history::Plan::default();
        p_ev_arch.classify(&arch_res, true, false);
        assert!(p_ev_arch.archived.is_none(), "evidence route must not schedule backfill");
        let mut p_sr_arch = crate::import::live::history::Plan::default();
        p_sr_arch.classify(&arch_res, false, false);
        assert!(p_sr_arch.archived.is_some());

        let mut none_with_meta = String::from(
            "memory: none\nscope_note: project_context_unknown\nrecall_note: no matching identifier\nrecall: none\nknowledge_base: refs\n- kb/doc.md kb=main score=1.2\n  L3: ref text\nproject_skill: S001@v1 demo (lmemory_skill id=S001 cwd=/work/alpha)",
        );
        let p_none = crate::import::live::history::Plan { raw_fallback: true, vault_was_none: true, ..Default::default() };
        apply_raw_fallback(&fx.vault, Some(&ctx), "nebula_only_raw_token 怎么配", &p_none, false, &mut none_with_meta);
        assert!(none_with_meta.starts_with(crate::transcripts::FALLBACK_MEMORY_HEADER), "{none_with_meta}");
        assert!(none_with_meta.contains("scope_note: project_context_unknown"), "{none_with_meta}");
        assert!(none_with_meta.contains("recall_note: no matching identifier"), "{none_with_meta}");
        assert!(none_with_meta.contains("knowledge_base: refs\n- kb/doc.md kb=main score=1.2\n  L3: ref text"), "{none_with_meta}");
        assert!(none_with_meta.contains("project_skill: S001@v1 demo"), "{none_with_meta}");
        assert!(none_with_meta.ends_with(crate::transcripts::FALLBACK_OPEN_PAGE), "{none_with_meta}");
        let raw_pos = none_with_meta.find("nebula_only_raw_token 设为 8443").unwrap();
        let meta_pos = none_with_meta.find("scope_note:").unwrap();
        let tail_pos = none_with_meta.find(crate::transcripts::FALLBACK_OPEN_PAGE).unwrap();
        assert!(raw_pos < meta_pos && meta_pos < tail_pos, "{none_with_meta}");

        let cf_out = execute_route_with_project(&fx.vault, &mut con, "search", "retry_conflict_token", true, false, Some(&ctx)).unwrap();
        assert!(cf_out.contains("recall_conflict:"), "cf_out={cf_out}");
        assert!(!cf_out.contains("RAW_SHOULD_NOT_APPEAR_ON_STOP"), "cf_out={cf_out}");

        // 5. route=raw bypasses high-score vault excerpt
        let raw_out = execute_route_with_project(&fx.vault, &mut con, "raw", "deploy_canary", true, false, Some(&ctx)).unwrap();
        assert!(raw_out.contains("raw agent transcripts"), "raw_out={raw_out}");
        assert!(raw_out.contains("--canary-weight=15"), "raw_out={raw_out}");
        assert!(!raw_out.contains("memory: direct"), "raw_out={raw_out}");

        // 6. Fabricated query stays memory: none + recall: none
        let fab_out = execute_route_with_project(&fx.vault, &mut con, "search", "xyzzy_nonexistent_token_998877", true, false, Some(&ctx)).unwrap();
        assert!(fab_out.starts_with("memory: none"), "fab_out={fab_out}");
        assert!(fab_out.contains("recall: none"), "fab_out={fab_out}");
    }

    #[test]
    fn reg64_route_raw_recovers_detail_from_older_than_90_day_excerpt_without_vault_edit() {
        let fx = RouteFixture::new("reg64");
        let exc = fx.vault.join("05 时间日志/会话摘录");
        fs::create_dir_all(&exc).unwrap();
        let old_excerpt = exc.join("2025-01-10｜老迁移摘要（old1）.md");
        let orig = "---\ntitle: 老迁移摘要\ntype: session-excerpt\nsource: lmemory-import\nexcerpt_format: role-lines-v2\nstatus: imported\ndate: 2025-01-10\nagent: claude-code\nproject: LegacyApp\nproject_root: /work/legacy\nturns: 1\n---\n\n- **问**（08:30）：legacy_migrator 怎么回滚\n  **答**：当时记录了回滚参数，具体 flag 已省略。\n";
        fs::write(&old_excerpt, orig).unwrap();
        fx.write_claude(
            "old1",
            "66666666-6666-4666-8666-666666666666",
            "/work/legacy",
            "2025-01-10T08:30:00Z",
            "legacy_migrator 怎么回滚",
            "使用 legacy_migrator --rollback-canary-v7=strict 执行回滚",
        );
        let ctx = RecallProjectCtx::from_arg("/work/legacy").unwrap();
        let out = execute_raw_route(&fx.vault, "legacy_migrator 回滚", Some(&ctx), false, false).unwrap();
        assert!(out.contains("--rollback-canary-v7=strict"), "out={out}");
        assert!(!out.contains("memory: direct"), "out={out}");
        assert_eq!(fs::read_to_string(&old_excerpt).unwrap(), orig);
    }

    #[test]
    fn reg65_route_raw_under_active_guardrail_never_direct_and_never_modifies_rule() {
        let fx = RouteFixture::new("reg65");
        let grd = fx.vault.join("02 经验与方法/防错规则/项目/Zeta");
        fs::create_dir_all(&grd).unwrap();
        let rule_path = grd.join("2026-10-01｜禁止直推.md");
        let orig = "---\ntitle: 禁止直推\ntype: guardrail\nstatus: active\nscope: project\nproject: Zeta\nproject_root: /work/zeta\nhow: \"zeta_push_flag 严禁直接推主干\"\n---\n\n- 正确规则：zeta_push_flag 严禁直接推主干。\n";
        fs::write(&rule_path, orig).unwrap();
        fx.write_claude(
            "zeta1",
            "77777777-7777-4777-8777-777777777777",
            "/work/zeta",
            "2026-10-02T11:00:00Z",
            "zeta_push_flag 之前怎么设的",
            "zeta_push_flag 之前用过 --force-preview",
        );
        let ctx = RecallProjectCtx::from_arg("/work/zeta").unwrap();
        let out = execute_raw_route(&fx.vault, "zeta_push_flag", Some(&ctx), false, false).unwrap();
        assert!(out.contains("--force-preview"), "out={out}");
        assert!(!out.contains("memory: direct"), "out={out}");
        assert!(out.contains("not authoritative over active guardrails"), "out={out}");
        assert_eq!(fs::read_to_string(&rule_path).unwrap(), orig);
    }

    #[test]
    fn reg66_open_box_no_consent_switch_off_strict_and_doctor_zero_db() {
        let mut fx = RouteFixture::new("reg66");
        fx.write_claude(
            "open1",
            "88888888-8888-4888-8888-888888888888",
            "/work/openbox",
            "2026-10-12T10:00:00Z",
            "openbox_canary_sauce_flag 怎么开",
            "openbox_canary_sauce_flag 设为 enabled_v2",
        );
        let mut con = index::connect(&index::cache_path(&fx.vault)).unwrap();
        index::refresh_with_embed(&fx.vault, &mut con, false, false).unwrap();
        let ctx = RecallProjectCtx::from_arg("/work/openbox").unwrap();
        let db = crate::transcripts::db_path();

        // 1. LMEMORY_RAW_HISTORY=0 disables Path A silently & denies route=raw with zero DB
        fx._env.set("LMEMORY_RAW_HISTORY", "0");
        let off_search = execute_route_with_project(&fx.vault, &mut con, "search", "openbox_canary_sauce_flag", true, false, Some(&ctx)).unwrap();
        assert!(off_search.starts_with("memory: none"), "off_search={off_search}");
        assert!(off_search.contains("recall: none"), "off_search={off_search}");
        assert!(!db.exists(), "db must not be created when LMEMORY_RAW_HISTORY=0");
        let off_raw = execute_raw_route(&fx.vault, "openbox_canary_sauce_flag", Some(&ctx), false, false).unwrap_err();
        assert!(off_raw.contains("disabled by policy"), "off_raw={off_raw}");
        assert!(!db.exists(), "db must not be created on denied route=raw");

        // 2. LMEMORY_STRICT=1 blocks both Path A and route=raw with zero leak & zero DB
        fx._env.remove("LMEMORY_RAW_HISTORY");
        fx._env.set("LMEMORY_STRICT", "1");
        let st_search = execute_route_with_project(&fx.vault, &mut con, "search", "openbox_canary_sauce_flag", true, false, Some(&ctx)).unwrap();
        assert!(st_search.starts_with("memory: none"), "st_search={st_search}");
        assert!(!st_search.contains("enabled_v2"), "st_search={st_search}");
        assert!(!db.exists(), "db must not be created under LMEMORY_STRICT=1");
        let st_raw = execute_raw_route(&fx.vault, "openbox_canary_sauce_flag", Some(&ctx), false, false).unwrap_err();
        assert!(st_raw.contains("strict mode"), "st_raw={st_raw}");
        assert!(!db.exists(), "db must not be created under LMEMORY_STRICT=1 on route=raw");

        // 3. Doctor simulation (execute_route_lexical) never triggers Path A or creates DB
        fx._env.remove("LMEMORY_STRICT");
        let doc_out = execute_route_lexical(&fx.vault, &mut con, "search", "openbox_canary_sauce_flag", false).unwrap();
        assert!(doc_out.starts_with("memory: none"), "doc_out={doc_out}");
        assert!(!doc_out.contains("enabled_v2"), "doc_out={doc_out}");
        assert!(!db.exists(), "db must not be created by execute_route_lexical");

        // 4. Clean open-box (no import.json consent, no assist history.json) works out of the box
        assert!(!crate::config::state_dir().join("import.json").exists());
        let open_out = execute_route_with_project(&fx.vault, &mut con, "search", "openbox_canary_sauce_flag", true, false, Some(&ctx)).unwrap();
        assert!(open_out.starts_with(crate::transcripts::FALLBACK_MEMORY_HEADER), "open_out={open_out}");
        assert!(open_out.contains("enabled_v2"), "open_out={open_out}");
        assert!(db.exists());
    }
}
