use crate::config::{env_flag_on, expand_tilde, sha256_hex, VERSION};
use crate::index;
use crate::ops::{
    experience_digest_on, learn_experience, load_users_file, match_user_token, note_now,
    show_skill, skills_listing, team_changes_text, team_record, upsert_guardrail,
    user_opens_bank, GuardrailInput, UserEntry,
};
use crate::recall::RecallProjectCtx;
use crate::route::execute_route_with_project;
use chrono::Utc;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Response, Server, StatusCode};

pub const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_HTTP_BODY: usize = 1_000_000;

struct Metrics {
    started: Instant,
    tool_calls: Mutex<BTreeMap<(String, String, String), u64>>,
    refusals: Mutex<BTreeMap<String, u64>>,
    conflicts: Mutex<BTreeMap<String, u64>>,
    req_count: AtomicU64,
    req_sum_ms: AtomicU64,
}

impl Metrics {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            tool_calls: Mutex::new(BTreeMap::new()),
            refusals: Mutex::new(BTreeMap::new()),
            conflicts: Mutex::new(BTreeMap::new()),
            req_count: AtomicU64::new(0),
            req_sum_ms: AtomicU64::new(0),
        }
    }

    fn record_call(&self, vault_lbl: &str, tool: &str, is_err: bool, refused: bool, dur_ms: u64) {
        let outcome = if is_err { "error" } else { "ok" };
        if let Ok(mut map) = self.tool_calls.lock() {
            *map.entry((vault_lbl.to_string(), tool.to_string(), outcome.to_string()))
                .or_insert(0) += 1;
        }
        if refused {
            if let Ok(mut rmap) = self.refusals.lock() {
                *rmap.entry(vault_lbl.to_string()).or_insert(0) += 1;
            }
        }
        self.req_count.fetch_add(1, Ordering::Relaxed);
        self.req_sum_ms.fetch_add(dur_ms, Ordering::Relaxed);
    }

    fn render_prometheus(&self) -> String {
        let up_s = self.started.elapsed().as_secs();
        let mut lines = vec![
            "lmemory_up 1".to_string(),
            format!("lmemory_uptime_seconds {up_s}"),
        ];
        if let Ok(map) = self.tool_calls.lock() {
            for ((v, t, o), c) in map.iter() {
                lines.push(format!(
                    "lmemory_tool_calls_total{{vault=\"{v}\",tool=\"{t}\",outcome=\"{o}\"}} {c}"
                ));
            }
        }
        if let Ok(rmap) = self.refusals.lock() {
            for (v, c) in rmap.iter() {
                lines.push(format!("lmemory_refusals_total{{vault=\"{v}\"}} {c}"));
            }
        }
        if let Ok(cmap) = self.conflicts.lock() {
            for (v, c) in cmap.iter() {
                lines.push(format!(
                    "lmemory_correction_conflicts_total{{vault=\"{v}\"}} {c}"
                ));
            }
        }
        let cnt = self.req_count.load(Ordering::Relaxed);
        let sum_s = (self.req_sum_ms.load(Ordering::Relaxed) as f64) / 1000.0;
        lines.push(format!("lmemory_request_seconds_count {cnt}"));
        lines.push(format!("lmemory_request_seconds_sum {sum_s:.4}"));
        format!("{}\n", lines.join("\n"))
    }
}

struct SessionCtx {
    client_name: String,
    sampling_declared: bool,
}

impl Default for SessionCtx {
    fn default() -> Self {
        Self {
            client_name: "mcp-client".to_string(),
            sampling_declared: false,
        }
    }
}

struct CachedConn {
    con: Connection,
    last_refresh: Instant,
    doc_count: usize,
}

struct ServerConfig {
    default_vault: Option<PathBuf>,
    banks: BTreeMap<String, PathBuf>,
    bank_tokens: BTreeMap<String, String>,
    shared_token: Option<String>,
    users_file: Option<PathBuf>,
    allow_origins: Vec<String>,
    label: String,
    is_http: bool,
    allow_write: bool,
    compact_receipts: bool,
    full_schema: bool,
    refresh_every_secs: u64,
    metrics: Metrics,
    ctx: Mutex<SessionCtx>,
    conns: Mutex<HashMap<PathBuf, CachedConn>>,
}

impl ServerConfig {
    fn invalidate_vault(&self, vault: &Path) {
        if let Ok(mut map) = self.conns.lock() {
            map.remove(vault);
        }
    }
}

#[cfg(test)]
pub(crate) fn compact_schema_budget_check(may_write: bool, has_skills: bool) -> (usize, usize) {
    let dummy_cfg = ServerConfig {
        default_vault: None,
        banks: BTreeMap::new(),
        bank_tokens: BTreeMap::new(),
        shared_token: None,
        users_file: None,
        allow_origins: Vec::new(),
        label: String::new(),
        is_http: false,
        allow_write: may_write,
        compact_receipts: true,
        full_schema: false,
        refresh_every_secs: 2,
        metrics: Metrics::new(),
        ctx: Mutex::new(SessionCtx::default()),
        conns: Mutex::new(HashMap::new()),
    };
    let inst_c = build_instructions(&dummy_cfg, may_write, has_skills);
    let mut tools_c = build_tools_list(&dummy_cfg, None, may_write, false);
    if has_skills {
        tools_c.push(json!({
            "name": "lmemory_skill",
            "description": "Skill",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        }));
    }
    let compact_bytes = inst_c.len() + serde_json::to_string(&tools_c).unwrap_or_default().len();
    let full_cfg = ServerConfig {
        full_schema: true,
        ..dummy_cfg
    };
    let inst_f = build_instructions(&full_cfg, may_write, has_skills);
    let tools_f = build_tools_list(&full_cfg, None, may_write, false);
    let full_bytes = inst_f.len() + serde_json::to_string(&tools_f).unwrap_or_default().len();
    (compact_bytes, full_bytes)
}

fn build_instructions(cfg: &ServerConfig, may_write: bool, has_skills: bool) -> String {
    let mut base = if cfg.full_schema {
        "Lmemory MCP Server: look up the user's plain-Markdown memory vault before answering questions that depend on prior project decisions, preferences, corrections, architecture, or earlier sessions. First line is `memory: direct` (answer & cite), `memory: related` (quote exact answering sentence or say not in memory), or `memory: none` (do not guess). Pages under `knowledge_base:` are external reference material, never the user's own decision. Call `lmemory_correct` immediately when the user corrects you, `lmemory_learn` to record reusable lessons, and `lmemory_note` for quick notes.".to_string()
    } else {
        "Vault: lmemory_ask (direct|related|none; read hit page if snippet partial; recall: none=unknown; knowledge_base:=ref).".to_string()
    };
    if may_write && !cfg.full_schema {
        base.push_str(" lmemory_correct.");
        if experience_digest_on() {
            base.push_str(" lmemory_learn.");
        }
    }
    if has_skills {
        base.push_str(if cfg.full_schema {
            " Use `lmemory_skill` to read listed skills."
        } else {
            " lmemory_skill."
        });
    }
    if !cfg.label.is_empty() {
        base.push_str(&format!(" '{}' vault.", cfg.label));
    }
    base
}

fn build_tools_list(
    cfg: &ServerConfig,
    vault_opt: Option<&Path>,
    may_write: bool,
    has_users: bool,
) -> Vec<Value> {
    let full = cfg.full_schema;
    let mut tools = Vec::new();

    // Keep compact schema total (`len(instructions) + len(json(tools))`) strictly <= 1500 bytes!
    if full {
        tools.push(json!({
            "name": "lmemory_ask",
            "description": "Look up the user's vault for one question. Returns `memory: direct|related|none`, matching pages with `how` and line quotes, and optional `knowledge_base:` references. Pass `project` to scope project guardrails.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "question": { "type": "string" },
                    "route": {
                        "type": "string",
                        "enum": ["search", "preference", "correction", "memory", "project", "suggest"]
                    },
                    "project": { "type": "string" }
                }
            }
        }));
        tools.push(json!({
            "name": "lmemory_status",
            "description": "Health of the memory vault, index, and nightly self-evolution job.",
            "inputSchema": { "type": "object", "properties": {} }
        }));
    } else {
        tools.push(json!({
            "name": "lmemory_ask",
            "description": "Search vault (read partial hits; knowledge_base:=ref)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "question": { "type": "string" },
                    "route": { "type": "string" },
                    "project": { "type": "string" }
                }
            }
        }));
        tools.push(json!({
            "name": "lmemory_status",
            "description": "Status",
            "inputSchema": { "type": "object" }
        }));
    }

    if may_write {
        if full {
            tools.push(json!({
                "name": "lmemory_note",
                "description": "Append a one-sentence decision, correction, or note to today's notes page with git audit trail.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "kind": { "type": "string", "enum": ["decision", "correction", "note"] }
                    },
                    "required": ["text"]
                }
            }));
            tools.push(json!({
                "name": "lmemory_correct",
                "description": "Record a user correction or AI guardrail immediately into the dedicated Guardrails folder, superseding old rules/pages as needed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "new": { "type": "string" },
                        "old": { "type": "string" },
                        "page": { "type": "string" },
                        "scope": { "type": "string", "enum": ["project", "global"] },
                        "project": { "type": "string" },
                        "when": { "type": "string" },
                        "category": {
                            "type": "string",
                            "enum": ["wrong_edit", "bad_advice", "missing_test", "process_rule", "correction"]
                        }
                    },
                    "required": ["new"]
                }
            }));
        } else {
            tools.push(json!({
                "name": "lmemory_note",
                "description": "Note",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "kind": { "type": "string" }
                    },
                    "required": ["text"]
                }
            }));
            tools.push(json!({
                "name": "lmemory_correct",
                "description": "Guardrail",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "new": { "type": "string" },
                        "old": { "type": "string" },
                        "page": { "type": "string" },
                        "scope": { "type": "string" },
                        "project": { "type": "string" },
                        "when": { "type": "string" }
                    },
                    "required": ["new"]
                }
            }));
        }

        if experience_digest_on() {
            tools.push(json!({
                "name": "lmemory_learn",
                "description": if full {
                    "Save a reusable cross-project experience card (general lesson without project-specific names)."
                } else {
                    "Learn"
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "situation": { "type": "string" },
                        "action": { "type": "string" },
                        "result": { "type": "string" },
                        "lesson": { "type": "string" },
                        "subject": { "type": "array", "items": { "type": "string" } },
                        "title": { "type": "string" },
                        "same_as": { "type": "string" },
                        "quotes": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["situation"]
                }
            }));
        }
    }

    if cfg.is_http && (cfg.allow_write || has_users) {
        tools.push(json!({
            "name": "lmemory_changes",
            "description": if full { "List recent team write changes." } else { "Changes" },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "page": { "type": "string" },
                    "who": { "type": "string" },
                    "text": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        }));
    }

    if env::var("LMEMORY_TOPICS").ok().as_deref() == Some("1") {
        tools.push(json!({
            "name": "lmemory_topics",
            "description": if full { "List standing index topics." } else { "Topics" },
            "inputSchema": {
                "type": "object",
                "properties": { "group": { "type": "string" } }
            }
        }));
    }

    if let Some(v) = vault_opt {
        let sk = skills_listing(v);
        if !sk.is_empty() {
            tools.push(json!({
                "name": "lmemory_skill",
                "description": if full { "Read a vault skill by ID." } else { "Skill" },
                "inputSchema": {
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"]
                }
            }));
        }
    }

    tools
}

fn call_tool(
    cfg: &ServerConfig,
    vault_opt: Option<&Path>,
    bank_label: &str,
    user_opt: Option<&UserEntry>,
    auth_kind: &str,
    tool_name: &str,
    args_obj: &serde_json::Map<String, Value>,
) -> (String, bool, bool) {
    // Returns (text, is_error, is_refusal)
    let may_write = cfg.allow_write && user_opt.map_or(true, |u| u.role != "read");
    let eff_label = if !bank_label.is_empty() {
        bank_label
    } else {
        cfg.label.as_str()
    };
    let prefix = if eff_label.is_empty() {
        String::new()
    } else {
        format!("vault_label: {eff_label}\n")
    };
    let who = user_opt.map(|u| u.name.as_str()).unwrap_or("local");
    let client_name = cfg
        .ctx
        .lock()
        .map(|c| c.client_name.clone())
        .unwrap_or_else(|_| "mcp".to_string());

    match tool_name {
        "lmemory_ask" => {
            // Accept `question` as a fallback parameter alias when lightweight MCP clients omit `query`.
            let q = args_obj
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    args_obj
                        .get("question")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("");
            if q.is_empty() {
                return ("query is required".to_string(), true, false);
            }
            let rname = args_obj
                .get("route")
                .and_then(|v| v.as_str())
                .unwrap_or("search");
            let proj_ctx = args_obj
                .get("project")
                .or_else(|| args_obj.get("cwd"))
                .and_then(|v| v.as_str())
                .and_then(RecallProjectCtx::from_arg);
            let Some(v) = vault_opt else {
                return (
                    "No vault configured: set LMEMORY_VAULT or pass --vault.".to_string(),
                    true,
                    false,
                );
            };
            if !v.is_dir() {
                return (
                    format!("Vault directory does not exist: {}", v.display()),
                    true,
                    false,
                );
            }
            let mut guard = match cfg.conns.lock() {
                Ok(g) => g,
                Err(_) => return ("Failed to lock recall connection".to_string(), true, false),
            };
            let vbuf = v.to_path_buf();
            let entry = if let Some(c) = guard.get_mut(&vbuf) {
                c
            } else {
                let db_p = index::cache_path(v);
                let Ok(mut con) = index::connect(&db_p) else {
                    return ("Failed to open recall index".to_string(), true, false);
                };
                let doc_count = index::refresh(v, &mut con, false)
                    .map(|st| st.docs)
                    .unwrap_or(0);
                guard.insert(
                    vbuf.clone(),
                    CachedConn {
                        con,
                        last_refresh: Instant::now(),
                        doc_count,
                    },
                );
                guard.get_mut(&vbuf).unwrap()
            };
            let need_refresh = entry.doc_count <= 500
                || entry.last_refresh.elapsed() >= Duration::from_secs(cfg.refresh_every_secs.max(2));
            if need_refresh {
                if let Ok(st) = index::refresh(v, &mut entry.con, false) {
                    entry.doc_count = st.docs;
                }
                entry.last_refresh = Instant::now();
            }
            match execute_route_with_project(
                v,
                &mut entry.con,
                rname,
                q,
                cfg.compact_receipts,
                false,
                proj_ctx.as_ref(),
            ) {
                Ok(body) => {
                    let refused = body.contains("\nrecall: none") || body.starts_with("memory: none");
                    (format!("{prefix}{body}"), false, refused)
                }
                Err(msg) => (msg, true, false),
            }
        }
        "lmemory_status" => {
            let Some(v) = vault_opt else {
                return (
                    "No vault configured: run the Lmemory one-line install, or set LMEMORY_VAULT (or the old name OBSIDIAN_VAULT) for this server.".to_string(),
                    true,
                    false,
                );
            };
            let samp = cfg.ctx.lock().map_or(false, |c| c.sampling_declared);
            let body = crate::route::run_status_route(v);
            let tail = format!(
                "\nclient_sampling: {} (Lmemory does not use MCP sampling; with no key it borrows the agent's own CLI, see llm.py)",
                if samp { "declared" } else { "not declared" }
            );
            (format!("{prefix}{body}{tail}"), false, false)
        }
        "lmemory_note" => {
            if !cfg.allow_write {
                return ("unknown tool lmemory_note".to_string(), true, false);
            }
            if !may_write {
                return (
                    "lmemory_note: this token is read-only".to_string(),
                    true,
                    false,
                );
            }
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let text = args_obj
                .get("text")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let kind = args_obj
                .get("kind")
                .and_then(|x| x.as_str())
                .unwrap_or("note");
            match note_now(v, text, kind, who, &client_name, cfg.is_http) {
                Ok(msg) => {
                    cfg.invalidate_vault(v);
                    if cfg.is_http {
                        team_record(v, who, &client_name, auth_kind, "lmemory_note", "", &[], text);
                    }
                    (format!("{prefix}{msg}"), false, false)
                }
                Err(e) => (e, true, false),
            }
        }
        "lmemory_correct" => {
            if !cfg.allow_write {
                return ("unknown tool lmemory_correct".to_string(), true, false);
            }
            if !may_write {
                return (
                    "lmemory_correct: this token is read-only".to_string(),
                    true,
                    false,
                );
            }
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let new_t = args_obj
                .get("new")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim();
            if new_t.is_empty() {
                return ("new is required".to_string(), true, false);
            }
            let old_t = args_obj.get("old").and_then(|x| x.as_str());
            let page_t = args_obj.get("page").and_then(|x| x.as_str());
            let scope_t = args_obj.get("scope").and_then(|x| x.as_str());
            let proj_t = args_obj
                .get("project")
                .or_else(|| args_obj.get("cwd"))
                .and_then(|x| x.as_str());
            let when_t = args_obj.get("when").and_then(|x| x.as_str());
            let cat_t = args_obj.get("category").and_then(|x| x.as_str());
            match upsert_guardrail(
                v,
                &GuardrailInput {
                    new_text: new_t,
                    old_text: old_t,
                    when: when_t,
                    scope: scope_t,
                    project: proj_t,
                    category: cat_t,
                    page: page_t,
                    who: Some(who),
                    source: Some("lmemory-correct"),
                    commit_git: true,
                    ..Default::default()
                },
            ) {
                Ok(res) => {
                    cfg.invalidate_vault(v);
                    if !res.conflicts.is_empty() {
                        if let Ok(mut cm) = cfg.metrics.conflicts.lock() {
                            *cm.entry(eff_label.to_string()).or_insert(0) += 1;
                        }
                    }
                    if cfg.is_http {
                        team_record(
                            v,
                            who,
                            &client_name,
                            auth_kind,
                            "lmemory_correct",
                            &res.run,
                            std::slice::from_ref(&res.written),
                            new_t,
                        );
                    }
                    let mut lines = vec![
                        format!("corrected: {} ({})", res.written, res.mode),
                        format!("superseded: {}", res.superseded.join(", ")),
                    ];
                    if !res.conflicts.is_empty() {
                        lines.push(format!("conflict: {}", res.conflicts.join("; ")));
                    }
                    lines.push(format!("run: {}", res.run));
                    if user_opt.is_some() {
                        lines.push(format!("by: {who}"));
                    }
                    lines.push(format!("undo: {}", res.undo));
                    (format!("{prefix}{}", lines.join("\n")), false, false)
                }
                Err(e) => (e, true, false),
            }
        }
        "lmemory_learn" => {
            if !cfg.allow_write || !experience_digest_on() {
                return ("unknown tool lmemory_learn".to_string(), true, false);
            }
            if !may_write {
                return (
                    "lmemory_learn: this token is read-only".to_string(),
                    true,
                    false,
                );
            }
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let val = Value::Object(args_obj.clone());
            match learn_experience(v, &val, Some(who), true) {
                Ok(msg) => {
                    cfg.invalidate_vault(v);
                    (format!("{prefix}{msg}"), false, false)
                }
                Err(e) => (e, true, false),
            }
        }
        "lmemory_skill" => {
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let id = args_obj.get("id").and_then(|x| x.as_str()).unwrap_or("").trim();
            if id.is_empty() {
                return ("id is required".to_string(), true, false);
            }
            match show_skill(v, id, may_write) {
                Ok(txt) => (format!("{prefix}{txt}"), false, false),
                Err(e) => (e, true, false),
            }
        }
        "lmemory_changes" => {
            if !cfg.is_http {
                return ("unknown tool lmemory_changes".to_string(), true, false);
            }
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let page = args_obj.get("page").and_then(|x| x.as_str()).unwrap_or("");
            let who_f = args_obj.get("who").and_then(|x| x.as_str()).unwrap_or("");
            let text_f = args_obj.get("text").and_then(|x| x.as_str()).unwrap_or("");
            let lim = args_obj
                .get("limit")
                .and_then(|x| x.as_u64())
                .unwrap_or(20)
                .clamp(1, 200) as usize;
            let body = team_changes_text(v, page, who_f, text_f, lim);
            (format!("{prefix}{body}"), false, false)
        }
        "lmemory_topics" => {
            if env::var("LMEMORY_TOPICS").ok().as_deref() != Some("1") {
                return ("unknown tool lmemory_topics".to_string(), true, false);
            }
            let Some(v) = vault_opt else {
                return ("No vault configured".to_string(), true, false);
            };
            let grp = args_obj.get("group").and_then(|x| x.as_str()).unwrap_or("");
            let body = crate::ops::standing_topics_text(v, grp);
            (format!("{prefix}{body}"), false, false)
        }
        other => (format!("unknown tool {other}"), true, false),
    }
}

fn handle_rpc_object(
    cfg: &ServerConfig,
    vault_opt: Option<&Path>,
    bank_label: &str,
    user_opt: Option<&UserEntry>,
    auth_kind: &str,
    has_users: bool,
    obj: &serde_json::Map<String, Value>,
) -> Option<Value> {
    let has_id = obj.contains_key("id") && !obj.get("id").unwrap().is_null();
    let id_val = obj.get("id").cloned().unwrap_or(Value::Null);
    let method = obj.get("method").and_then(|m| m.as_str()).unwrap_or("");

    if !has_id {
        // Notification (e.g. `notifications/initialized`)
        return None;
    }

    match method {
        "initialize" => {
            let params = obj.get("params").and_then(|p| p.as_object());
            let asked_proto = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2025-11-25");
            let proto = if PROTOCOLS.contains(&asked_proto) {
                asked_proto
            } else {
                "2025-11-25"
            };
            if let Ok(mut c) = cfg.ctx.lock() {
                if let Some(cname) = params
                    .and_then(|p| p.get("clientInfo"))
                    .and_then(|ci| ci.get("name"))
                    .and_then(|n| n.as_str())
                {
                    let clean: String = cname.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !clean.is_empty() {
                        c.client_name = clean.chars().take(60).collect();
                    }
                }
                c.sampling_declared = params
                    .and_then(|p| p.get("capabilities"))
                    .and_then(|cap| cap.as_object())
                    .map_or(false, |cap| cap.contains_key("sampling"));
            }
            let may_write = cfg.allow_write && user_opt.map_or(true, |u| u.role != "read");
            let has_skills = vault_opt.map_or(false, |v| !skills_listing(v).is_empty());
            let title = if !bank_label.is_empty() {
                format!("Lmemory ({bank_label})")
            } else if !cfg.label.is_empty() {
                format!("Lmemory ({})", cfg.label)
            } else {
                "Lmemory".to_string()
            };
            let instructions = build_instructions(cfg, may_write, has_skills);
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "lmemory",
                        "title": title,
                        "version": VERSION
                    },
                    "instructions": instructions
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => {
            let may_write = cfg.allow_write && user_opt.map_or(true, |u| u.role != "read");
            let tools = build_tools_list(cfg, vault_opt, may_write, has_users);
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let t0 = Instant::now();
            let params = obj.get("params").and_then(|p| p.as_object());
            let tname = params
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            let empty_map = serde_json::Map::new();
            let args_map = params
                .and_then(|p| p.get("arguments"))
                .and_then(|a| a.as_object())
                .unwrap_or(&empty_map);
            let (text, is_err, refused) = call_tool(
                cfg,
                vault_opt,
                bank_label,
                user_opt,
                auth_kind,
                tname,
                args_map,
            );
            let vlbl = if !bank_label.is_empty() {
                bank_label
            } else if !cfg.label.is_empty() {
                &cfg.label
            } else {
                "default"
            };
            cfg.metrics.record_call(
                vlbl,
                tname,
                is_err,
                refused,
                t0.elapsed().as_millis() as u64,
            );
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_err
                }
            }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("method not found: {other}")
            }
        })),
    }
}

fn read_token_file(path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("cannot read token file {}: {e}", path.display()))?;
    let tok = raw.trim().to_string();
    if tok.len() < 16 {
        return Err(format!(
            "token in {} must be at least 16 characters",
            path.display()
        ));
    }
    Ok(tok)
}

fn json_http_resp(status: u16, body: &Value, extra_headers: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let mut r = Response::from_data(bytes).with_status_code(StatusCode(status));
    if let Ok(h) = Header::from_bytes("Content-Type", "application/json; charset=utf-8") {
        r = r.with_header(h);
    }
    for (k, v) in extra_headers {
        if let Ok(h) = Header::from_bytes(*k, *v) {
            r = r.with_header(h);
        }
    }
    r
}

pub fn cli_mcp(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut http_addr: Option<String> = None;
    let mut token_file: Option<PathBuf> = None;
    let mut allow_origins: Vec<String> = Vec::new();
    let mut label = env::var("LMEMORY_LABEL").unwrap_or_default();
    let mut log_queries = false;
    let mut allow_write_flag = false;
    let mut banks: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut bank_token_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut users_file: Option<PathBuf> = None;

    let name_re = regex::Regex::new(r"^[A-Za-z0-9_-]+$").unwrap();
    let mut refresh_every_secs: u64 = 2;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => {
                vault = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--http" if i + 1 < args.len() => {
                http_addr = Some(args[i + 1].clone());
                i += 2;
            }
            "--token-file" if i + 1 < args.len() => {
                token_file = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            "--allow-origin" if i + 1 < args.len() => {
                allow_origins.push(args[i + 1].clone());
                i += 2;
            }
            "--label" if i + 1 < args.len() => {
                label = args[i + 1].clone();
                i += 2;
            }
            "--log-queries" => {
                log_queries = true;
                i += 1;
            }
            "--allow-write" => {
                allow_write_flag = true;
                i += 1;
            }
            "--workers" if i + 1 < args.len() => {
                i += 2;
            }
            "--refresh-every" if i + 1 < args.len() => {
                refresh_every_secs = args[i + 1].parse().unwrap_or(2);
                i += 2;
            }
            "--bank" if i + 1 < args.len() => {
                let Some((k, v)) = args[i + 1].split_once('=') else {
                    eprintln!("--bank expects NAME=PATH");
                    return 2;
                };
                if !name_re.is_match(k) {
                    eprintln!("invalid bank name: {k}");
                    return 2;
                }
                banks.insert(k.to_string(), expand_tilde(v));
                i += 2;
            }
            "--bank-token" if i + 1 < args.len() => {
                let Some((k, v)) = args[i + 1].split_once('=') else {
                    eprintln!("--bank-token expects NAME=FILE");
                    return 2;
                };
                bank_token_files.insert(k.to_string(), expand_tilde(v));
                i += 2;
            }
            "--users" if i + 1 < args.len() => {
                users_file = Some(expand_tilde(&args[i + 1]));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let is_http = http_addr.is_some();
    if !is_http && (!banks.is_empty() || users_file.is_some()) {
        eprintln!("--bank and --users require --http");
        return 2;
    }

    let shared_token = if let Some(ref tf) = token_file {
        match read_token_file(tf) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    } else {
        None
    };

    let mut bank_tokens = BTreeMap::new();
    for (bname, bf) in &bank_token_files {
        match read_token_file(bf) {
            Ok(t) => {
                bank_tokens.insert(bname.clone(), t);
            }
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    }

    if let Some(ref uf) = users_file {
        match load_users_file(uf) {
            Ok(u) if !u.is_empty() => {}
            Ok(_) => {
                eprintln!("users file contains 0 valid users");
                return 2;
            }
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    }

    if is_http && !log_queries {
        env::set_var("LMEMORY_NO_QUERY_LOG", "1");
    }

    let resolved_vault = vault.or_else(|| crate::config::vault_path(None));
    let compact_receipts = env::var("LMEMORY_COMPACT").ok().as_deref() != Some("0");
    let full_schema = env_flag_on("LMEMORY_FULL_SCHEMA", false);

    let cfg = ServerConfig {
        default_vault: resolved_vault,
        banks,
        bank_tokens,
        shared_token,
        users_file,
        allow_origins,
        label,
        is_http,
        allow_write: if is_http { allow_write_flag } else { true },
        compact_receipts,
        full_schema,
        refresh_every_secs,
        metrics: Metrics::new(),
        ctx: Mutex::new(SessionCtx::default()),
        conns: Mutex::new(HashMap::new()),
    };

    if !is_http {
        // Stdio JSON-RPC loop
        let stdin = io::stdin();
        let mut stdout = io::stdout();
        for line_res in stdin.lock().lines() {
            let Ok(line) = line_res else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => handle_rpc_object(
                    &cfg,
                    cfg.default_vault.as_deref(),
                    "",
                    None,
                    "stdio",
                    false,
                    &map,
                ),
                Ok(Value::Array(arr)) => {
                    let mut out = Vec::new();
                    for item in arr {
                        if let Value::Object(map) = item {
                            if let Some(r) = handle_rpc_object(
                                &cfg,
                                cfg.default_vault.as_deref(),
                                "",
                                None,
                                "stdio",
                                false,
                                &map,
                            ) {
                                out.push(r);
                            }
                        }
                    }
                    if out.is_empty() {
                        None
                    } else {
                        Some(Value::Array(out))
                    }
                }
                _ => Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": "parse error" }
                })),
            };
            if let Some(resp_val) = reply {
                if let Ok(s) = serde_json::to_string(&resp_val) {
                    let _ = writeln!(stdout, "{s}");
                    let _ = stdout.flush();
                }
            }
        }
        return 0;
    }

    // Streamable HTTP mode
    let raw_addr = http_addr.unwrap();
    let (host_str, port_u16) = if let Some((h, p)) = raw_addr.rsplit_once(':') {
        let clean_h = h.trim_start_matches('[').trim_end_matches(']');
        let Ok(pn) = p.parse::<u16>() else {
            eprintln!("invalid port: {p}");
            return 2;
        };
        (clean_h.to_string(), pn)
    } else if let Ok(pn) = raw_addr.parse::<u16>() {
        ("127.0.0.1".to_string(), pn)
    } else {
        eprintln!("invalid --http address: {raw_addr}");
        return 2;
    };

    let is_loopback = matches!(host_str.as_str(), "127.0.0.1" | "::1" | "localhost");
    if !is_loopback && cfg.users_file.is_none() {
        let protected = if cfg.banks.is_empty() {
            cfg.shared_token.is_some()
        } else {
            cfg.shared_token.is_some()
                || cfg
                    .banks
                    .keys()
                    .all(|b| cfg.bank_tokens.contains_key(b))
        };
        if !protected {
            eprintln!("refusing to listen on {host_str}: token authentication is required on non-loopback interfaces");
            return 2;
        }
    }

    // Warm indexes before announcing listening JSON
    if cfg.banks.is_empty() {
        if let Some(ref v) = cfg.default_vault {
            if v.is_dir() {
                let t0 = Instant::now();
                if let Ok(mut con) = index::connect(&index::cache_path(v)) {
                    let _ = index::refresh(v, &mut con, false);
                }
                eprintln!("index ready in {:.2} s", t0.elapsed().as_secs_f64());
            }
        }
    } else {
        for (bname, bpath) in &cfg.banks {
            if bpath.is_dir() {
                let t0 = Instant::now();
                if let Ok(mut con) = index::connect(&index::cache_path(bpath)) {
                    let _ = index::refresh(bpath, &mut con, false);
                }
                eprintln!(
                    "index ready for {bname} in {:.2} s",
                    t0.elapsed().as_secs_f64()
                );
            }
        }
    }

    let bind_host = if host_str == "localhost" {
        "127.0.0.1"
    } else {
        host_str.as_str()
    };
    let server = match Server::http((bind_host, port_u16)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to bind {bind_host}:{port_u16}: {e}");
            return 1;
        }
    };
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port_u16);
    let disp_host = if host_str.contains(':') {
        format!("[{host_str}]")
    } else {
        host_str.clone()
    };

    let auth_desc = if cfg.users_file.is_some() {
        if cfg.shared_token.is_some() {
            "personal tokens + shared"
        } else {
            "personal tokens"
        }
    } else if cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty() {
        "bearer"
    } else {
        "none (loopback only)"
    };

    let mut banner = json!({
        "listening": format!("http://{disp_host}:{actual_port}/mcp"),
        "label": if cfg.label.is_empty() { Value::Null } else { Value::String(cfg.label.clone()) },
        "auth": auth_desc,
    });
    if !cfg.banks.is_empty() {
        let mut bmap = serde_json::Map::new();
        for k in cfg.banks.keys() {
            bmap.insert(
                k.clone(),
                Value::String(format!("http://{disp_host}:{actual_port}/mcp/{k}")),
            );
        }
        banner["banks"] = Value::Object(bmap);
    }
    eprintln!("{banner}");

    for mut req in server.incoming_requests() {
        let t_req = Instant::now();
        let method = req.method().clone();
        let raw_url = req.url().to_string();
        let path_part = raw_url
            .split('?')
            .next()
            .unwrap_or("/")
            .trim_end_matches('/');
        let path_norm = if path_part.is_empty() { "/" } else { path_part };

        let remote_ip = req
            .remote_addr()
            .map(|a| a.ip().to_string())
            .unwrap_or_default();

        let find_hdr = |r: &tiny_http::Request, name: &str| -> Option<String> {
            r.headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_string())
        };

        let bearer_tok = find_hdr(&req, "Authorization")
            .and_then(|v| {
                let s = v.trim();
                if s.len() > 7 && s[..7].eq_ignore_ascii_case("bearer ") {
                    Some(s[7..].trim().to_string())
                } else {
                    None
                }
            });

        // 1. /healthz
        if method == Method::Get && path_norm == "/healthz" {
            let up = cfg.metrics.started.elapsed().as_secs();
            if cfg.banks.is_empty() {
                let ok = cfg.default_vault.as_ref().map_or(false, |v| v.is_dir());
                let code = if ok { 200 } else { 503 };
                let _ = req.respond(json_http_resp(
                    code,
                    &json!({
                        "ok": ok,
                        "version": VERSION,
                        "label": if cfg.label.is_empty() { Value::Null } else { Value::String(cfg.label.clone()) },
                        "uptime_s": up
                    }),
                    &[],
                ));
            } else {
                let mut bstat = serde_json::Map::new();
                let mut all_ok = true;
                for (k, p) in &cfg.banks {
                    let ok = p.is_dir();
                    if !ok {
                        all_ok = false;
                    }
                    bstat.insert(k.clone(), Value::Bool(ok));
                }
                let code = if all_ok { 200 } else { 503 };
                let _ = req.respond(json_http_resp(
                    code,
                    &json!({ "ok": all_ok, "version": VERSION, "banks": bstat, "uptime_s": up }),
                    &[],
                ));
            }
            continue;
        }

        // Load dynamic users if configured
        let users_vec: Vec<UserEntry> = cfg
            .users_file
            .as_ref()
            .and_then(|uf| load_users_file(uf).ok())
            .unwrap_or_default();
        let has_any_auth =
            !users_vec.is_empty() || cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty();

        // 2. /metrics
        if method == Method::Get && path_norm == "/metrics" {
            if has_any_auth {
                let tok_ok = bearer_tok.as_deref().map_or(false, |t| {
                    cfg.shared_token.as_deref() == Some(t)
                        || match_user_token(&users_vec, t).is_some()
                        || cfg.bank_tokens.values().any(|bt| bt == t)
                });
                if !tok_ok {
                    let _ = req.respond(json_http_resp(
                        401,
                        &json!({"error": "missing or wrong bearer token"}),
                        &[("WWW-Authenticate", "Bearer")],
                    ));
                    continue;
                }
            }
            let body = cfg.metrics.render_prometheus();
            let mut r = Response::from_string(body).with_status_code(StatusCode(200));
            if let Ok(h) = Header::from_bytes("Content-Type", "text/plain; version=0.0.4") {
                r = r.with_header(h);
            }
            let _ = req.respond(r);
            continue;
        }

        // Method checks for /mcp*
        if method == Method::Delete
            || (method == Method::Get
                && (path_norm == "/mcp" || path_norm.starts_with("/mcp/")))
        {
            let _ = req.respond(json_http_resp(
                405,
                &json!({"error": "method not allowed"}),
                &[("Allow", "POST")],
            ));
            continue;
        }

        if method != Method::Post {
            let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[]));
            continue;
        }

        // Resolve target vault / bank from path
        let (target_vault, bank_name): (Option<&Path>, &str) = if cfg.banks.is_empty() {
            if path_norm != "/mcp" {
                let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[]));
                continue;
            }
            (cfg.default_vault.as_deref(), "")
        } else if let Some(bname) = path_norm.strip_prefix("/mcp/") {
            let Some(bp) = cfg.banks.get(bname) else {
                let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[]));
                continue;
            };
            (Some(bp.as_path()), bname)
        } else {
            let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[]));
            continue;
        };

        // Origin validation
        if let Some(orig) = find_hdr(&req, "Origin") {
            let allowed = cfg.allow_origins.contains(&orig) || {
                let host_part = orig
                    .split("://")
                    .nth(1)
                    .unwrap_or(&orig)
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .split(':')
                    .next()
                    .unwrap_or("");
                matches!(host_part, "127.0.0.1" | "localhost" | "[::1]" | "::1")
            };
            if !allowed {
                let _ = req.respond(json_http_resp(
                    403,
                    &json!({"error": "origin not allowed"}),
                    &[],
                ));
                continue;
            }
        }

        // Bearer authentication
        let mut matched_user: Option<&UserEntry> = None;
        let mut auth_kind = "open";
        let need_auth = !users_vec.is_empty()
            || cfg.shared_token.is_some()
            || (!bank_name.is_empty() && cfg.bank_tokens.contains_key(bank_name));
        if need_auth {
            let Some(ref tok) = bearer_tok else {
                let _ = req.respond(json_http_resp(
                    401,
                    &json!({"error": "missing or wrong bearer token"}),
                    &[("WWW-Authenticate", "Bearer")],
                ));
                continue;
            };
            if let Some(u) = match_user_token(&users_vec, tok) {
                if !bank_name.is_empty() && !user_opens_bank(u, bank_name) {
                    let _ = req.respond(json_http_resp(
                        403,
                        &json!({"error": "this token does not open this bank"}),
                        &[],
                    ));
                    continue;
                }
                matched_user = Some(u);
                auth_kind = "user";
            } else if !bank_name.is_empty()
                && cfg.bank_tokens.get(bank_name).map(String::as_str) == Some(tok.as_str())
            {
                auth_kind = "shared-token";
            } else if cfg.shared_token.as_deref() == Some(tok.as_str()) {
                auth_kind = "shared-token";
            } else {
                let _ = req.respond(json_http_resp(
                    401,
                    &json!({"error": "missing or wrong bearer token"}),
                    &[("WWW-Authenticate", "Bearer")],
                ));
                continue;
            }
        }

        // MCP-Protocol-Version check
        if let Some(pv) = find_hdr(&req, "MCP-Protocol-Version") {
            let pv_trim = pv.trim();
            if !pv_trim.is_empty() && !PROTOCOLS.contains(&pv_trim) {
                let _ = req.respond(json_http_resp(
                    400,
                    &json!({"error": format!("unsupported MCP-Protocol-Version {pv_trim}")}),
                    &[],
                ));
                continue;
            }
        }

        // Content-Length check
        if let Some(cl_str) = find_hdr(&req, "Content-Length") {
            let Ok(cl) = cl_str.trim().parse::<usize>() else {
                let _ = req.respond(json_http_resp(
                    413,
                    &json!({"error": "body must be at most 1000000 bytes"}),
                    &[],
                ));
                continue;
            };
            if cl > MAX_HTTP_BODY {
                let _ = req.respond(json_http_resp(
                    413,
                    &json!({"error": "body must be at most 1000000 bytes"}),
                    &[],
                ));
                continue;
            }
        }

        // Content-Type check
        let ctype_ok = find_hdr(&req, "Content-Type")
            .map(|ct| {
                ct.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
            .unwrap_or(false);
        if !ctype_ok {
            let _ = req.respond(json_http_resp(
                415,
                &json!({"error": "Content-Type must be application/json"}),
                &[],
            ));
            continue;
        }

        let mut body_buf = Vec::new();
        if io::Read::take(req.as_reader(), (MAX_HTTP_BODY + 1) as u64)
            .read_to_end(&mut body_buf)
            .is_err()
        {
            let _ = req.respond(json_http_resp(
                400,
                &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}),
                &[],
            ));
            continue;
        }
        if body_buf.len() > MAX_HTTP_BODY {
            let _ = req.respond(json_http_resp(
                413,
                &json!({"error": "body must be at most 1000000 bytes"}),
                &[],
            ));
            continue;
        }

        let Ok(parsed_json) = serde_json::from_slice::<Value>(&body_buf) else {
            let _ = req.respond(json_http_resp(
                400,
                &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}),
                &[],
            ));
            continue;
        };

        let rpc_method;
        let mut tool_called = String::new();
        let mut q_hash = String::new();

        let reply_opt = match parsed_json {
            Value::Object(map) => {
                rpc_method = map
                    .get("method")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                if rpc_method == "tools/call" {
                    if let Some(p) = map.get("params").and_then(|x| x.as_object()) {
                        tool_called = p
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(q) = p
                            .get("arguments")
                            .and_then(|a| {
                                a.get("query")
                                    .and_then(|x| x.as_str())
                                    .filter(|s| !s.trim().is_empty())
                                    .or_else(|| {
                                        a.get("question")
                                            .and_then(|x| x.as_str())
                                            .filter(|s| !s.trim().is_empty())
                                    })
                            })
                        {
                            q_hash = sha256_hex(q.as_bytes())[..16].to_string();
                        }
                    }
                }
                handle_rpc_object(
                    &cfg,
                    target_vault,
                    bank_name,
                    matched_user,
                    auth_kind,
                    !users_vec.is_empty(),
                    &map,
                )
            }
            Value::Array(arr) => {
                rpc_method = "batch".to_string();
                let mut replies = Vec::new();
                for item in arr {
                    if let Value::Object(map) = item {
                        if let Some(r) = handle_rpc_object(
                            &cfg,
                            target_vault,
                            bank_name,
                            matched_user,
                            auth_kind,
                            !users_vec.is_empty(),
                            &map,
                        ) {
                            replies.push(r);
                        }
                    }
                }
                if replies.is_empty() {
                    None
                } else {
                    Some(Value::Array(replies))
                }
            }
            _ => {
                let _ = req.respond(json_http_resp(
                    400,
                    &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}),
                    &[],
                ));
                continue;
            }
        };

        let status_code = if let Some(ref rep) = reply_opt {
            let _ = req.respond(json_http_resp(200, rep, &[]));
            200
        } else {
            let _ = req.respond(Response::empty(StatusCode(202)));
            202
        };

        let mut access = json!({
            "at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "remote": remote_ip,
            "method": "POST",
            "path": path_norm,
            "status": status_code,
            "ms": (t_req.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        });
        if !rpc_method.is_empty() {
            access["rpc"] = Value::String(rpc_method);
        }
        if !tool_called.is_empty() {
            access["tool"] = Value::String(tool_called);
        }
        if !q_hash.is_empty() {
            access["q_sha256"] = Value::String(q_hash);
        }
        if let Some(u) = matched_user {
            access["who"] = Value::String(u.name.clone());
        }
        if !bank_name.is_empty() {
            access["bank"] = Value::String(bank_name.to_string());
        }
        eprintln!("{access}");
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_schema_budget_within_1500_all_combinations() {
        for may_write in [false, true] {
            for has_skills in [false, true] {
                let (compact_bytes, full_bytes) = compact_schema_budget_check(may_write, has_skills);
                assert!(
                    compact_bytes <= 1500,
                    "compact schema exceeded 1500 bytes ({compact_bytes}) for write={may_write}, skills={has_skills}"
                );
                assert!(full_bytes > compact_bytes);
            }
        }
    }

    #[test]
    fn lmemory_ask_accepts_question_alias_and_rejects_blank() {
        let cfg = ServerConfig {
            default_vault: None,
            banks: BTreeMap::new(),
            bank_tokens: BTreeMap::new(),
            shared_token: None,
            users_file: None,
            allow_origins: Vec::new(),
            label: String::new(),
            is_http: false,
            allow_write: false,
            compact_receipts: true,
            full_schema: false,
            refresh_every_secs: 2,
            metrics: Metrics::new(),
            ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        };
        let empty_args = serde_json::Map::new();
        let (msg_empty, err_empty, _) =
            call_tool(&cfg, None, "", None, "none", "lmemory_ask", &empty_args);
        assert!(err_empty && msg_empty == "query is required");

        let mut alias_args = serde_json::Map::new();
        alias_args.insert("question".to_string(), Value::String("测试别名查询".to_string()));
        let (msg_alias, err_alias, _) =
            call_tool(&cfg, None, "", None, "none", "lmemory_ask", &alias_args);
        assert!(err_alias && msg_alias.contains("No vault configured"));
    }
}
