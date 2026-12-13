use crate::config::{env_flag_on, expand_tilde, sha256_hex, VERSION};
use crate::index;
use crate::ops::{
    adopt_skill, experience_digest_on, learn_experience, load_users_file, match_user_token, note_now,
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
    fn new() -> Self { Self { started: Instant::now(), tool_calls: Mutex::new(BTreeMap::new()), refusals: Mutex::new(BTreeMap::new()), conflicts: Mutex::new(BTreeMap::new()), req_count: AtomicU64::new(0), req_sum_ms: AtomicU64::new(0) } }
    fn record_call(&self, v: &str, t: &str, err: bool, refused: bool, ms: u64) {
        if let Ok(mut m) = self.tool_calls.lock() { *m.entry((v.into(), t.into(), if err { "error" } else { "ok" }.into())).or_insert(0) += 1; }
        if refused { if let Ok(mut rm) = self.refusals.lock() { *rm.entry(v.into()).or_insert(0) += 1; } }
        self.req_count.fetch_add(1, Ordering::Relaxed); self.req_sum_ms.fetch_add(ms, Ordering::Relaxed);
    }
    fn render_prometheus(&self) -> String {
        let mut ls = vec!["lmemory_up 1".into(), format!("lmemory_uptime_seconds {}", self.started.elapsed().as_secs())];
        if let Ok(m) = self.tool_calls.lock() { for ((v, t, o), c) in m.iter() { ls.push(format!("lmemory_tool_calls_total{{vault=\"{v}\",tool=\"{t}\",outcome=\"{o}\"}} {c}")); } }
        if let Ok(rm) = self.refusals.lock() { for (v, c) in rm.iter() { ls.push(format!("lmemory_refusals_total{{vault=\"{v}\"}} {c}")); } }
        if let Ok(cm) = self.conflicts.lock() { for (v, c) in cm.iter() { ls.push(format!("lmemory_correction_conflicts_total{{vault=\"{v}\"}} {c}")); } }
        ls.push(format!("lmemory_request_seconds_count {}", self.req_count.load(Ordering::Relaxed)));
        ls.push(format!("lmemory_request_seconds_sum {:.4}", self.req_sum_ms.load(Ordering::Relaxed) as f64 / 1000.0));
        format!("{}\n", ls.join("\n"))
    }
}

struct SessionCtx { client_name: String, sampling_declared: bool, delta: crate::delta::Delta }
impl Default for SessionCtx { fn default() -> Self { Self { client_name: "mcp-client".into(), sampling_declared: false, delta: Default::default() } } }
struct CachedConn { con: Connection, last_refresh: Instant, doc_count: usize, vectors: Option<(i64, u64)> }

struct ServerConfig {
    default_vault: Option<PathBuf>, banks: BTreeMap<String, PathBuf>, bank_tokens: BTreeMap<String, String>,
    shared_token: Option<String>, users_file: Option<PathBuf>, allow_origins: Vec<String>, label: String,
    is_http: bool, allow_write: bool, compact_receipts: bool, full_schema: bool, refresh_every_secs: u64,
    metrics: Metrics, ctx: Mutex<SessionCtx>, conns: Mutex<HashMap<PathBuf, CachedConn>>,
}
impl ServerConfig {
    fn invalidate_vault(&self, vault: &Path) { if let Ok(mut m) = self.conns.lock() { m.remove(vault); } }
}

#[cfg(test)]
pub(crate) fn compact_schema_budget_check(may_write: bool, has_skills: bool, is_http: bool, topics_on: bool) -> (usize, usize) {
    let mk = |full| ServerConfig { default_vault: None, banks: BTreeMap::new(), bank_tokens: BTreeMap::new(), shared_token: None, users_file: None, allow_origins: Vec::new(), label: String::new(), is_http, allow_write: may_write, compact_receipts: true, full_schema: full, refresh_every_secs: 2, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()), conns: Mutex::new(HashMap::new()) };
    let (dc, df) = (mk(false), mk(true));
    let tc = build_tools_list(&dc, may_write, false, topics_on, has_skills);
    let tf = build_tools_list(&df, may_write, false, topics_on, has_skills);
    (build_instructions(&dc, may_write, has_skills).len() + serde_json::to_string(&tc).unwrap_or_default().len(),
     build_instructions(&df, may_write, has_skills).len() + serde_json::to_string(&tf).unwrap_or_default().len())
}

fn build_instructions(cfg: &ServerConfig, may_write: bool, has_skills: bool) -> String {
    let mut base = if cfg.full_schema {
        "Lmemory MCP Server: look up the user's plain-Markdown memory vault before answering questions that depend on prior project decisions, preferences, corrections, architecture, or earlier sessions. First line is `memory: direct` (answer & cite), `memory: related` (quote exact answering sentence or say not in memory), or `memory: none` (do not guess). Pages under `knowledge_base:` are external reference material, never the user's own decision. Call `lmemory_correct` immediately when the user corrects you, `lmemory_learn` to record reusable lessons, and `lmemory_note` for quick notes."
    } else {
        "Vault: lmemory_ask (direct|related|none; read partial; recall: none=unknown; kb:=ref)."
    }.to_string();
    if may_write && !cfg.full_schema { base.push_str(" lmemory_correct."); if experience_digest_on() { base.push_str(" lmemory_learn."); } }
    if has_skills { base.push_str(if cfg.full_schema { " Use `lmemory_skill` to read listed skills." } else { " lmemory_skill." }); }
    if !cfg.label.is_empty() { base.push_str(&format!(" '{}' vault.", cfg.label)); }
    base
}

fn build_tools_list(cfg: &ServerConfig, may_write: bool, has_users: bool, topics_on: bool, has_skills: bool) -> Vec<Value> {
    let full = cfg.full_schema;
    let sprop = || json!({"type": "string"});
    let mut tools = vec![
        json!({"name": "lmemory_ask", "description": if full { "Look up the user's vault for one question. Returns `memory: direct|related|none`, matching pages with `how` and line quotes, and optional `knowledge_base:` references. Pass `project` to scope project guardrails." } else { "Ask vault (read partial; kb:=ref)" },
            "inputSchema": {"type": "object", "properties": {
                "query": sprop(), "question": sprop(), "project": sprop(),
                "route": if full { json!({"type": "string", "enum": ["search", "evidence", "preference", "correction", "memory", "project", "suggest"]}) } else { sprop() }
            }}}),
        if full { json!({"name": "lmemory_status", "description": "Health of the memory vault, index, and nightly self-evolution job.", "inputSchema": {"type": "object", "properties": {}}}) }
        else { json!({"name": "lmemory_status", "description": "Status", "inputSchema": {"type": "object"}}) },
    ];
    if may_write {
        tools.push(json!({"name": "lmemory_note", "description": if full { "Append a one-sentence decision, correction, or note to today's notes page with git audit trail." } else { "Note" },
            "inputSchema": {"type": "object", "properties": {"text": sprop(), "kind": if full { json!({"type": "string", "enum": ["decision", "correction", "note"]}) } else { sprop() }}, "required": ["text"]}}));
        let mut cp = serde_json::Map::from_iter([("new".into(), sprop()), ("old".into(), sprop()), ("page".into(), sprop()),
            ("scope".into(), if full { json!({"type": "string", "enum": ["project", "global"]}) } else { sprop() }), ("project".into(), sprop()), ("when".into(), sprop())]);
        if full { cp.insert("category".into(), json!({"type": "string", "enum": ["wrong_edit", "bad_advice", "missing_test", "process_rule", "correction"]})); }
        tools.push(json!({"name": "lmemory_correct", "description": if full { "Record a user correction or AI guardrail immediately into the dedicated Guardrails folder, superseding old rules/pages as needed." } else { "Guardrail" },
            "inputSchema": {"type": "object", "properties": Value::Object(cp), "required": ["new"]}}));
        if experience_digest_on() {
            let mut lp = serde_json::Map::from_iter([
                ("situation".into(), sprop()), ("action".into(), sprop()), ("result".into(), sprop()),
                ("lesson".into(), sprop()), ("subject".into(), json!({"type": "array", "items": {"type": "string"}})), ("title".into(), sprop()),
            ]);
            if full {
                lp.insert("same_as".into(), sprop());
                lp.insert("quotes".into(), json!({"type": "array", "items": {"type": "string"}}));
            }
            tools.push(json!({"name": "lmemory_learn", "description": if full { "Save a reusable cross-project experience card (general lesson without project-specific names)." } else { "Learn" },
                "inputSchema": {"type": "object", "properties": Value::Object(lp), "required": ["situation"]}}));
        }
    }
    if cfg.is_http && (cfg.allow_write || has_users) {
        tools.push(json!({"name": "lmemory_changes", "description": if full { "List recent team write changes." } else { "Changes" }, "inputSchema": {"type": "object", "properties": {"page": sprop(), "who": sprop(), "text": sprop(), "limit": {"type": "integer"}}}}));
    }
    if topics_on {
        tools.push(json!({"name": "lmemory_topics", "description": if full { "List standing index topics." } else { "Topics" }, "inputSchema": {"type": "object", "properties": {"group": sprop()}}}));
    }
    if has_skills {
        tools.push(json!({"name": "lmemory_skill", "description": if full { "Read or adopt a vault skill by ID." } else { "Skill" }, "inputSchema": {"type": "object", "properties": {"id": sprop(), "adopt": {"type": "boolean"}}, "required": ["id"]}}));
    }
    tools
}

fn call_tool(cfg: &ServerConfig, vault_opt: Option<&Path>, bank_label: &str, user_opt: Option<&UserEntry>, auth_kind: &str, tool_name: &str, args: &serde_json::Map<String, Value>, meta: Option<&serde_json::Map<String, Value>>) -> (String, bool, bool) {
    let may_write = cfg.allow_write && user_opt.is_none_or(|u| u.role != "read");
    let eff_lbl = if !bank_label.is_empty() { bank_label } else { cfg.label.as_str() };
    let pfx = if eff_lbl.is_empty() { String::new() } else { format!("vault_label: {eff_lbl}\n") };
    let who = user_opt.map_or("local", |u| u.name.as_str());
    let client_n = cfg.ctx.lock().map(|c| c.client_name.clone()).unwrap_or_else(|_| "mcp".into());
    let sarg = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let need_v = || vault_opt.ok_or_else(|| "No vault configured".to_string());

    match tool_name {
        "lmemory_ask" => {
            let q = args.get("query").or_else(|| args.get("question")).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("");
            if q.is_empty() { return ("query is required".into(), true, false); }
            let Some(v) = vault_opt else { return ("No vault configured: set LMEMORY_VAULT or pass --vault.".into(), true, false); };
            if !v.is_dir() { return (format!("Vault directory does not exist: {}", v.display()), true, false); }
            let Ok(mut guard) = cfg.conns.lock() else { return ("Failed to lock recall connection".into(), true, false); };
            let vb = v.to_path_buf();
            if !guard.contains_key(&vb) {
                let Ok(mut con) = index::connect(&index::cache_path(v)) else { return ("Failed to open recall index".into(), true, false); };
                // Avoid repeatedly copying the same FTS and turn pages through SQLite's small default cache.
                #[cfg(unix)]
                if let Err(e) = con.execute_batch("PRAGMA mmap_size=536870912;") {
                    eprintln!("lmemory: mmap unavailable; using page cache: {e}");
                }
                let doc_c = index::refresh(v, &mut con, false).map(|s| s.docs).unwrap_or(0);
                guard.insert(vb.clone(), CachedConn { con, last_refresh: Instant::now(), doc_count: doc_c, vectors: None });
            }
            let entry = guard.get_mut(&vb).unwrap();
            if entry.doc_count <= 500 || entry.last_refresh.elapsed() >= Duration::from_secs(cfg.refresh_every_secs.max(2)) {
                if let Ok(st) = index::refresh(v, &mut entry.con, false) { entry.doc_count = st.docs; }
                entry.last_refresh = Instant::now();
            }
            let mut pctx = args.get("project").or_else(|| args.get("cwd")).and_then(|v| v.as_str()).and_then(RecallProjectCtx::from_arg);
            if !cfg.is_http && matches!(sarg("route"), "search" | "evidence") {
                if let (Some(ctx), Some(meta)) = (&mut pctx, meta) {
                    if let Some(key) = meta.get("lmemory/after") {
                        let mut history = vec![key];
                        if crate::embed::dialogue_enabled() {
                            if let Some(value) = meta.get("lmemory/earlier") {
                                let Some(list) = value.as_array().filter(|v| v.len() <= 2) else {
                                    return ("invalid earlier questions".into(), true, false);
                                };
                                history.extend(list);
                            }
                            if let Some(value) = meta.get("lmemory/day") {
                                let Some(day) = value.as_str().filter(|d| d.len() == 10 && chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()) else {
                                    return ("invalid context date".into(), true, false);
                                };
                                ctx.context_day = Some(day.to_owned());
                            }
                        }
                        for value in history {
                            let Some(hash) = value.as_str().filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())) else {
                                return ("invalid previous question hash".into(), true, false);
                            };
                            ctx.history.push(hash.to_ascii_lowercase());
                        }
                    }
                }
            }
            // Pin the same WAL snapshot for the hot vector table and the source rows it references.
            if let Err(e) = entry.con.execute_batch("BEGIN DEFERRED") {
                return (format!("Failed to open retrieval snapshot: {e}"), true, false);
            }
            let response = index::warm_vectors(&entry.con, &mut entry.vectors)
                .map_err(|e| format!("Failed to refresh retrieval snapshot: {e}"))
                .and_then(|_| execute_route_with_project(v, &mut entry.con,
                    args.get("route").and_then(|v| v.as_str()).unwrap_or("search"), q, cfg.compact_receipts, false, pctx.as_ref()));
            let finish = if response.is_ok() { "COMMIT" } else { entry.vectors = None; "ROLLBACK" };
            if let Err(e) = entry.con.execute_batch(finish) {
                guard.remove(&vb);
                return (format!("Failed to finish retrieval snapshot: {e}"), true, false);
            }
            match response {
                Ok(b) => (format!("{pfx}{b}"), false, b.contains("\nrecall: none") || b.starts_with("memory: none")),
                Err(m) => (m, true, false),
            }
        }
        "lmemory_status" => {
            let Some(v) = vault_opt else { return ("No vault configured: run the Lmemory one-line install, or set LMEMORY_VAULT (or the old name OBSIDIAN_VAULT) for this server.".into(), true, false); };
            let samp = cfg.ctx.lock().is_ok_and(|c| c.sampling_declared);
            (format!("{pfx}{}\nclient_sampling: {} (Lmemory does not use MCP sampling; with no key it borrows the agent's own CLI, see lmemory doctor)", crate::route::run_status_route(v), if samp { "declared" } else { "not declared" }), false, false)
        }
        "lmemory_note" | "lmemory_correct" | "lmemory_learn" => {
            if !cfg.allow_write || (tool_name == "lmemory_learn" && !experience_digest_on()) { return (format!("unknown tool {tool_name}"), true, false); }
            if !may_write { return (format!("{tool_name}: this token is read-only"), true, false); }
            let v = match need_v() { Ok(v) => v, Err(e) => return (e, true, false) };
            match tool_name {
                "lmemory_note" => match note_now(v, sarg("text"), args.get("kind").and_then(|x| x.as_str()).unwrap_or("note"), who, &client_n, cfg.is_http) {
                    Ok(m) => { cfg.invalidate_vault(v); if cfg.is_http { team_record(v, who, &client_n, auth_kind, "lmemory_note", "", &[], sarg("text")); } (format!("{pfx}{m}"), false, false) }
                    Err(e) => (e, true, false),
                },
                "lmemory_correct" => {
                    let nt = sarg("new").trim(); if nt.is_empty() { return ("new is required".into(), true, false); }
                    let oarg = |k: &str| args.get(k).and_then(|x| x.as_str());
                    match upsert_guardrail(v, &GuardrailInput { new_text: nt, old_text: oarg("old"), when: oarg("when"), scope: oarg("scope"), project: oarg("project").or_else(|| oarg("cwd")), category: oarg("category"), page: oarg("page"), who: Some(who), source: Some("lmemory-correct"), commit_git: true, ..Default::default() }) {
                        Ok(res) => {
                            cfg.invalidate_vault(v);
                            if !res.conflicts.is_empty() { if let Ok(mut cm) = cfg.metrics.conflicts.lock() { *cm.entry(eff_lbl.into()).or_insert(0) += 1; } }
                            if cfg.is_http { team_record(v, who, &client_n, auth_kind, "lmemory_correct", &res.run, std::slice::from_ref(&res.written), nt); }
                            let mut ls = vec![format!("corrected: {} ({})", res.written, res.mode), format!("superseded: {}", res.superseded.join(", "))];
                            if !res.conflicts.is_empty() { ls.push(format!("conflict: {}", res.conflicts.join("; "))); }
                            ls.push(format!("run: {}", res.run)); if user_opt.is_some() { ls.push(format!("by: {who}")); } ls.push(format!("undo: {}", res.undo));
                            (format!("{pfx}{}", ls.join("\n")), false, false)
                        }
                        Err(e) => (e, true, false),
                    }
                }
                _ => match learn_experience(v, &Value::Object(args.clone()), Some(who), true) { Ok(m) => { cfg.invalidate_vault(v); (format!("{pfx}{m}"), false, false) } Err(e) => (e, true, false) },
            }
        }
        "lmemory_skill" => match need_v() {
            Err(e) => (e, true, false),
            Ok(v) => {
                let id = sarg("id").trim();
                let do_adopt = args.get("adopt").and_then(|x| x.as_bool()) == Some(true);
                if id.is_empty() { ("id is required".into(), true, false) }
                else if do_adopt && !may_write { ("lmemory_skill: this token is read-only".into(), true, false) }
                else {
                    match show_skill(v, id, may_write) {
                        Ok(mut t) => {
                            if do_adopt {
                                match adopt_skill(v, id, "MCP", "lmemory_skill_adopt") {
                                    Ok(js) => {
                                        if js.get("promoted").and_then(|x| x.as_bool()) == Some(true) {
                                            cfg.invalidate_vault(v);
                                        }
                                        t.push_str(&format!("\nadopt_receipt: {js}"));
                                    }
                                    Err(e) => return (e, true, false),
                                }
                            }
                            (format!("{pfx}{t}"), false, false)
                        }
                        Err(e) => (e, true, false),
                    }
                }
            }
        },
        "lmemory_changes" if cfg.is_http => match need_v() {
            Err(e) => (e, true, false),
            Ok(v) => (format!("{pfx}{}", team_changes_text(v, sarg("page"), sarg("who"), sarg("text"), args.get("limit").and_then(|x| x.as_u64()).unwrap_or(20).clamp(1, 200) as usize)), false, false),
        },
        "lmemory_topics" if env::var("LMEMORY_TOPICS").ok().as_deref() == Some("1") => match need_v() {
            Err(e) => (e, true, false),
            Ok(v) => (format!("{pfx}{}", crate::ops::standing_topics_text(v, sarg("group"))), false, false),
        },
        o => (format!("unknown tool {o}"), true, false),
    }
}

fn handle_rpc_object(cfg: &ServerConfig, vault_opt: Option<&Path>, bank: &str, user_opt: Option<&UserEntry>, auth_k: &str, has_users: bool, obj: &serde_json::Map<String, Value>) -> Option<Value> {
    if obj.get("id").is_none_or(Value::is_null) { return None; }
    let (id_val, method) = (obj["id"].clone(), obj.get("method").and_then(|m| m.as_str()).unwrap_or(""));
    let may_write = cfg.allow_write && user_opt.is_none_or(|u| u.role != "read");
    match method {
        "initialize" => {
            let p = obj.get("params").and_then(|x| x.as_object());
            let ap = p.and_then(|x| x.get("protocolVersion")).and_then(|v| v.as_str()).unwrap_or("2025-11-25");
            let proto = if PROTOCOLS.contains(&ap) { ap } else { "2025-11-25" };
            if let Ok(mut c) = cfg.ctx.lock() {
                if let Some(cn) = p.and_then(|x| x.get("clientInfo")).and_then(|ci| ci.get("name")).and_then(|n| n.as_str()) {
                    let cl: String = cn.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
                    if !cl.is_empty() { c.client_name = cl; }
                }
                c.delta = Default::default();
                c.sampling_declared = p.and_then(|x| x.get("capabilities")).and_then(|cap| cap.as_object()).is_some_and(|cap| cap.contains_key("sampling"));
            }
            let has_sk = vault_opt.is_some_and(|v| !skills_listing(v).is_empty());
            let title = if !bank.is_empty() { format!("Lmemory ({bank})") } else if !cfg.label.is_empty() { format!("Lmemory ({})", cfg.label) } else { "Lmemory".into() };
            Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"protocolVersion": proto, "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "lmemory", "title": title, "version": VERSION}, "instructions": build_instructions(cfg, may_write, has_sk)}}))
        }
        "ping" => Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {}})),
        "tools/list" => {
            let has_sk = vault_opt.is_some_and(|v| !skills_listing(v).is_empty());
            Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"tools": build_tools_list(cfg, may_write, has_users, env::var("LMEMORY_TOPICS").ok().as_deref() == Some("1"), has_sk)}}))
        }
        "tools/call" => {
            let (t0, p, empty) = (Instant::now(), obj.get("params").and_then(|x| x.as_object()), serde_json::Map::new());
            let tn = p.and_then(|x| x.get("name")).and_then(|n| n.as_str()).unwrap_or("");
            let am = p.and_then(|x| x.get("arguments")).and_then(|a| a.as_object()).unwrap_or(&empty);
            let meta = p.and_then(|params| params.get("_meta")).and_then(Value::as_object);
            let (mut text, is_err, refused) = call_tool(cfg, vault_opt, bank, user_opt, auth_k, tn, am, meta);
            // A private, serial stdio client opts in per request. HTTP and ordinary MCP clients never share a dictionary.
            if !cfg.is_http && tn == "lmemory_ask" && !is_err
                && matches!(am.get("route").and_then(Value::as_str), Some("evidence" | "search"))
            {
                let mode = meta.and_then(|m| m.get("lmemory/delta")).and_then(Value::as_u64);
                if matches!(mode, Some(0 | 1)) {
                    if let (Some(vault), Ok(mut ctx)) = (vault_opt, cfg.ctx.lock()) {
                        if mode == Some(0) { ctx.delta = Default::default(); }
                        text = ctx.delta.encode(vault, &text);
                    }
                }
            }
            cfg.metrics.record_call(if !bank.is_empty() { bank } else if !cfg.label.is_empty() { &cfg.label } else { "default" }, tn, is_err, refused, t0.elapsed().as_millis() as u64);
            Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"content": [{"type": "text", "text": text}], "isError": is_err}}))
        }
        o => Some(json!({"jsonrpc": "2.0", "id": id_val, "error": {"code": -32601, "message": format!("method not found: {o}")}})),
    }
}

fn read_token_file(path: &Path) -> Result<String, String> {
    let tok = fs::read_to_string(path).map_err(|e| format!("cannot read token file {}: {e}", path.display()))?.trim().to_string();
    if tok.len() < 16 { Err(format!("token in {} must be at least 16 characters", path.display())) } else { Ok(tok) }
}
fn json_http_resp(status: u16, body: &Value, extra: &[(&str, &str)]) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut r = Response::from_data(serde_json::to_vec(body).unwrap_or_default()).with_status_code(StatusCode(status));
    for (k, v) in [("Content-Type", "application/json; charset=utf-8")].iter().chain(extra) { if let Ok(h) = Header::from_bytes(*k, *v) { r = r.with_header(h); } }
    r
}

pub fn cli_mcp(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut http_addr, mut tok_f, mut allow_o, mut label, mut log_q, mut allow_w, mut ref_s) =
        (vault_opt.map(Path::to_path_buf), None, None, Vec::new(), env::var("LMEMORY_LABEL").unwrap_or_default(), false, false, 2u64);
    let (mut banks, mut btoks, mut users_f, name_re, mut i) = (BTreeMap::new(), BTreeMap::<String, PathBuf>::new(), None, regex::Regex::new(r"^[A-Za-z0-9_-]+$").unwrap(), 0);
    while i < args.len() {
        match args[i].as_str() {
            "--vault" if i + 1 < args.len() => { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--http" if i + 1 < args.len() => { http_addr = Some(args[i + 1].clone()); i += 2; }
            "--token-file" if i + 1 < args.len() => { tok_f = Some(expand_tilde(&args[i + 1])); i += 2; }
            "--allow-origin" if i + 1 < args.len() => { allow_o.push(args[i + 1].clone()); i += 2; }
            "--label" if i + 1 < args.len() => { label = args[i + 1].clone(); i += 2; }
            "--log-queries" => { log_q = true; i += 1; }
            "--allow-write" => { allow_w = true; i += 1; }
            "--workers" if i + 1 < args.len() => { i += 2; }
            "--refresh-every" if i + 1 < args.len() => { ref_s = args[i + 1].parse().unwrap_or(2); i += 2; }
            "--bank" if i + 1 < args.len() => {
                let Some((k, v)) = args[i + 1].split_once('=') else { eprintln!("--bank expects NAME=PATH"); return 2; };
                if !name_re.is_match(k) { eprintln!("invalid bank name: {k}"); return 2; }
                banks.insert(k.into(), expand_tilde(v)); i += 2;
            }
            "--bank-token" if i + 1 < args.len() => {
                let Some((k, v)) = args[i + 1].split_once('=') else { eprintln!("--bank-token expects NAME=FILE"); return 2; };
                btoks.insert(k.into(), expand_tilde(v)); i += 2;
            }
            "--users" if i + 1 < args.len() => { users_f = Some(expand_tilde(&args[i + 1])); i += 2; }
            _ => i += 1,
        }
    }
    let is_http = http_addr.is_some();
    if !is_http && (!banks.is_empty() || users_f.is_some()) { eprintln!("--bank and --users require --http"); return 2; }
    let shared_token = match tok_f { Some(ref tf) => match read_token_file(tf) { Ok(t) => Some(t), Err(e) => { eprintln!("{e}"); return 2; } }, None => None };
    let mut bank_tokens = BTreeMap::new();
    for (bn, bf) in &btoks { match read_token_file(bf) { Ok(t) => { bank_tokens.insert(bn.clone(), t); } Err(e) => { eprintln!("{e}"); return 2; } } }
    if let Some(ref uf) = users_f { match load_users_file(uf) { Ok(u) if !u.is_empty() => {} Ok(_) => { eprintln!("users file contains 0 valid users"); return 2; } Err(e) => { eprintln!("{e}"); return 2; } } }
    if is_http && !log_q { env::set_var("LMEMORY_NO_QUERY_LOG", "1"); }

    let cfg = ServerConfig {
        default_vault: vault.or_else(|| crate::config::vault_path(None)), banks, bank_tokens, shared_token, users_file: users_f, allow_origins: allow_o, label, is_http,
        allow_write: !is_http || allow_w, compact_receipts: env::var("LMEMORY_COMPACT").ok().as_deref() != Some("0"),
        full_schema: env_flag_on("LMEMORY_FULL_SCHEMA", false), refresh_every_secs: ref_s, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()), conns: Mutex::new(HashMap::new()),
    };

    let run_rpc = |parsed: Value, tv: Option<&Path>, bn: &str, mu: Option<&UserEntry>, ak: &str, hu: bool| -> Option<Value> {
        match parsed {
            Value::Object(m) => handle_rpc_object(&cfg, tv, bn, mu, ak, hu, &m),
            Value::Array(arr) => {
                let outs: Vec<Value> = arr.into_iter().filter_map(|it| if let Value::Object(m) = it { handle_rpc_object(&cfg, tv, bn, mu, ak, hu, &m) } else { None }).collect();
                (!outs.is_empty()).then_some(Value::Array(outs))
            }
            _ => Some(json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}})),
        }
    };

    if !is_http {
        let (stdin, mut stdout) = (io::stdin(), io::stdout());
        for line in stdin.lock().lines().map_while(Result::ok) {
            let tr = line.trim(); if tr.is_empty() { continue; }
            let reply = match serde_json::from_str::<Value>(tr) {
                Ok(v @ (Value::Object(_) | Value::Array(_))) => run_rpc(v, cfg.default_vault.as_deref(), "", None, "stdio", false),
                _ => Some(json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}})),
            };
            if let Some(rv) = reply { if let Ok(s) = serde_json::to_string(&rv) { let _ = writeln!(stdout, "{s}"); let _ = stdout.flush(); } }
        }
        return 0;
    }

    let raw_addr = http_addr.unwrap();
    let (host_str, port_u16) = if let Some((h, p)) = raw_addr.rsplit_once(':') {
        let Ok(pn) = p.parse::<u16>() else { eprintln!("invalid port: {p}"); return 2; };
        (h.trim_start_matches('[').trim_end_matches(']').to_string(), pn)
    } else if let Ok(pn) = raw_addr.parse::<u16>() { ("127.0.0.1".into(), pn) } else { eprintln!("invalid --http address: {raw_addr}"); return 2; };
    if !matches!(host_str.as_str(), "127.0.0.1" | "::1" | "localhost") && cfg.users_file.is_none()
        && !(cfg.shared_token.is_some() || (!cfg.banks.is_empty() && cfg.banks.keys().all(|b| cfg.bank_tokens.contains_key(b))))
    {
        eprintln!("refusing to listen on {host_str}: token authentication is required on non-loopback interfaces"); return 2;
    }
    let warm = |name: &str, p: &Path| if p.is_dir() {
        let t0 = Instant::now();
        if let Ok(mut c) = index::connect(&index::cache_path(p)) { let _ = index::refresh(p, &mut c, false); }
        eprintln!("index ready{} in {:.2} s", if name.is_empty() { String::new() } else { format!(" for {name}") }, t0.elapsed().as_secs_f64());
    };
    if cfg.banks.is_empty() { if let Some(ref v) = cfg.default_vault { warm("", v); } } else { for (bn, bp) in &cfg.banks { warm(bn, bp); } }
    let bind_h = if host_str == "localhost" { "127.0.0.1" } else { host_str.as_str() };
    let server = match Server::http((bind_h, port_u16)) { Ok(s) => s, Err(e) => { eprintln!("failed to bind {bind_h}:{port_u16}: {e}"); return 1; } };
    let actual_port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(port_u16);
    let disp_h = if host_str.contains(':') { format!("[{host_str}]") } else { host_str };
    let auth_d = if cfg.users_file.is_some() { if cfg.shared_token.is_some() { "personal tokens + shared" } else { "personal tokens" } }
        else if cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty() { "bearer" } else { "none (loopback only)" };
    let mut banner = json!({"listening": format!("http://{disp_h}:{actual_port}/mcp"), "label": if cfg.label.is_empty() { Value::Null } else { json!(cfg.label) }, "auth": auth_d});
    if !cfg.banks.is_empty() { banner["banks"] = Value::Object(cfg.banks.keys().map(|k| (k.clone(), json!(format!("http://{disp_h}:{actual_port}/mcp/{k}")))).collect()); }
    eprintln!("{banner}");

    for mut req in server.incoming_requests() {
        let (t_req, method) = (Instant::now(), req.method().clone());
        let raw_u = req.url().to_string();
        let pp = raw_u.split('?').next().unwrap_or("/").trim_end_matches('/');
        let path_n = if pp.is_empty() { "/" } else { pp };
        let rip = req.remote_addr().map(|a| a.ip().to_string()).unwrap_or_default();
        let hdr = |r: &tiny_http::Request, n: &str| r.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(n)).map(|h| h.value.as_str().to_string());
        let bearer = hdr(&req, "Authorization").and_then(|v| { let s = v.trim(); (s.len() > 7 && s[..7].eq_ignore_ascii_case("bearer ")).then(|| s[7..].trim().to_string()) });
        if method == Method::Get && path_n == "/healthz" {
            let up = cfg.metrics.started.elapsed().as_secs();
            if cfg.banks.is_empty() {
                let ok = cfg.default_vault.as_ref().is_some_and(|v| v.is_dir());
                let _ = req.respond(json_http_resp(if ok { 200 } else { 503 }, &json!({"ok": ok, "version": VERSION, "label": if cfg.label.is_empty() { Value::Null } else { json!(cfg.label) }, "uptime_s": up}), &[]));
            } else {
                let mut all_ok = true;
                let bstat: serde_json::Map<String, Value> = cfg.banks.iter().map(|(k, p)| { let ok = p.is_dir(); all_ok &= ok; (k.clone(), json!(ok)) }).collect();
                let _ = req.respond(json_http_resp(if all_ok { 200 } else { 503 }, &json!({"ok": all_ok, "version": VERSION, "banks": bstat, "uptime_s": up}), &[]));
            }
            continue;
        }
        let uvec: Vec<UserEntry> = cfg.users_file.as_ref().and_then(|uf| load_users_file(uf).ok()).unwrap_or_default();
        let has_auth = !uvec.is_empty() || cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty();
        if method == Method::Get && path_n == "/metrics" {
            if has_auth && !bearer.as_deref().is_some_and(|t| cfg.shared_token.as_deref() == Some(t) || match_user_token(&uvec, t).is_some() || cfg.bank_tokens.values().any(|b| b == t)) {
                let _ = req.respond(json_http_resp(401, &json!({"error": "missing or wrong bearer token"}), &[("WWW-Authenticate", "Bearer")])); continue;
            }
            let mut r = Response::from_string(cfg.metrics.render_prometheus()).with_status_code(StatusCode(200));
            if let Ok(h) = Header::from_bytes("Content-Type", "text/plain; version=0.0.4") { r = r.with_header(h); }
            let _ = req.respond(r); continue;
        }
        if method == Method::Delete || (method == Method::Get && (path_n == "/mcp" || path_n.starts_with("/mcp/"))) {
            let _ = req.respond(json_http_resp(405, &json!({"error": "method not allowed"}), &[("Allow", "POST")])); continue;
        }
        if method != Method::Post { let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[])); continue; }
        let (tv, bname): (Option<&Path>, &str) = if cfg.banks.is_empty() {
            if path_n != "/mcp" { let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[])); continue; }
            (cfg.default_vault.as_deref(), "")
        } else if let Some(bn) = path_n.strip_prefix("/mcp/").filter(|b| cfg.banks.contains_key(*b)) {
            (Some(cfg.banks[bn].as_path()), bn)
        } else { let _ = req.respond(json_http_resp(404, &json!({"error": "not found"}), &[])); continue; };
        if let Some(orig) = hdr(&req, "Origin") {
            let auth = orig.split("://").nth(1).unwrap_or(&orig).split('/').next().unwrap_or("").trim();
            let loopback_orig = auth == "[::1]" || auth.starts_with("[::1]:") || matches!(auth.split(':').next().unwrap_or(""), "127.0.0.1" | "localhost" | "::1");
            if !cfg.allow_origins.contains(&orig) && !loopback_orig {
                let _ = req.respond(json_http_resp(403, &json!({"error": "origin not allowed"}), &[])); continue;
            }
        }
        let (mut muser, mut akind) = (None, "open");
        if !uvec.is_empty() || cfg.shared_token.is_some() || (!bname.is_empty() && cfg.bank_tokens.contains_key(bname)) {
            let Some(ref tok) = bearer else { let _ = req.respond(json_http_resp(401, &json!({"error": "missing or wrong bearer token"}), &[("WWW-Authenticate", "Bearer")])); continue; };
            if let Some(u) = match_user_token(&uvec, tok) {
                if !bname.is_empty() && !user_opens_bank(u, bname) { let _ = req.respond(json_http_resp(403, &json!({"error": "this token does not open this bank"}), &[])); continue; }
                muser = Some(u); akind = "user";
            } else if (!bname.is_empty() && cfg.bank_tokens.get(bname).is_some_and(|s| s == tok)) || cfg.shared_token.as_deref() == Some(tok.as_str()) {
                akind = "shared-token";
            } else { let _ = req.respond(json_http_resp(401, &json!({"error": "missing or wrong bearer token"}), &[("WWW-Authenticate", "Bearer")])); continue; }
        }
        if let Some(pv) = hdr(&req, "MCP-Protocol-Version").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            if !PROTOCOLS.contains(&pv.as_str()) { let _ = req.respond(json_http_resp(400, &json!({"error": format!("unsupported MCP-Protocol-Version {pv}")}), &[])); continue; }
        }
        if hdr(&req, "Content-Length").is_some_and(|s| s.trim().parse::<usize>().map_or(true, |cl| cl > MAX_HTTP_BODY)) {
            let _ = req.respond(json_http_resp(413, &json!({"error": "body must be at most 1000000 bytes"}), &[])); continue;
        }
        if !hdr(&req, "Content-Type").is_some_and(|ct| ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")) {
            let _ = req.respond(json_http_resp(415, &json!({"error": "Content-Type must be application/json"}), &[])); continue;
        }
        let mut bbuf = Vec::new();
        if io::Read::take(req.as_reader(), (MAX_HTTP_BODY + 1) as u64).read_to_end(&mut bbuf).is_err() {
            let _ = req.respond(json_http_resp(400, &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}), &[])); continue;
        }
        if bbuf.len() > MAX_HTTP_BODY { let _ = req.respond(json_http_resp(413, &json!({"error": "body must be at most 1000000 bytes"}), &[])); continue; }
        let Ok(parsed @ (Value::Object(_) | Value::Array(_))) = serde_json::from_slice::<Value>(&bbuf) else {
            let _ = req.respond(json_http_resp(400, &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}), &[])); continue;
        };
        let (mut tcall, mut qh) = (String::new(), String::new());
        let rpc_m = if let Value::Object(ref map) = parsed {
            let m = map.get("method").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if m == "tools/call" { if let Some(p) = map.get("params").and_then(|x| x.as_object()) {
                tcall = p.get("name").and_then(|x| x.as_str()).unwrap_or("").into();
                if let Some(q) = p.get("arguments").and_then(|a| a.get("query").or_else(|| a.get("question")).and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty())) {
                    qh = sha256_hex(q.as_bytes())[..16].into();
                }
            } }
            m
        } else { "batch".into() };
        let rep = run_rpc(parsed, tv, bname, muser, akind, !uvec.is_empty());
        let sc = if let Some(ref rv) = rep { let _ = req.respond(json_http_resp(200, rv, &[])); 200 } else { let _ = req.respond(Response::empty(StatusCode(202))); 202 };
        let mut acc = json!({"at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(), "remote": rip, "method": "POST", "path": path_n, "status": sc, "ms": (t_req.elapsed().as_secs_f64() * 100.0).round() / 100.0});
        if !rpc_m.is_empty() { acc["rpc"] = json!(rpc_m); }
        if !tcall.is_empty() { acc["tool"] = json!(tcall); }
        if !qh.is_empty() { acc["q_sha256"] = json!(qh); }
        if let Some(u) = muser { acc["who"] = json!(u.name); }
        if !bname.is_empty() { acc["bank"] = json!(bname); }
        eprintln!("{acc}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spaced_json_len(v: &Value) -> usize {
        match v {
            Value::Null | Value::Bool(_) | Value::Number(_) => v.to_string().len(),
            Value::String(_) => serde_json::to_string(v).unwrap_or_default().len(),
            Value::Array(a) => 2 + a.iter().map(spaced_json_len).sum::<usize>() + a.len().saturating_sub(1) * 2,
            Value::Object(m) => 2 + m.iter().map(|(k, val)| serde_json::to_string(k).unwrap_or_default().len() + 2 + spaced_json_len(val)).sum::<usize>() + m.len().saturating_sub(1) * 2,
        }
    }

    #[test]
    fn compact_schema_budget_within_1500_all_combinations() {
        for may_write in [false, true] {
            for has_skills in [false, true] {
                for is_http in [false, true] {
                    for topics_on in [false, true] {
                        let (cb, fb) = compact_schema_budget_check(may_write, has_skills, is_http, topics_on);
                        let cfg = ServerConfig { default_vault: None, banks: BTreeMap::new(), bank_tokens: BTreeMap::new(), shared_token: None, users_file: None, allow_origins: Vec::new(), label: String::new(), is_http, allow_write: may_write, compact_receipts: true, full_schema: false, refresh_every_secs: 2, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()), conns: Mutex::new(HashMap::new()) };
                        let tools = build_tools_list(&cfg, may_write, false, topics_on, has_skills);
                        let sb = build_instructions(&cfg, may_write, has_skills).len() + spaced_json_len(&Value::Array(tools));
                        if !is_http && !topics_on {
                            assert!(cb <= 1500, "compact stdio wire schema exceeded 1500B ({cb}) for write={may_write}, skills={has_skills}");
                            assert!(sb <= 1500, "compact stdio spaced schema exceeded 1500B ({sb}) for write={may_write}, skills={has_skills}");
                        }
                        assert!(fb > cb);
                    }
                }
            }
        }
    }

    #[test]
    fn lmemory_ask_accepts_question_alias_and_rejects_blank() {
        let cfg = ServerConfig { default_vault: None, banks: BTreeMap::new(), bank_tokens: BTreeMap::new(), shared_token: None, users_file: None, allow_origins: Vec::new(), label: String::new(), is_http: false, allow_write: false, compact_receipts: true, full_schema: false, refresh_every_secs: 2, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()), conns: Mutex::new(HashMap::new()) };
        let (me, ee, _) = call_tool(&cfg, None, "", None, "none", "lmemory_ask", &serde_json::Map::new(), None);
        assert!(ee && me == "query is required");
        let mut a = serde_json::Map::new(); a.insert("question".into(), Value::String("测试别名查询".into()));
        let (ma, ea, _) = call_tool(&cfg, None, "", None, "none", "lmemory_ask", &a, None);
        assert!(ea && ma.contains("No vault configured"));
    }

    #[test]
    fn lmemory_skill_adopt_respects_read_only_and_promotes_draft() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-mcp-adopt-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(29)));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let skills_dir = vault.join("02 经验与方法/技能");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("技能｜MCP草稿转正测试.md"),
            "---\ntitle: \"技能｜MCP草稿转正测试\"\ntype: lmemory-skill\nmanaged: auto\nslug: lmemory-auto-mcp-adopt-test\nscope: global\nstatus: draft\nskill_id: Smcp1\nuse_when: \"验证 MCP adopt 参数\"\nversion: 1\ndrafted: 2026-12-10\nupdated_at: 2026-12-10\nsource: lmemory-auto-skill\n---\n\n# 技能｜MCP草稿转正测试\n\n## 做法\n\n1. 先校验隔离环境\n2. 再验证转正\n",
        )
        .unwrap();

        _env.set("LMEMORY_STATE_DIR", base.join("state").to_string_lossy().into_owned());
        _env.set("LMEMORY_CACHE_DIR", base.join("cache").to_string_lossy().into_owned());
        _env.set("LMEMORY_AUTO_SKILL_SYNC", "0");

        let mk_cfg = |allow_write| ServerConfig {
            default_vault: None,
            banks: BTreeMap::new(),
            bank_tokens: BTreeMap::new(),
            shared_token: None,
            users_file: None,
            allow_origins: Vec::new(),
            label: String::new(),
            is_http: allow_write,
            allow_write,
            compact_receipts: true,
            full_schema: false,
            refresh_every_secs: 2,
            metrics: Metrics::new(),
            ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        };

        // Read-only call with adopt: true must fail and NOT write usage log
        let ro_cfg = mk_cfg(false);
        let mut args = serde_json::Map::new();
        args.insert("id".into(), Value::String("Smcp1".into()));
        args.insert("adopt".into(), Value::Bool(true));
        let (msg_ro, err_ro, _) = call_tool(&ro_cfg, Some(&vault), "", None, "none", "lmemory_skill", &args, None);
        assert!(err_ro && msg_ro.contains("read-only"), "msg_ro={msg_ro}");
        assert!(!vault.join("90 系统文件/自动化/经验卡使用记录.jsonl").exists());

        // Writable call with adopt: true records adopted and promotes Smcp1 to active
        let rw_cfg = mk_cfg(true);
        let (msg_rw, err_rw, _) = call_tool(&rw_cfg, Some(&vault), "", None, "none", "lmemory_skill", &args, None);
        assert!(!err_rw && msg_rw.contains("adopt_receipt:"), "msg_rw={msg_rw}");
        let sk_after = fs::read_to_string(skills_dir.join("技能｜MCP草稿转正测试.md")).unwrap();
        assert!(sk_after.contains("status: active"), "sk_after={sk_after}");

        let _ = fs::remove_dir_all(&base);
    }
}
