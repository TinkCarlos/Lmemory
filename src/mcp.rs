use crate::config::{env_flag_on, expand_tilde, sha256_hex, VERSION};
use crate::index;
use crate::ops::{
    adopt_skill_revision, experience_digest_on, learn_experience, load_users_file, match_user_token, note_now,
    skill_receipt, skills_listing, team_changes_text, team_record, record_user_rule,
    user_opens_bank, GuardrailInput, UserEntry,
};
use crate::recall::RecallProjectCtx;
use crate::route::route_and_plan;
use chrono::Utc;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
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
    requests: Mutex<BTreeMap<String, (u64,u64)>>,
    builds: Mutex<BTreeMap<String, f64>>,
}
impl Metrics {
    fn new() -> Self { Self { started: Instant::now(), tool_calls: Mutex::new(BTreeMap::new()), refusals: Mutex::new(BTreeMap::new()), conflicts: Mutex::new(BTreeMap::new()), requests: Mutex::new(BTreeMap::new()), builds: Mutex::new(BTreeMap::new()) } }
    fn record_call(&self, v: &str, t: &str, err: bool, refused: bool, ms: u64) {
        if let Ok(mut m) = self.tool_calls.lock() { *m.entry((v.into(), t.into(), if err { "error" } else { "ok" }.into())).or_insert(0) += 1; }
        if refused { if let Ok(mut rm) = self.refusals.lock() { *rm.entry(v.into()).or_insert(0) += 1; } }
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        let row = requests.entry(v.to_string()).or_default();
        row.0 += 1;
        row.1 += ms;
    }
    fn render_prometheus(&self, banks:bool) -> String {
        let mut ls = vec!["lmemory_up 1".into(), format!("lmemory_uptime_seconds {}", self.started.elapsed().as_secs())];
        if let Ok(m) = self.tool_calls.lock() { for ((v, t, o), c) in m.iter() { ls.push(format!("lmemory_tool_calls_total{{vault=\"{v}\",tool=\"{t}\",outcome=\"{o}\"}} {c}")); } }
        if let Ok(rm) = self.refusals.lock() { for (v, c) in rm.iter() { ls.push(format!("lmemory_refusals_total{{vault=\"{v}\"}} {c}")); } }
        if let Ok(cm) = self.conflicts.lock() { for (v, c) in cm.iter() { ls.push(format!("lmemory_correction_conflicts_total{{vault=\"{v}\"}} {c}")); } }
        for (name, seconds) in &*self.builds.lock().unwrap_or_else(|e|e.into_inner()) {
            ls.push(format!("lmemory_index_build_seconds{{vault=\"{name}\"}} {seconds:.6}"));
        }
        for (name,(count,sum)) in &*self.requests.lock().unwrap_or_else(|e|e.into_inner()) {
            let label = if banks { format!("{{vault=\"{name}\"}}") } else { String::new() };
            ls.push(format!("lmemory_request_seconds_count{label} {count}"));
            ls.push(format!("lmemory_request_seconds_sum{label} {:.4}", *sum as f64 / 1000.0));
        }
        format!("{}\n", ls.join("\n"))
    }
}

// Only an ordered local LD1 stream can attest continuity. No worker-wide last query.
#[derive(Default)]
struct Topic {
    vault: PathBuf,
    root: String,
    turns: Vec<(String, Vec<String>)>,
    evidence: bool,
    vector: Option<Vec<f32>>,
    expansion_prior: Option<crate::recall::project::Prior>,
}

struct SessionCtx { client_name: String, sampling_declared: bool, delta: crate::delta::Delta, topic: Topic }
impl Default for SessionCtx { fn default() -> Self { Self { client_name: "mcp-client".into(), sampling_declared: false, delta: Default::default(), topic: Topic::default() } } }
struct CachedConn { con: Connection, last_refresh: Instant, doc_count: usize, vectors: Option<(i64, u64)>, needs_refresh: bool }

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

fn advertises_reflection(cfg:&ServerConfig, may_write:bool)->bool {
    may_write && !cfg.is_http && crate::ops::skills_on() && !crate::import::capture_disabled_by_env()
}

fn compact_rule_help() -> &'static str {
    if experience_digest_on() { "Rule; when=prompt, lesson=generic" } else { "Rule; when=prompt" }
}

fn chinese_catalog(cfg: &ServerConfig) -> bool {
    !cfg.is_http && cfg.default_vault.as_deref().is_some_and(|v| crate::zones::lang(v) == "zh")
}

fn build_instructions(cfg: &ServerConfig, may_write: bool, has_skills: bool) -> String {
    let mut base = if cfg.full_schema {
        "Lmemory MCP Server: look up the user's plain-Markdown memory vault before answering questions that depend on prior project decisions, preferences, corrections, architecture, or earlier sessions. First line is `memory: direct` (answer & cite), `memory: related` (quote exact answering sentence or say not in memory), or `memory: none` (do not guess). Pages under `knowledge_base:` are external reference material, never the user's own decision."
    } else if cfg.is_http {
        "Past? Call lmemory_ask(query,project) direct|related|none kb=ref"
    } else if advertises_reflection(cfg, may_write) {
        "lmemory_ask(query,project) direct|related|none kb=ref"
    } else if chinese_catalog(cfg) {
        "项目先调lmemory_ask。状态direct|related|none kb=ref"
    } else {
        "Project? Use lmemory_ask(query,project) direct|related|none kb=ref"
    }.to_string();
    if may_write && !cfg.full_schema {
        if advertises_reflection(cfg, may_write) {
            base.push_str(" lmemory_correct when=prompt lesson/learn=generic");
        } else if !cfg.is_http {
            base.push_str(" lmemory_correct: ");
            base.push_str(compact_rule_help());
        } else { base.push_str(" Rules: lmemory_correct."); }
    }
    if may_write && cfg.full_schema {
        base.push_str(" Immediately record explicit lasting requirements with lmemory_correct: scope=project (project, when, new) for project rules or scope=global (when, new) for cross-project rules. Check readback. Use lmemory_note for notes.");
        if experience_digest_on() {
            base.push_str(" For project rules, include an independent de-identified suggestion in lesson. Use lmemory_learn only for general lessons.");
        }
    }
    if has_skills && cfg.full_schema { base.push_str(" Use `lmemory_skill` to read listed skills."); }
    if !cfg.label.is_empty() { base.push_str(&format!(" '{}' vault.", cfg.label)); }
    base
}

fn build_tools_list(cfg: &ServerConfig, may_write: bool, has_users: bool, topics_on: bool, has_skills: bool) -> Vec<Value> {
    let full = cfg.full_schema;
    let sprop = || json!({"type": "string"});
    let reflect = advertises_reflection(cfg, may_write);
    let mut ask_props = serde_json::Map::from_iter([
        ("query".into(), sprop()),
        ("project".into(), sprop()),
        (
            "route".into(),
            if full {
                if cfg.is_http {
                    json!({"type": "string", "enum": ["search", "evidence", "preference", "correction", "memory", "project", "suggest"]})
                } else {
                    json!({"type": "string", "enum": ["search", "evidence", "preference", "correction", "memory", "project", "suggest", "raw"]})
                }
            } else {
                sprop()
            },
        ),
    ]);
    if full { ask_props.insert("question".into(), sprop()); }
    let mut tools = vec![
        json!({"name": "lmemory_ask", "description": if full {
                if cfg.is_http {
                    "Look up the user's vault for one question. Returns `memory: direct|related|none`, matching pages with `how` and line quotes, and optional `knowledge_base:` references. Pass `project` to scope project guardrails."
                } else {
                    "Look up the user's vault for one question. Returns `memory: direct|related|none`, matching pages with `how` and line quotes, and optional `knowledge_base:` references. Pass `project` to scope project guardrails, or route=\"raw\" for original local chat transcripts."
                }
            } else if cfg.is_http { "query and project path" }
            else if reflect { if chinese_catalog(cfg) { "先查 route=search(raw=chats) project=/abs/path" } else { "route=search(raw=chats) project=/abs/path" } }
            else if chinese_catalog(cfg) { "先查 route=search(raw=chats) project绝对路径 query原话" } else { "route=search(raw=chats) project=full path query=user words" },
            "inputSchema": {"type": "object", "properties": Value::Object(ask_props)}}),
        if full { json!({"name": "lmemory_status", "description": "Health of the memory vault, index, and nightly self-evolution job.", "inputSchema": {"type": "object", "properties": {}}}) }
        else { json!({"name": "lmemory_status", "description": "Status", "inputSchema": {"type": "object"}}) },
    ];
    if may_write {
        if advertises_reflection(cfg, may_write) {
            if !full {
                tools.push(json!({"name":"lmemory_reflect","description":"Workflow","inputSchema":{"type":"object","properties":{"workflow":{"type":"object"}},"required":["workflow"]}}));
            } else {
            tools.push(json!({"name":"lmemory_reflect","description":"Verified project procedure. Use hook session. Quote exact short result in final answer for local verification. No secrets. Report failed reuse by name.",
                "inputSchema":{"type":"object","additionalProperties":false,"properties":{
                    "project":sprop(),"session":sprop(),"name":sprop(),"trigger":sprop(),
                    "steps":{"type":"array","items":sprop(),"minItems":2,"maxItems":12},
                    "pitfalls":{"type":"array","items":sprop(),"maxItems":8},
                    "verification":sprop(),"result":sprop(),"outcome":{"type":"string","enum":["verified","failed"]}},
                    "required":["project","session","name","trigger","steps","verification","result","outcome"]}}));
            }
        }
        tools.push(json!({"name": "lmemory_note", "description": if full { "Append a one-sentence decision, correction, or note to today's notes page with git audit trail." } else { "Note" },
            "inputSchema": {"type": "object", "properties": {"text": sprop(), "kind": if full { json!({"type": "string", "enum": ["decision", "correction", "note"]}) } else { sprop() }}, "required": ["text"]}}));
        let mut cp = serde_json::Map::from_iter([("new".into(), sprop()), ("old".into(), sprop()), ("page".into(), sprop()),
            ("scope".into(), if full { json!({"type": "string", "enum": ["project", "global"]}) } else { sprop() }), ("project".into(), sprop()), ("when".into(), sprop())]);
        if experience_digest_on() { cp.insert("lesson".into(), sprop()); }
        if full {
            cp.insert("category".into(), json!({"type": "string", "enum": ["wrong_edit", "bad_advice", "missing_test", "process_rule", "correction"]}));
            cp.insert("standing".into(), json!({"type": "boolean"}));
        }
        tools.push(json!({"name": "lmemory_correct", "description": if full { "Record a user correction or AI guardrail immediately into the dedicated Guardrails folder, superseding old rules/pages as needed. Omit when or set standing=true for recurring project/delivery/workflow rules; set narrow when only for specific sub-scenarios." } else { compact_rule_help() },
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
            tools.push(json!({"name": "lmemory_learn", "description": if full { "Save a reusable cross-project experience card (general lesson without project-specific names)." } else { "General only" },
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
        tools.push(json!({"name": "lmemory_skill", "description": if full { "Read or adopt a skill by ID. Pass absolute cwd for project skills." } else { "Skill" }, "inputSchema": {"type": "object", "properties": {"id": sprop(), "cwd": sprop(), "adopt": {"type": "boolean"}}, "required": ["id"]}}));
    }
    // In the compact local catalog the tool names and shared instructions
    // already describe these operations. Leave the full and HTTP catalogs intact.
    if !full && !cfg.is_http {
        for tool in &mut tools {
            let name = tool["name"].as_str();
            if matches!(name, Some("lmemory_correct" | "lmemory_skill" | "lmemory_status"))
                || (reflect && matches!(name, Some("lmemory_learn" | "lmemory_reflect" | "lmemory_note"))) {
                if let Some(object) = tool.as_object_mut() { object.remove("description"); }
            }
        }
    }
    tools
}

#[cfg(test)]
fn call_tool(cfg: &ServerConfig, vault_opt: Option<&Path>, bank_label: &str, user_opt: Option<&UserEntry>, auth_kind: &str, tool_name: &str, args: &serde_json::Map<String, Value>, meta: Option<&serde_json::Map<String, Value>>) -> (String, bool, bool) {
    call_with_trace(cfg, vault_opt, RequestIdentity { bank_label, user_opt, auth_kind }, tool_name, args, meta, &mut Value::Null)
}

struct RequestIdentity<'a> {
    bank_label: &'a str,
    user_opt: Option<&'a UserEntry>,
    auth_kind: &'a str,
}

fn call_with_trace(cfg: &ServerConfig, vault_opt: Option<&Path>, identity: RequestIdentity<'_>,
    tool_name: &str, args: &serde_json::Map<String, Value>, meta: Option<&serde_json::Map<String, Value>>,
    trace: &mut Value) -> (String, bool, bool) {
    let RequestIdentity { bank_label, user_opt, auth_kind } = identity;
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
            let project = args.get("project").or_else(|| args.get("cwd")).and_then(Value::as_str).unwrap_or("");
            let route = args.get("route").and_then(Value::as_str).unwrap_or("search");
            if route == "raw" {
                if cfg.is_http {
                    return ("route=raw is disabled on HTTP/team server (local transcripts are never exposed remotely)".into(), true, false);
                }
                let all_projects = crate::route::is_all_projects_arg(project);
                let pctx = if all_projects { None } else { RecallProjectCtx::from_arg(project) };
                return match crate::route::execute_raw_route(v, q, pctx.as_ref(), all_projects, false) {
                    Ok(text) => (format!("{pfx}{text}"), false, text.starts_with("memory: none")),
                    Err(e) => (e, true, false),
                };
            }
            let Ok(mut guard) = cfg.conns.lock() else { return ("Failed to lock recall connection".into(), true, false); };
            let vb = v.to_path_buf();
            if !guard.contains_key(&vb) {
                let Ok(mut con) = index::connect(&index::cache_path(v)) else { return ("Failed to open recall index".into(), true, false); };
                // Reserve virtual address space for large local FTS indexes, not a resident page cache.
                #[cfg(unix)]
                if let Err(e) = con.pragma_update(None,"mmap_size",if cfg!(target_pointer_width="64") { 2147483648i64 } else { 536870912 }) {
                    eprintln!("lmemory: mmap unavailable; using page cache: {e}");
                }
                let doc_c = match index::refresh(v, &mut con, false) {
                    Ok(stats) => stats.docs,
                    Err(e) => return (format!("Failed to refresh recall index: {e}"), true, false),
                };
                guard.insert(vb.clone(), CachedConn { con, last_refresh: Instant::now(), doc_count: doc_c, vectors: None, needs_refresh: false });
            }
            let entry = guard.get_mut(&vb).unwrap();
            if entry.needs_refresh || entry.doc_count <= 500 || entry.last_refresh.elapsed() >= Duration::from_secs(cfg.refresh_every_secs.max(2)) {
                match index::refresh(v, &mut entry.con, false) {
                    Ok(st) => { entry.doc_count = st.docs; entry.needs_refresh = false; }
                    Err(e) => { guard.remove(&vb); return (format!("Failed to refresh recall index: {e}"), true, false); }
                }
                entry.last_refresh = Instant::now();
            }
            let client_root=meta.and_then(|m|m.get("lmemory/nativeRoot")).and_then(Value::as_str);
            let mut pctx = if cfg.is_http { RecallProjectCtx::from_arg(project) }
                else if !may_write { RecallProjectCtx::local(project) }
                else { crate::import::live::history::context(v,route,project,client_root) };
            let assist = !cfg.is_http && cfg.compact_receipts
                && matches!(route,"project"|"correction"|"search") && !project.is_empty()
                && pctx.as_ref().is_some_and(|ctx| crate::assist::enabled_for(v,&ctx.project_root))
                && !crate::recall::private_query(q,pctx.as_ref()) && !crate::config::strict_mode(v)
                && crate::capture::focused_start(&env::var("LMEMORY_INJECT").unwrap_or_default());
            let ordered = !cfg.is_http && !env_flag_on("LMEMORY_SHARED_WORKER",false)
                && matches!(route,"search"|"evidence") && !project.is_empty()
                && matches!(meta.and_then(|m|m.get("lmemory/delta")).and_then(Value::as_u64),Some(0|1))
                && q.chars().count()<=512 && !crate::config::strict_mode(v)
                && !crate::recall::private_query(q,pctx.as_ref()) && !crate::redact::contains_raw_secret(q);
            if !cfg.is_http && (matches!(route, "search" | "evidence") || assist) {
                if let (Some(ctx), Some(meta)) = (&mut pctx, meta) {
                    if let Some(key) = meta.get("lmemory/after") {
                        let mut history = vec![key];
                        if env_flag_on("LMEMORY_DIALOGUE", false) || assist || ordered {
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
            let mut next_topic = Topic::default();
            if !cfg.is_http && !env_flag_on("LMEMORY_SHARED_WORKER",false) {
                let Ok(mut session)=cfg.ctx.lock() else {return ("Session unavailable".into(),true,false)};
                let last=std::mem::take(&mut session.topic);
                if let Some(ctx)=pctx.as_mut().filter(|c|ordered && !c.project_root.is_empty() && c.context_day.is_none()) {
                    let key = crate::config::sha256_hex(q.as_bytes());
                    let words = crate::recall::project::terms(q);
                    if last.vault == v && last.root == ctx.project_root
                        && meta.and_then(|m|m.get("lmemory/delta")).and_then(Value::as_u64) == Some(1) {
                        // An evidence expansion replays the same prefix, not a new turn.
                        let expand = last.evidence && route == "search"
                            && last.turns.first().is_some_and(|t| t.0 == key);
                        // Validate the immediately preceding user request independently of topic sharing.
                        let digest = ctx.history.first().map(String::as_str)
                            .or_else(|| meta?.get("lmemory/adjacent")?.as_str());
                        if let Some(hash) = digest {
                            ctx.adjacent = if expand {
                                last.expansion_prior.filter(|p| p.digest == hash)
                            } else if last.turns.first().is_some_and(|t| t.0 == hash) {
                                Some(crate::recall::project::Prior { digest: hash.to_owned(), vector: last.vector })
                            } else { None };
                            if route == "evidence" {
                                next_topic.expansion_prior = ctx.adjacent.clone();
                            }
                        }
                        for (hash, pair) in ctx.history.iter().zip(last.turns.into_iter().skip(usize::from(expand))) {
                            if hash != &pair.0 { break; }
                            ctx.topic.extend_from_slice(&pair.1);
                            next_topic.turns.push(pair);
                        }
                        if !crate::recall::project::continues(&words, &ctx.topic) {
                            ctx.topic.clear();
                            next_topic.turns.clear();
                        }
                    }
                    next_topic.root = ctx.project_root.clone();
                    next_topic.vault = vb.clone();
                    next_topic.evidence = route == "evidence";
                    next_topic.turns.insert(0, (key, words));
                    // Expansion may still need all three preceding user turns.
                    next_topic.turns.truncate(3 + usize::from(next_topic.evidence));
                }
            }
            // Pin the same WAL snapshot for the hot vector table and the source rows it references.
            if let Err(e) = entry.con.execute_batch("BEGIN DEFERRED") {
                return (format!("Failed to open retrieval snapshot: {e}"), true, false);
            }
            let mut plan=crate::import::live::history::Plan::default();
            let response = index::warm_vectors(&entry.con, &mut entry.vectors)
                .map_err(|e| format!("Failed to refresh retrieval snapshot: {e}"))
                .and_then(|_| route_and_plan(v, &mut entry.con,
                    args.get("route").and_then(|v| v.as_str()).unwrap_or("search"), q, cfg.compact_receipts, false, pctx.as_ref(), &mut plan));
            let finish = if response.is_ok() { "COMMIT" } else { entry.vectors = None; "ROLLBACK" };
            if let Err(e) = entry.con.execute_batch(finish) {
                guard.remove(&vb);
                return (format!("Failed to finish retrieval snapshot: {e}"), true, false);
            }
            match response {
                Ok((mut b, stale_hit)) => {
                    if stale_hit { entry.needs_refresh = true; }
                    let task = assist && crate::assist::task_query(q)
                        && !b.contains("recall_conflict:") && (b.starts_with("memory: related") || b.starts_with("memory: none"));
                    if !task && !cfg.is_http && cfg.compact_receipts && matches!(sarg("route"), "correction" | "project")
                        && crate::capture::focused_start(&env::var("LMEMORY_INJECT").unwrap_or_default())
                        && !crate::config::strict_mode(v) && !b.contains("recall_conflict:") && (b.starts_with("memory: related") || b.starts_with("memory: none"))
                    {
                        let root = pctx.as_ref().map_or("", |c| c.project_root.as_str());
                        b.push_str(&crate::ops::task_hints(&entry.con, v, root, q));
                    }
                    drop(guard);
                    if !cfg.is_http {
                        crate::route::apply_raw_fallback(v, pctx.as_ref(), q, &plan, false, &mut b);
                    }
                    if task {
                        let extra=crate::assist::preview(v,pctx.as_ref(),q,&b);
                        if meta.is_some_and(|m| m.get("lmemory/assistTrace")==Some(&Value::Bool(true))) && !crate::config::no_query_log() {
                            // Opt-in metadata describes delivery to the host, never user approval.
                            *trace=json!({"task_id":extra.info["task_id"],"version":extra.info["policy_version"],
                                "reason":extra.info["reason"],"delivered":!extra.text.is_empty(),
                                "output_sha256":crate::config::sha256_hex(extra.text.as_bytes())});
                        }
                        if !extra.text.is_empty() {
                            // Put the handoff before historical hits without
                            // promoting it to evidence or changing their ranks.
                            let at = if extra.info["selected"][0]["reason"] == "runtime_verification" {
                                b.find("\nrecall:\n").unwrap_or(b.len())
                            } else { b.len() };
                            b.insert_str(at, &extra.text);
                        } else if matches!(route,"correction"|"project") &&
                            matches!(extra.info["reason"].as_str(),Some("unavailable_state"|"unavailable_project"|"restricted")) {
                            // A missing optional projection must not break legacy suggestions.
                            let Ok(conns)=cfg.conns.lock() else {return ("Failed to lock recall connection".into(),true,false)};
                            if let Some(e)=conns.get(&vb){
                                let root=pctx.as_ref().map_or("",|c|c.project_root.as_str());
                                b.push_str(&crate::ops::task_hints(&e.con,v,root,q));
                            }
                        }
                    }
                    if !cfg.is_http && may_write {
                        crate::import::live::history::finish_backfill(v, pctx.as_ref(), q, &plan, client_root, &mut b);
                    }
                    if !plan.current(v){return ("source or access changed during lookup".into(),true,false);}
                    if ordered && !b.starts_with("memory: none") && !b.contains("recall_conflict:") {
                        if !next_topic.turns.is_empty() && crate::recall::project::allow_fuzzy_prior(q) {
                            next_topic.vector = crate::embed::cached_local_question(q);
                        }
                        let Ok(mut session)=cfg.ctx.lock() else {return ("Session unavailable".into(),true,false)};
                        session.topic=next_topic;
                    }
                    let hint = if !may_write || !crate::extract::rule_signal(q) { "" }
                        else if experience_digest_on() {
                            "\nIf this is a lasting user requirement (not a quote or one-off), use lmemory_correct now: scope=\"project\" (project, new, when=short user request, lesson=portable advice) for project rules, or scope=\"global\" (new, when) for cross-project rules. Check readback."
                        } else {
                            "\nFor a lasting requirement use lmemory_correct now: scope=\"project\" (project, new, when=short user request) for project rules, or scope=\"global\" (new, when) for cross-project rules. Check readback."
                        };
                    (format!("{pfx}{b}{hint}"), false, b.contains("\nrecall: none") || b.starts_with("memory: none"))
                },
                Err(m) => (m, true, false),
            }
        }
        "lmemory_status" => {
            let Some(v) = vault_opt else { return ("No vault configured: run the Lmemory one-line install, or set LMEMORY_VAULT (or the old name OBSIDIAN_VAULT) for this server.".into(), true, false); };
            let samp = cfg.ctx.lock().is_ok_and(|c| c.sampling_declared);
            (format!("{pfx}{}\nclient_sampling: {} (Lmemory does not use MCP sampling; with no key it borrows the agent's own CLI, see lmemory doctor)", crate::route::run_status_route(v), if samp { "declared" } else { "not declared" }), false, false)
        }
        "lmemory_reflect" if may_write && !cfg.is_http => {
            let Some(v)=vault_opt else {return ("vault required".into(),true,false)};
            let fields=match args.get("workflow") {
                Some(Value::Object(obj)) if args.len()==1=>obj,
                None=>args,
                _=>return ("expected workflow object".into(),true,false),
            };
            let result=crate::ops::reflect::submit(v,fields);
            cfg.invalidate_vault(v);
            match result {Ok(msg)=>(msg,false,false),Err(e)=>(e,true,false)}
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
                    if args.contains_key("lesson") && oarg("lesson").is_none() { return ("lesson must be text".into(), true, false); }
                    if args.contains_key("standing") && args["standing"].as_bool().is_none() { return ("standing must be boolean".into(), true, false); }
                    let standing = args.get("standing").and_then(|x| x.as_bool()).unwrap_or(false);
                    match record_user_rule(v, GuardrailInput { new_text: nt, old_text: oarg("old"), when: oarg("when"), scope: oarg("scope"), project: oarg("project").or_else(|| oarg("cwd")), category: oarg("category"), page: oarg("page"), who: Some(who), source: Some("lmemory-correct"), commit_git: true, standing, ..Default::default() }, oarg("lesson")) {
                        Ok((res, check, card, host_sync)) => {
                            cfg.invalidate_vault(v);
                            if !res.conflicts.is_empty() { if let Ok(mut cm) = cfg.metrics.conflicts.lock() { *cm.entry(eff_lbl.into()).or_insert(0) += 1; } }
                            if cfg.is_http { team_record(v, who, &client_n, auth_kind, "lmemory_correct", &res.run, std::slice::from_ref(&res.written), nt); }
                            let mut ls = vec![format!("corrected: {} ({})", res.written, res.mode), format!("superseded: {}", res.superseded.join(", "))];
                            if !res.conflicts.is_empty() { ls.push(format!("conflict: {}", res.conflicts.join("; "))); }
                            ls.push(format!("readback: {check}"));
                            ls.push(format!("experience: {card}"));
                            if let Some(sync_state) = host_sync { ls.push(format!("host_sync: {sync_state}")); }
                            ls.push(format!("run: {}", res.run)); if user_opt.is_some() { ls.push(format!("by: {who}")); } ls.push(format!("undo: {}", res.undo));
                            (format!("{pfx}{}", ls.join("\n")), false, false)
                        }
                        Err(e) => (e, true, false),
                    }
                }
                _ if crate::extract::durable_requirement(sarg("situation")) && sarg("same_as").is_empty() => (
                    "not written: possible user requirement. For a durable rule use lmemory_correct with scope=\"project\" (project, new, when=short prompt, lesson=generic advice) or scope=\"global\" (new, when). Otherwise remove the quoted instruction from situation.".into(), true, false),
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
                    let cwd = sarg("cwd");
                    let root = if Path::new(cwd).is_absolute() {
                        RecallProjectCtx::from_arg(cwd).map(|ctx| ctx.project_root).unwrap_or_default()
                    } else { String::new() };
                    let versioned = !cfg.is_http && crate::assist::enabled_for(v,&root) && !crate::config::strict_mode(v)
                        && crate::capture::consented() && !root.is_empty() && !crate::import::excluded_project(&root);
                    match skill_receipt(v, id, may_write && !crate::config::no_query_log(), Some(&root), versioned) {
                        Ok((mut t, revision)) => {
                            if let Some(rev) = &revision {
                                t.push_str(&format!("\nskill_ref: {}@v{}",rev.id,rev.version));
                            }
                            if do_adopt {
                                let target = revision.as_ref().map_or(id, |r|r.id.as_str());
                                match adopt_skill_revision(v, target, "MCP", "lmemory_skill_adopt", Some(&root), revision.as_ref()) {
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

// Private read-only prompt transport. The worker never sees session IDs or writes
// capture logs. The original hook still enforces opt-out and session de-duplication.
fn prompt_profile(vault: &Path) -> String {
    let mut flags = BTreeMap::new();
    for (k, v) in env::vars_os() {
        let name = k.to_string_lossy();
        if name.starts_with("LMEMORY_") && !matches!(name.as_ref(),
            "LMEMORY_RUST_BIN" | "LMEMORY_SHARED" | "LMEMORY_SHARED_WORKER" | "LMEMORY_SHARED_ENGINE" | "LMEMORY_NO_CAPTURE" | "LMEMORY_NO_QUERY_LOG" |
            "LMEMORY_AUTO_SKILL_SYNC" | "LMEMORY_VAULT" | "LMEMORY_STATE_DIR" | "LMEMORY_CACHE_DIR" |
            "LMEMORY_INJECT" | "LMEMORY_FULL_START" | "LMEMORY_SHARED_SOCKET") {
            flags.insert(k, v);
        }
    }
    sha256_hex(format!("{:?}:{:?}:{flags:?}", crate::config::vault_state_dir(vault), index::cache_path(vault)).as_bytes())
}

#[cfg(unix)]
pub(crate) fn shared_prompt(vault: &Path, text: &str, cwd: &str) -> Option<Vec<crate::capture::RecollectHit>> {
    use std::os::unix::{fs::{FileTypeExt, MetadataExt}, net::UnixStream};
    let home = crate::config::home_dir();
    let socket = match env::var_os("LMEMORY_SHARED_SOCKET") {
        Some(p) => PathBuf::from(p),
        None => {
            if vault.canonicalize().ok()? != home.join(".pi/agent/lmemory").canonicalize().ok()?
                || crate::config::state_dir() != home.join(".local/state/lmemory")
                || crate::config::cache_dir() != home.join(".cache/lmemory") { return None; }
            home.join(".local/share/lmemory-shared/mcp.sock")
        }
    };
    let dir = socket.parent()?.symlink_metadata().ok()?;
    let meta = socket.symlink_metadata().ok()?;
    if !dir.is_dir() || !meta.file_type().is_socket() || dir.uid() != home.metadata().ok()?.uid()
        || dir.uid() != meta.uid() || (dir.mode() | meta.mode()) & 0o077 != 0 { return None; }
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(4))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(300))).ok()?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"lmemory/recollect",
        "params":{"profile":prompt_profile(vault), "text":text, "cwd":cwd}});
    writeln!(stream, "{request}").ok()?;
    let mut line = String::new();
    io::BufReader::new(stream.take(1024 * 1024)).read_line(&mut line).ok()?;
    let mut response: Value = serde_json::from_str(&line).ok()?;
    if response["id"] != 1 { return None; }
    serde_json::from_value(response["result"].take()).ok()
}

#[cfg(not(unix))]
pub(crate) fn shared_prompt(_: &Path, _: &str, _: &str) -> Option<Vec<crate::capture::RecollectHit>> { None }

const MAX_RESOURCE_URI_LEN: usize = 4096;
const MAX_RESOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_RESOURCE_SLICE_BYTES: usize = 32 * 1024;
const MAX_RESOURCE_LINES_SPAN: usize = 200;
const MAX_RESOURCE_OUTLINE_SECTIONS: usize = 500;

pub(crate) fn percent_decode_strict(input: &str) -> Result<String, &'static str> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() { return Err("invalid percent-encoding"); }
            let hi = (bytes[i + 1] as char).to_digit(16).ok_or("invalid percent-encoding")?;
            let lo = (bytes[i + 2] as char).to_digit(16).ok_or("invalid percent-encoding")?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 { return Err("nul byte forbidden"); }
            out.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 { return Err("nul byte forbidden"); }
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid utf-8 in uri")
}

fn parse_query_params(raw_q: &str) -> Result<HashMap<String, String>, &'static str> {
    let mut map = HashMap::new();
    if raw_q.is_empty() { return Ok(map); }
    for pair in raw_q.split('&') {
        if pair.is_empty() { continue; }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let dk = percent_decode_strict(k)?;
        let dv = percent_decode_strict(v)?;
        map.insert(dk, dv);
    }
    Ok(map)
}

pub(crate) fn resolve_safe_vault_md(vault: &Path, rel: &str) -> Result<(PathBuf, String, String), (i64, &'static str)> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err((-32003, "ACCESS_DENIED"));
    }
    let mut parts = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return Err((-32003, "ACCESS_DENIED"));
        }
        parts.push(seg);
    }
    if !parts.last().is_some_and(|f| f.ends_with(".md")) {
        return Err((-32003, "ACCESS_DENIED"));
    }
    let norm_rel = parts.join("/");
    let Ok(canon_vault) = fs::canonicalize(vault) else {
        return Err((-32002, "VAULT_UNAVAILABLE"));
    };
    let mut cur = vault.to_path_buf();
    for seg in &parts {
        cur.push(seg);
        let Ok(smeta) = fs::symlink_metadata(&cur) else {
            return Err((-32002, "RESOURCE_NOT_FOUND"));
        };
        if smeta.file_type().is_symlink() {
            return Err((-32003, "ACCESS_DENIED"));
        }
    }
    let Ok(canon_target) = fs::canonicalize(&cur) else {
        return Err((-32002, "RESOURCE_NOT_FOUND"));
    };
    if !canon_target.starts_with(&canon_vault) {
        return Err((-32003, "ACCESS_DENIED"));
    }
    let canon_rel = crate::zones::canon(vault, &norm_rel);
    let key_page = crate::zones::path(vault, "90 系统文件/自动化/自进化钥匙.md");
    if canon_rel == "90 系统文件/自动化/自进化钥匙.md"
        || fs::canonicalize(&key_page).is_ok_and(|kp| kp == canon_target)
    {
        return Err((-32003, "ACCESS_DENIED"));
    }
    Ok((cur, norm_rel, canon_rel))
}

pub(crate) fn read_regular_md_bounded(path: &Path) -> Result<Vec<u8>, (i64, &'static str)> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut f = opts.open(path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error()==Some(libc::ELOOP){return (-32003,"ACCESS_DENIED");}
        if error.kind()==std::io::ErrorKind::PermissionDenied{return (-32003,"ACCESS_DENIED");}
        (-32002,"RESOURCE_NOT_FOUND")
    })?;
    let md = f.metadata().map_err(|_| (-32002, "RESOURCE_NOT_FOUND"))?;
    if !md.is_file() { return Err((-32003, "ACCESS_DENIED")); }
    if md.len() > MAX_RESOURCE_FILE_BYTES { return Err((-32002, "FILE_TOO_LARGE")); }
    let mut buf = Vec::with_capacity(md.len() as usize);
    io::Read::take(&mut f, MAX_RESOURCE_FILE_BYTES + 1).read_to_end(&mut buf).map_err(|_| (-32002, "READ_FAILED"))?;
    if buf.len() as u64 > MAX_RESOURCE_FILE_BYTES { return Err((-32002, "FILE_TOO_LARGE")); }
    Ok(buf)
}

fn valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn rpc_err(id_val: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message});
    if let Some(d) = data { err["data"] = d; }
    json!({"jsonrpc": "2.0", "id": id_val, "error": err})
}

pub(crate) fn handle_resources_read(id_val: Value, vault_opt: Option<&Path>, uri: &str) -> Value {
    if uri.len() > MAX_RESOURCE_URI_LEN {
        return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "uri too long"})));
    }
    let Some(v) = vault_opt.filter(|p| p.is_dir()) else {
        return rpc_err(id_val, -32002, "VAULT_UNAVAILABLE", None);
    };
    let Some(rest) = uri.strip_prefix("lmemory://vault/") else {
        return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "uri must start with lmemory://vault/"})));
    };
    let (raw_rel, raw_q) = rest.split_once('?').unwrap_or((rest, ""));
    let Ok(rel_decoded) = percent_decode_strict(raw_rel) else {
        return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid uri encoding"})));
    };
    let Ok(qparams) = parse_query_params(raw_q) else {
        return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid query params"})));
    };
    let (abs_path, norm_rel, canon_rel) = match resolve_safe_vault_md(v, &rel_decoded) {
        Ok(x) => x,
        Err((code, msg)) => return rpc_err(id_val, code, msg, None),
    };
    let bytes = match read_regular_md_bounded(&abs_path) {
        Ok(b) => b,
        Err((code, msg)) => return rpc_err(id_val, code, msg, None),
    };
    let Ok(raw_text) = String::from_utf8(bytes.clone()) else {
        return rpc_err(id_val, -32002, "CONTENT_NOT_UTF8", None);
    };
    let source_sha256 = sha256_hex(&bytes);
    let (meta, _) = crate::markdown::split_frontmatter(&raw_text);
    if crate::import::privacy::hidden_page(v,&meta,&raw_text) || crate::redact::redact_enabled() && crate::redact::is_secret_page(&canon_rel, &meta) {
        return rpc_err(id_val, -32003, "ACCESS_DENIED", None);
    }
    let doc_type = meta.get("type").cloned().unwrap_or_default();
    let doc_scope=crate::markdown::page_scope(&canon_rel,&meta);
    if crate::route::project_bound_resource(&canon_rel,&meta) {
        let ok=qparams.get("project").and_then(|p| RecallProjectCtx::from_arg(p)).is_some_and(|ctx| {
            ctx.matches_rule(meta.get("project").map_or("",String::as_str),meta.get("project_root").map_or("",String::as_str))
        });
        if !ok {return rpc_err(id_val,-32003,"PROJECT_SCOPE_MISMATCH",None)}
    }
    let status = meta.get("status").cloned().unwrap_or_default();
    let today = crate::ops::effective_today().to_string();
    let in_force_now = crate::markdown::in_force(&meta, &today);
    let view = qparams.get("view").map(String::as_str).unwrap_or("outline");
    let redact_on = crate::redact::redact_enabled();

    let raw_text=if crate::markdown::restricted_excerpt(&meta){crate::markdown::verified_lines(&meta,&raw_text)}else{raw_text};
    let payload = match view {
        "outline" => {
            let all_secs = crate::markdown::parse_markdown_outline(&raw_text);
            let truncated = all_secs.len() > MAX_RESOURCE_OUTLINE_SECTIONS;
            let sections: Vec<Value> = all_secs.into_iter().take(MAX_RESOURCE_OUTLINE_SECTIONS).map(|(mut s, _, _)| {
                if redact_on { s.title = crate::redact::redact(&s.title); }
                json!(s)
            }).collect();
            json!({
                "rel": norm_rel,
                "source_sha256": source_sha256,
                "total_lines": raw_text.lines().count(),
                "total_bytes": bytes.len(),
                "status": status,
                "doc_type": doc_type,
                "scope": doc_scope,
                "in_force": in_force_now,
                "sections": sections,
                "truncated": truncated,
            })
        }
        "section" => {
            let Some(sec_id) = qparams.get("section_id").map(String::as_str).filter(|s| !s.is_empty()) else {
                return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "section_id is required"})));
            };
            let Some(exp_sha) = qparams.get("expected_sha256").map(String::as_str).filter(|s| valid_sha256_hex(s)) else {
                return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "expected_sha256 must be 64-hex"})));
            };
            if source_sha256 != exp_sha {
                return rpc_err(id_val, -32009, "STALE_OUTLINE", Some(json!({"code": "STALE_OUTLINE", "current_sha256": source_sha256})));
            }
            let secs = crate::markdown::parse_markdown_outline(&raw_text);
            let Some((sec, b_start, b_end)) = secs.into_iter().find(|(s, _, _)| s.section_id == sec_id) else {
                return rpc_err(id_val, -32002, "SECTION_NOT_FOUND", None);
            };
            let offset_chars = match qparams.get("offset_chars") {
                Some(s) if !s.is_empty() => match s.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid offset_chars"}))),
                },
                _ => 0,
            };
            let max_bytes = match qparams.get("max_bytes") {
                Some(s) if !s.is_empty() => match s.parse::<usize>() {
                    Ok(n) => n.clamp(64, MAX_RESOURCE_SLICE_BYTES),
                    Err(_) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid max_bytes"}))),
                },
                _ => 8192,
            };
            let sec_raw = &raw_text[b_start..b_end];
            let sec_src = if redact_on { crate::redact::redact(sec_raw) } else { sec_raw.to_string() };
            let (chunk, next_off, has_more) = match crate::markdown::slice_utf8_lossless(&sec_src, offset_chars, max_bytes) {
                Ok(x) => x,
                Err(r) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": r}))),
            };
            json!({
                "rel": norm_rel,
                "source_sha256": source_sha256,
                "section_id": sec.section_id,
                "line_start": sec.line_start,
                "line_end": sec.line_end,
                "offset_chars": offset_chars,
                "next_offset_chars": next_off,
                "has_more": has_more,
                "text": chunk,
            })
        }
        "lines" => {
            let Some(start_line) = qparams.get("start_line").and_then(|s| s.parse::<usize>().ok()).filter(|&n| n >= 1) else {
                return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "start_line >= 1 is required"})));
            };
            let end_line = match qparams.get("end_line") {
                Some(s) if !s.is_empty() => match s.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid end_line"}))),
                },
                _ => start_line.saturating_add(80),
            };
            if end_line < start_line {
                return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "end_line must be >= start_line"})));
            }
            if let Some(exp_sha) = qparams.get("expected_sha256").map(String::as_str).filter(|s| !s.is_empty()) {
                if !valid_sha256_hex(exp_sha) {
                    return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "expected_sha256 must be 64-hex"})));
                }
                if source_sha256 != exp_sha {
                    return rpc_err(id_val, -32009, "STALE_OUTLINE", Some(json!({"code": "STALE_OUTLINE", "current_sha256": source_sha256})));
                }
            }
            let offset_chars = match qparams.get("offset_chars") {
                Some(s) if !s.is_empty() => match s.parse::<usize>() {
                    Ok(n) => n,
                    Err(_) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "invalid offset_chars"}))),
                },
                _ => 0,
            };
            let all_lines: Vec<&str> = raw_text.lines().collect();
            let total_lines = all_lines.len();
            if total_lines > 0 && start_line > total_lines {
                return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "start_line exceeds total_lines", "total_lines": total_lines})));
            }
            // A long request stops at its original end even when the last page fits one window.
            let bounded = end_line - start_line >= MAX_RESOURCE_LINES_SPAN
                || qparams.get("bounded").is_some_and(|v| v == "1");
            let range_end = end_line.min(total_lines);
            let last_line = if bounded { range_end } else { total_lines };
            let mut text = String::new();
            let mut emitted = 0usize;
            let mut actual_end = if total_lines == 0 { 0 } else { start_line.saturating_sub(1) };
            let mut next_offset_chars: Option<usize> = None;
            for lno in (start_line..=range_end).take(MAX_RESOURCE_LINES_SPAN) {
                let raw_l = all_lines[lno - 1];
                let line_s = if redact_on { crate::redact::redact(raw_l) } else { raw_l.to_string() };
                if emitted == 0 && (offset_chars > 0 || line_s.len() > MAX_RESOURCE_SLICE_BYTES) {
                    let (clipped, next_off, more_in_line) = match crate::markdown::slice_utf8_lossless(&line_s, offset_chars, MAX_RESOURCE_SLICE_BYTES) {
                        Ok(v) => v,
                        Err(e) => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": e}))),
                    };
                    text.push_str(&clipped);
                    actual_end = lno;
                    emitted = 1;
                    if more_in_line {
                        next_offset_chars = Some(next_off);
                        break;
                    }
                    continue;
                }
                let extra = line_s.len() + usize::from(emitted > 0);
                if emitted > 0 && text.len() + extra > MAX_RESOURCE_SLICE_BYTES {
                    break;
                }
                if emitted > 0 { text.push('\n'); }
                text.push_str(&line_s);
                emitted += 1;
                actual_end = lno;
            }
            let mut next_cursor = if let Some(no) = next_offset_chars {
                Some(format!("view=lines&start_line={actual_end}&end_line={end_line}&offset_chars={no}&expected_sha256={source_sha256}"))
            } else if actual_end < last_line {
                let next_start = actual_end + 1;
                let next_end = if bounded {
                    last_line
                } else {
                    (next_start + (end_line - start_line)).min(total_lines)
                };
                Some(format!("view=lines&start_line={next_start}&end_line={next_end}&expected_sha256={source_sha256}"))
            } else {
                None
            };
            if let Some(cursor) = &mut next_cursor {
                if bounded { cursor.push_str("&bounded=1"); }
                if let Some(project) = qparams.get("project") {
                    cursor.push_str("&project=");
                    cursor.push_str(&crate::route::percent_encode_vault_rel(project));
                }
            }
            json!({
                "rel": norm_rel,
                "source_sha256": source_sha256,
                "total_lines": total_lines,
                "line_start": start_line,
                "line_end": actual_end,
                "offset_chars": offset_chars,
                "line_truncated": next_offset_chars.is_some(),
                "next_offset_chars": next_offset_chars,
                "next_cursor": next_cursor,
                "has_more": next_cursor.is_some(),
                "text": text,
            })
        }
        _ => return rpc_err(id_val, -32602, "INVALID_PARAMS", Some(json!({"reason": "view must be outline, section, or lines"}))),
    };

    json!({
        "jsonrpc": "2.0",
        "id": id_val,
        "result": {
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string(&payload).unwrap_or_default(),
            }]
        }
    })
}

fn handle_rpc_object(cfg: &ServerConfig, vault_opt: Option<&Path>, bank: &str, user_opt: Option<&UserEntry>, auth_k: &str, has_users: bool, obj: &serde_json::Map<String, Value>) -> Option<Value> {
    if obj.get("id").is_none_or(Value::is_null) { return None; }
    let (id_val, method) = (obj["id"].clone(), obj.get("method").and_then(|m| m.as_str()).unwrap_or(""));
    let may_write = cfg.allow_write && user_opt.is_none_or(|u| u.role != "read");
    match method {
        "lmemory/recollect" if !cfg.is_http && env_flag_on("LMEMORY_SHARED_WORKER", false) => {
            let params = obj.get("params").unwrap_or(&Value::Null);
            if let (Some(v), Some(text), Some(cwd)) = (vault_opt, params["text"].as_str(), params["cwd"].as_str()) {
                if params["profile"] == prompt_profile(v) {
                    let ctx = RecallProjectCtx::from_arg(cwd);
                    let hits = crate::capture::recollect_hits_with_project(v, text, None, ctx.as_ref());
                    return Some(json!({"jsonrpc":"2.0","id":id_val,"result":hits}));
                }
            }
            Some(json!({"jsonrpc":"2.0","id":id_val,"error":{"code":-32602,"message":"incompatible prompt configuration"}}))
        }
        "initialize" => {
            let p = obj.get("params").and_then(|x| x.as_object());
            let ap = p.and_then(|x| x.get("protocolVersion")).and_then(|v| v.as_str()).unwrap_or("2025-11-25");
            let proto = if PROTOCOLS.contains(&ap) { ap } else { "2025-11-25" };
            if let Ok(mut c) = cfg.ctx.lock() {
                *c = SessionCtx::default();
                if let Some(cn) = p.and_then(|x| x.get("clientInfo")).and_then(|ci| ci.get("name")).and_then(|n| n.as_str()) {
                    let cl: String = cn.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
                    if !cl.is_empty() { c.client_name = cl; }
                }
                c.sampling_declared = p.and_then(|x| x.get("capabilities")).and_then(|cap| cap.as_object()).is_some_and(|cap| cap.contains_key("sampling"));
            }
            let has_sk = cfg.full_schema && vault_opt.is_some_and(|v| !skills_listing(v).is_empty());
            let title = if !bank.is_empty() { format!("Lmemory ({bank})") } else if !cfg.label.is_empty() { format!("Lmemory ({})", cfg.label) } else { "Lmemory".into() };
            Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"protocolVersion": proto,
                "capabilities": {"tools": {"listChanged": false}, "resources": {"subscribe": false, "listChanged": false}},
                "serverInfo": {"name": "lmemory", "title": title, "version": VERSION}, "instructions": build_instructions(cfg, may_write, has_sk)}}))
        }
        "ping" => Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {}})),
        "resources/list" => Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"resources": []}})),
        "resources/templates/list" => Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"resourceTemplates": [
            {"uriTemplate": "lmemory://vault/{rel}?view=outline", "name": "page-outline", "description": "Read Markdown H1-H6 outline and source_sha256", "mimeType": "application/json"},
            {"uriTemplate": "lmemory://vault/{rel}?view=section&section_id={section_id}&expected_sha256={expected_sha256}&offset_chars={offset_chars}&max_bytes={max_bytes}", "name": "page-section", "description": "Read one section with CAS expected_sha256 and lossless UTF-8 paging", "mimeType": "application/json"},
            {"uriTemplate": "lmemory://vault/{rel}?view=lines&start_line={start_line}&end_line={end_line}&expected_sha256={expected_sha256}", "name": "page-lines", "description": "Read up to 200 lines or 32 KiB per page. For longer ranges, replace the URI query with next_cursor while has_more is true.", "mimeType": "application/json"}
        ]}})),
        "resources/read" => {
            let uri = obj.get("params").and_then(|p| p.get("uri")).and_then(Value::as_str).unwrap_or("");
            Some(handle_resources_read(id_val, vault_opt, uri))
        }
        "tools/list" => {
            let has_sk = advertises_reflection(cfg,may_write) || vault_opt.is_some_and(|v| !skills_listing(v).is_empty());
            Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {"tools": build_tools_list(cfg, may_write, has_users, env::var("LMEMORY_TOPICS").ok().as_deref() == Some("1"), has_sk)}}))
        }
        "tools/call" => {
            let (t0, p, empty) = (Instant::now(), obj.get("params").and_then(|x| x.as_object()), serde_json::Map::new());
            let tn = p.and_then(|x| x.get("name")).and_then(|n| n.as_str()).unwrap_or("");
            let am = p.and_then(|x| x.get("arguments")).and_then(|a| a.as_object()).unwrap_or(&empty);
            let meta = p.and_then(|params| params.get("_meta")).and_then(Value::as_object);
            let mut trace=Value::Null;
            let no_log = meta.is_some_and(|m| m.get("lmemory/noLog") == Some(&Value::Bool(true)));
            let no_raw = meta.is_some_and(|m| m.get("lmemory/rawHistory") == Some(&Value::Bool(false)));
            let mut call = || call_with_trace(cfg, vault_opt, RequestIdentity { bank_label: bank, user_opt, auth_kind: auth_k },
                tn, am, meta, &mut trace);
            let (mut text, is_err, refused) = match (no_log, no_raw) {
                (true, true) => crate::config::without_query_log(|| crate::config::without_raw_history(call)),
                (true, false) => crate::config::without_query_log(call),
                (false, true) => crate::config::without_raw_history(call),
                (false, false) => call(),
            };
            // A private, serial stdio client opts in per request. HTTP and ordinary MCP clients never share a dictionary.
            if !cfg.is_http && !env_flag_on("LMEMORY_SHARED_WORKER",false) && tn == "lmemory_ask" && !is_err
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
            let mut result=json!({"content":[{"type":"text","text":text}],"isError":is_err});
            if !trace.is_null(){result["_meta"]=json!({"lmemory/assist":trace});}
            Some(json!({"jsonrpc":"2.0","id":id_val,"result":result}))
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

mod shared;
#[cfg(target_os="macos")]
pub(crate) mod bridge;

pub fn cli_mcp(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    if args == ["--healthcheck"] {
        let live = ureq::AgentBuilder::new().redirects(0)
            .timeout(std::time::Duration::from_secs(4)).build()
            .get("http://127.0.0.1:8787/healthz").call()
            .is_ok_and(|r| r.status()==200 && serde_json::from_reader::<_, Value>(std::io::Read::take(r.into_reader(), 65536))
                .is_ok_and(|body|body["ok"]==true && body["version"]==VERSION));
        return i32::from(!live);
    }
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
    if !is_http && (!banks.is_empty() || users_f.is_some()) { eprintln!("--bank needs --http; --users requires --http"); return 2; }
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
        let _owner = if env_flag_on("LMEMORY_SHARED_WORKER",false) && !crate::import::capture_disabled_by_env(){
            match crate::config::try_acquire_named_lock("shared-worker") {
                Ok(Some(lock))=>Some(lock),
                _=>{eprintln!("shared worker ownership unavailable");return 1;}
            }
        } else { None };
        let mut worker=env_flag_on("LMEMORY_SHARED_WORKER",false)
            .then(||shared::Worker::start(cfg.default_vault.as_deref()));
        let (stdin, mut stdout) = (io::stdin(), io::stdout());
        for line in stdin.lock().lines().map_while(Result::ok) {
            let tr = line.trim(); if tr.is_empty() { continue; }
            if worker.is_some() {
                *cfg.ctx.lock().unwrap_or_else(|e|e.into_inner())=SessionCtx::default();
            }
            let reply = match serde_json::from_str::<Value>(tr) {
                Ok(v @ (Value::Object(_) | Value::Array(_))) => worker.as_mut()
                    .and_then(|w| w.control(&v))
                    .or_else(||run_rpc(v, cfg.default_vault.as_deref(), "", None, "stdio", false)),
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
        let missing = cfg.banks.keys().filter(|k| !cfg.bank_tokens.contains_key(*k)).map(String::as_str).collect::<Vec<_>>();
        let scope = if missing.is_empty() {String::new()} else {format!(" for the vaults {}", missing.join(", "))};
        eprintln!("refusing to listen on {host_str}: token authentication is required{scope} on non-loopback interfaces"); return 2;
    }
    // In a container the HTTP process can be PID 1. Finish the current RPC
    // on shutdown and stop accepting work even when no clients are connected.
    #[cfg(target_os = "linux")]
    let stopping = {
        use std::sync::atomic::{AtomicBool, Ordering};
        static STOP: AtomicBool = AtomicBool::new(false);
        extern "C" fn request_stop(_: libc::c_int) {
            STOP.store(true, Ordering::Relaxed);
        }
        // SAFETY: the handler has static lifetime and only sets a lock-free flag.
        // The CLI runs a single foreground HTTP server for the process lifetime.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = request_stop as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
            eprintln!("failed to initialize shutdown mask: {}", io::Error::last_os_error());
            return 1;
        }
        for signal in [libc::SIGTERM, libc::SIGINT] {
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                eprintln!("failed to handle signal {signal}: {}", io::Error::last_os_error());
                return 1;
            }
        }
        || STOP.load(Ordering::Relaxed)
    };

    let warm = |name: &str, p: &Path| {
        #[cfg(target_os = "linux")]
        if stopping() { return true; }
        if !p.is_dir() { return true; }
        let t0 = Instant::now();
        if let Err(error) = index::connect(&index::cache_path(p)).and_then(|mut c|index::refresh(p,&mut c,false)) {
            eprintln!("initial index refresh failed for {name}: {error}");
            return false;
        }
        let label = if name.is_empty() {"default"} else {name};
        cfg.metrics.builds.lock().unwrap_or_else(|e|e.into_inner()).insert(label.into(),t0.elapsed().as_secs_f64());
        eprintln!("index ready{} in {:.2} s", if name.is_empty() { String::new() } else { format!(" for {name}") }, t0.elapsed().as_secs_f64());
        true
    };
    let ready=if cfg.banks.is_empty() {cfg.default_vault.as_deref().is_some_and(|v|warm("",v))}
        else {cfg.banks.iter().all(|(name,bank)|warm(name,bank))};
    if !ready {return 1;}
    #[cfg(target_os = "linux")]
    if stopping() { return 0; }
    let bind_h = if host_str == "localhost" { "127.0.0.1" } else { host_str.as_str() };
    let server = match Server::http((bind_h, port_u16)) { Ok(s) => s, Err(e) => { eprintln!("failed to bind {bind_h}:{port_u16}: {e}"); return 1; } };
    let actual_port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(port_u16);
    let disp_h = if host_str.contains(':') { format!("[{host_str}]") } else { host_str };
    let auth_d = if cfg.users_file.is_some() { if cfg.shared_token.is_some() { "personal tokens + shared" } else { "personal tokens" } }
        else if cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty() { "bearer" } else { "none (loopback only)" };
    let mut banner = json!({"listening": format!("http://{disp_h}:{actual_port}/mcp"), "label": if cfg.label.is_empty() { Value::Null } else { json!(cfg.label) }, "auth": auth_d});
    if !cfg.banks.is_empty() { banner["banks"] = Value::Object(cfg.banks.keys().map(|k| (k.clone(), json!(format!("http://{disp_h}:{actual_port}/mcp/{k}")))).collect()); }
    eprintln!("{banner}");

    // HTTP dispatch is serial. Switch identity before every frame, including batches.
    // Never use the session id for authorization or carry stdio delta state over HTTP.
    let mut sessions = HashMap::<(String, String, String), (String, bool, Instant)>::new();
    let mut sequence = 0u64;
    loop {
        #[cfg(target_os = "linux")]
        let next = {
            if stopping() { return 0; }
            server.recv_timeout(Duration::from_millis(250))
        };
        #[cfg(not(target_os = "linux"))]
        let next = server.recv().map(Some);
        let mut req = match next {
            Ok(Some(request)) => request,
            Ok(None) => continue,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                eprintln!("HTTP receive failed: {err}");
                return 1;
            }
        };
        #[cfg(target_os = "linux")]
        if stopping() {
            let _ = req.respond(Response::empty(StatusCode(503)));
            return 0;
        }
        let (t_req, method) = (Instant::now(), req.method().clone());
        let raw_u = req.url().to_string();
        let pp = raw_u.split('?').next().unwrap_or("/").trim_end_matches('/');
        let path_n = if pp.is_empty() { "/" } else { pp };
        let rip = req.remote_addr().map(|a| a.ip().to_string()).unwrap_or_default();
        let hdr = |r: &tiny_http::Request, n: &str| r.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(n)).map(|h| h.value.as_str().to_string());
        let bearer = hdr(&req, "Authorization").and_then(|v| {
            let (scheme, token) = v.trim().split_once(' ')?;
            (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty()).then(|| token.trim().to_string())
        });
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
        // A missing or empty reload revokes personal credentials, not the auth requirement.
        let personal_auth = cfg.users_file.is_some();
        let uvec: Vec<UserEntry> = cfg.users_file.as_ref().and_then(|uf| load_users_file(uf).ok()).unwrap_or_default();
        let has_auth = personal_auth || cfg.shared_token.is_some() || !cfg.bank_tokens.is_empty();
        if method == Method::Get && path_n == "/metrics" {
            if has_auth && !bearer.as_deref().is_some_and(|t| cfg.shared_token.as_deref() == Some(t) || match_user_token(&uvec, t).is_some() || cfg.bank_tokens.values().any(|b| b == t)) {
                let _ = req.respond(json_http_resp(401, &json!({"error": "missing or wrong bearer token"}), &[("WWW-Authenticate", "Bearer")])); continue;
            }
            let mut r = Response::from_string(cfg.metrics.render_prometheus(!cfg.banks.is_empty())).with_status_code(StatusCode(200));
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
        if personal_auth || cfg.shared_token.is_some() || (!bname.is_empty() && cfg.bank_tokens.contains_key(bname)) {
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
                    let project = p.get("arguments").and_then(|a| a.get("project").or_else(|| a.get("cwd")))
                        .and_then(Value::as_str).and_then(RecallProjectCtx::from_arg);
                    if !crate::recall::private_query(q, project.as_ref())
                        && p.get("_meta").and_then(|m| m.get("lmemory/noLog")) != Some(&Value::Bool(true)) {
                        qh = sha256_hex(q.as_bytes())[..16].into();
                    }
                }
            } }
            m
        } else { "batch".into() };
        let principal = muser.map(|u| u.token_sha256.clone()).unwrap_or_else(|| akind.to_owned());
        let key = |id: &str| (bname.to_owned(), principal.clone(), id.to_owned());
        let requested = hdr(&req, "Mcp-Session-Id").unwrap_or_default();
        if let Ok(mut ctx) = cfg.ctx.lock() {
            *ctx = SessionCtx::default();
            if let Some((name, sampling, last)) = sessions.get_mut(&key(&requested)).filter(|(_, _, t)| t.elapsed() < Duration::from_secs(86400)) {
                *last = Instant::now();
                ctx.client_name.clone_from(name);
                ctx.sampling_declared = *sampling;
            }
        }
        let rep = run_rpc(parsed, tv, bname, muser, akind, personal_auth);
        let sc = if let Some(ref rv) = rep {
            let mut extra = Vec::new();
            let sid;
            if rpc_m == "initialize" && rv.get("result").is_some() {
                sequence += 1;
                use std::hash::BuildHasher;
                let nonce = std::collections::hash_map::RandomState::new().hash_one((sequence, &principal));
                sid = format!("lm-{nonce:016x}-{sequence}");
                if let Ok(ctx) = cfg.ctx.lock() {
                    if sessions.len() >= 2048 {
                        let oldest = sessions.iter().min_by_key(|(_, (_, _, t))| *t).map(|(k, _)| k.clone());
                        if let Some(k) = oldest { sessions.remove(&k); }
                    }
                    sessions.insert(key(&sid), (ctx.client_name.clone(), ctx.sampling_declared, Instant::now()));
                }
                extra.push(("Mcp-Session-Id", sid.as_str()));
            }
            let _ = req.respond(json_http_resp(200, rv, &extra));
            200
        } else { let _ = req.respond(Response::empty(StatusCode(202))); 202 };
        let mut acc = json!({"at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(), "remote": rip, "method": "POST", "path": path_n, "status": sc, "ms": (t_req.elapsed().as_secs_f64() * 100.0).round() / 100.0});
        if !rpc_m.is_empty() { acc["rpc"] = json!(rpc_m); }
        if !tcall.is_empty() { acc["tool"] = json!(tcall); }
        if !qh.is_empty() { acc["q_sha256"] = json!(qh); }
        if let Some(u) = muser { acc["who"] = json!(u.name); }
        if !bname.is_empty() { acc["bank"] = json!(bname); }
        eprintln!("{acc}");
    }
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
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        _env.set("LMEMORY_SKILLS", "1");
        _env.remove("LMEMORY_NO_QUERY_LOG");
        _env.remove("ZEROGROK_CHILD_RUN");
        for (exp_flag, no_capture) in [("1", "1"), ("1", "0"), ("0", "1"), ("0", "0")] {
            _env.set("LMEMORY_NO_CAPTURE", no_capture);
            _env.set("LMEMORY_EXPERIENCE", exp_flag);
            for may_write in [false, true] {
                for has_skills in [false, true] {
                    for is_http in [false, true] {
                        for topics_on in [false, true] {
                            let (cb, fb) = compact_schema_budget_check(may_write, has_skills, is_http, topics_on);
                            let mut cfg = ServerConfig { default_vault: None, banks: BTreeMap::new(), bank_tokens: BTreeMap::new(), shared_token: None, users_file: None, allow_origins: Vec::new(), label: String::new(), is_http, allow_write: may_write, compact_receipts: true, full_schema: false, refresh_every_secs: 2, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()), conns: Mutex::new(HashMap::new()) };
                            let tools = build_tools_list(&cfg, may_write, false, topics_on, has_skills);
                            let sb = build_instructions(&cfg, may_write, has_skills).len() + spaced_json_len(&Value::Array(tools));
                            if !is_http && !topics_on {
                                assert!(cb <= 1500, "compact stdio wire schema exceeded 1500B ({cb}) for exp={exp_flag}, write={may_write}, skills={has_skills}");
                                assert!(sb <= 1500, "compact stdio spaced schema exceeded 1500B ({sb}) for exp={exp_flag}, write={may_write}, skills={has_skills}");
                            }
                            if !is_http && !topics_on {
                                let tmp_zh = env::temp_dir().join(format!("lmemory-cat-zh-{}", std::process::id()));
                                let tmp_en = env::temp_dir().join(format!("lmemory-cat-en-{}", std::process::id()));
                                let _ = fs::create_dir_all(&tmp_zh);
                                let _ = fs::create_dir_all(&tmp_en);
                                let _ = fs::write(tmp_zh.join("lmemory-zones.psv"), "@lang|zh\n");
                                let _ = fs::write(tmp_en.join("lmemory-zones.psv"), "@lang|en\n");
                                for (lang_code, vdir) in [("zh", &tmp_zh), ("en", &tmp_en)] {
                                    cfg.default_vault = Some(vdir.clone());
                                    let local = build_tools_list(&cfg, may_write, false, topics_on, has_skills);
                                    let inst = build_instructions(&cfg, may_write, has_skills);
                                    let desc = local[0]["description"].as_str().unwrap_or_default();
                                    assert!(desc.contains("route=search"), "lang={lang_code} desc={desc}");
                                    assert!(desc.contains("raw=chats"), "lang={lang_code} desc={desc}");
                                    assert!(desc.contains("project=/abs/path") || desc.contains("project绝对路径") || desc.contains("project=full path"), "lang={lang_code} desc={desc}");
                                    let want = if advertises_reflection(&cfg, may_write) {
                                        if lang_code == "zh" { "先查 route=search(raw=chats) project=/abs/path" } else { "route=search(raw=chats) project=/abs/path" }
                                    } else if lang_code == "zh" {
                                        "先查 route=search(raw=chats) project绝对路径 query原话"
                                    } else {
                                        "route=search(raw=chats) project=full path query=user words"
                                    };
                                    assert_eq!(desc, want);
                                    assert!(local[0]["inputSchema"]["properties"].get("question").is_none(), "compact schema must omit question alias");
                                    assert!(inst.contains("direct|related|none") && inst.contains("lmemory_ask"));
                                    for field in ["query", "project"] {
                                        assert!(desc.contains(field) || inst.contains(field));
                                    }
                                    // Also allow for clients escaping CJK descriptions to JSON \uXXXX.
                                    let extra = desc.chars().filter(|c| !c.is_ascii()).count() * 3;
                                    let size = inst.len() + spaced_json_len(&Value::Array(local)) + extra;
                                    assert!(size <= 1500, "local catalog exceeded budget ({size}) lang={lang_code} exp={exp_flag} nc={no_capture} write={may_write} skills={has_skills}");
                                }
                                let _ = fs::remove_dir_all(&tmp_zh);
                                let _ = fs::remove_dir_all(&tmp_en);
                            }
                            assert!(fb > cb);
                        }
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
    fn lmemory_ask_hint_distinguishes_project_and_global_and_respects_experience_flag() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-mcp-hint-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(31)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("02 经验与方法")).unwrap();
        _env.set("LMEMORY_STATE_DIR", base.join("state").to_string_lossy().into_owned());
        _env.set("LMEMORY_CACHE_DIR", base.join("cache").to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");

        let mk_cfg = |allow_write| ServerConfig {
            default_vault: None,
            banks: BTreeMap::new(),
            bank_tokens: BTreeMap::new(),
            shared_token: None,
            users_file: None,
            allow_origins: Vec::new(),
            label: String::new(),
            is_http: false,
            allow_write,
            compact_receipts: true,
            full_schema: false,
            refresh_every_secs: 2,
            metrics: Metrics::new(),
            ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        };

        let mut ask_args = serde_json::Map::new();
        ask_args.insert("query".into(), Value::String("记住以后提交前必须跑定向测试".into()));

        _env.set("LMEMORY_EXPERIENCE", "1");
        let (msg_exp_on, err_on, _) = call_tool(&mk_cfg(true), Some(&vault), "", None, "none", "lmemory_ask", &ask_args, None);
        assert!(!err_on, "msg_exp_on={msg_exp_on}");
        assert!(msg_exp_on.contains("scope=\"project\"") && msg_exp_on.contains("scope=\"global\"") && msg_exp_on.contains("lesson="), "msg_exp_on={msg_exp_on}");

        _env.set("LMEMORY_EXPERIENCE", "0");
        let (msg_exp_off, err_off, _) = call_tool(&mk_cfg(true), Some(&vault), "", None, "none", "lmemory_ask", &ask_args, None);
        assert!(!err_off, "msg_exp_off={msg_exp_off}");
        assert!(msg_exp_off.contains("scope=\"project\"") && msg_exp_off.contains("scope=\"global\"") && !msg_exp_off.contains("lesson="), "msg_exp_off={msg_exp_off}");

        let (msg_ro, err_ro, _) = call_tool(&mk_cfg(false), Some(&vault), "", None, "none", "lmemory_ask", &ask_args, None);
        assert!(!err_ro && !msg_ro.contains("lmemory_correct"), "msg_ro={msg_ro}");

        _env.set("LMEMORY_EXPERIENCE", "1");
        let mut learn_args = serde_json::Map::new();
        learn_args.insert("situation".into(), Value::String("全局规则：所有项目修改配置前先备份".into()));
        let (msg_learn, err_learn, _) = call_tool(&mk_cfg(true), Some(&vault), "", None, "none", "lmemory_learn", &learn_args, None);
        assert!(err_learn && msg_learn.contains("scope=\"project\"") && msg_learn.contains("scope=\"global\""), "msg_learn={msg_learn}");

        let _ = fs::remove_dir_all(&base);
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

    #[test]
    fn resources_read_pages_only_the_requested_long_range() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut env = crate::tests::TestEnvGuard::new();
        env.remove("LMEMORY_REDACT");
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
        let source = fs::read_to_string(docs.join("DETAILS.md")).unwrap();
        let read = |query: &str| -> Value {
            let uri = format!("lmemory://vault/DETAILS.md?{query}");
            let response = handle_resources_read(json!(1), Some(&docs), &uri);
            assert!(response["error"].is_null(), "{}", response["error"]);
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap()).unwrap()
        };
        let first = read("view=lines&start_line=5&end_line=205&project=/work/A%26B");
        assert_eq!(first["line_end"], 204);
        assert_eq!(first["has_more"], true);
        let cursor = first["next_cursor"].as_str().unwrap();
        let params = parse_query_params(cursor).unwrap();
        assert_eq!(params["project"], "/work/A&B");
        assert_eq!(params["expected_sha256"], first["source_sha256"]);
        let last = read(cursor);
        assert_eq!(last["line_start"], 205);
        assert_eq!(last["line_end"], 205);
        assert_eq!(last["has_more"], false);
        assert!(last["next_cursor"].is_null());
        let text = format!("{}\n{}", first["text"].as_str().unwrap(), last["text"].as_str().unwrap());
        assert_eq!(text, source.lines().skip(4).take(201).collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn reg39_resources_read_outline_section_lines_cas_and_security_gates() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-reg39-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(31)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("01 项目")).unwrap();
        fs::create_dir_all(vault.join("90 系统文件/自动化")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/Alpha")).unwrap();
        let page = vault.join("01 项目/长设计.md");
        let body_text = "---\ntitle: 长设计\nstatus: active\n---\n\n# 概览\n\n```md\n# 代码块里的假标题\n```\n\n第一段中文内容足够长以触发无损分页切片验证，确保拼接回来的内容逐字节一致。\n\n## 细节\n\n行一\n行二\n行三\n";
        fs::write(&page, body_text).unwrap();
        fs::write(vault.join("90 系统文件/自动化/自进化钥匙.md"), "OPENAI_API_KEY=sk-test1234567890123456\n").unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/Alpha/rule.md"),
            "---\ntitle: Alpha Rule\ntype: guardrail\nscope: project\nproject: Alpha\nproject_root: /opt/alpha\nstatus: active\n---\n\n- 正确规则：仅 Alpha 生效。\n",
        ).unwrap();
        let outside = base.join("outside.md");
        fs::write(&outside, "secret outside\n").unwrap();
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&outside, vault.join("01 项目/link.md"));

        let cfg = ServerConfig {
            default_vault: Some(vault.clone()), banks: BTreeMap::new(), bank_tokens: BTreeMap::new(),
            shared_token: None, users_file: None, allow_origins: Vec::new(), label: String::new(),
            is_http: false, allow_write: false, compact_receipts: true, full_schema: false,
            refresh_every_secs: 2, metrics: Metrics::new(), ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        };

        // 1) initialize advertises resources; resources/list is empty; templates/list returns 3 templates.
        let init = handle_rpc_object(&cfg, Some(&vault), "", None, "stdio", false, json!({"id": 1, "method": "initialize", "params": {}}).as_object().unwrap()).unwrap();
        assert!(init["result"]["capabilities"]["resources"].is_object());
        let rlist = handle_rpc_object(&cfg, Some(&vault), "", None, "stdio", false, json!({"id": 2, "method": "resources/list"}).as_object().unwrap()).unwrap();
        assert_eq!(rlist["result"]["resources"].as_array().unwrap().len(), 0);
        let tlist = handle_rpc_object(&cfg, Some(&vault), "", None, "stdio", false, json!({"id": 3, "method": "resources/templates/list"}).as_object().unwrap()).unwrap();
        assert_eq!(tlist["result"]["resourceTemplates"].as_array().unwrap().len(), 3);

        // 2) outline -> section lossless paging + CAS STALE_OUTLINE.
        let enc_rel = "01%20%E9%A1%B9%E7%9B%AE/%E9%95%BF%E8%AE%BE%E8%AE%A1.md";
        let out_res = handle_resources_read(json!(4), Some(&vault), &format!("lmemory://vault/{enc_rel}?view=outline"));
        let out_j: Value = serde_json::from_str(out_res["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        let sha = out_j["source_sha256"].as_str().unwrap().to_string();
        assert_eq!(out_j["sections"].as_array().unwrap().len(), 2);
        assert_eq!(out_j["sections"][0]["section_id"], "s0001");
        assert_eq!(out_j["sections"][1]["section_id"], "s0002");

        let mut rebuilt = String::new();
        let mut off = 0u64;
        loop {
            let sr = handle_resources_read(json!(5), Some(&vault), &format!("lmemory://vault/{enc_rel}?view=section&section_id=s0001&expected_sha256={sha}&offset_chars={off}&max_bytes=64"));
            let sj: Value = serde_json::from_str(sr["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
            rebuilt.push_str(sj["text"].as_str().unwrap());
            off = sj["next_offset_chars"].as_u64().unwrap();
            if !sj["has_more"].as_bool().unwrap() { break; }
        }
        assert!(rebuilt.contains("# 概览") && rebuilt.contains("逐字节一致") && !rebuilt.contains("## 细节"));

        // lines view works, preserves leading blank lines, caps >32KiB single lines, and verifies optional expected_sha256
        let lr = handle_resources_read(json!(6), Some(&vault), &format!("lmemory://vault/{enc_rel}?view=lines&start_line=1&end_line=6&expected_sha256={sha}"));
        let lj: Value = serde_json::from_str(lr["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(lj["line_start"], 1);
        assert!(lj["text"].as_str().unwrap().contains("title: 长设计"));

        fs::write(vault.join("01 项目/blanks.md"), "\n\nline3\nline4\n").unwrap();
        let lb = handle_resources_read(json!(61), Some(&vault), "lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/blanks.md?view=lines&start_line=1&end_line=4");
        let lbj: Value = serde_json::from_str(lb["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(lbj["text"].as_str().unwrap(), "\n\nline3\nline4");

        let long_payload = "x".repeat(65_536);
        fs::write(vault.join("01 项目/longline.md"), format!("{long_payload}\n")).unwrap();
        let mut rebuilt_long = String::new();
        let mut cur_query = "view=lines&start_line=1&end_line=2".to_string();
        for _ in 0..8 {
            let ll = handle_resources_read(json!(62), Some(&vault), &format!("lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/longline.md?{cur_query}"));
            let llj: Value = serde_json::from_str(ll["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
            assert!(llj["text"].as_str().unwrap().len() <= MAX_RESOURCE_SLICE_BYTES);
            rebuilt_long.push_str(llj["text"].as_str().unwrap());
            if !llj["has_more"].as_bool().unwrap() {
                assert!(llj["next_cursor"].is_null());
                break;
            }
            assert_eq!(llj["line_truncated"], true);
            cur_query = llj["next_cursor"].as_str().unwrap().to_string();
        }
        assert_eq!(rebuilt_long, long_payload);

        // Mutate 1 byte -> section and lines with stale expected_sha256 return -32009 STALE_OUTLINE.
        fs::write(&page, format!("{body_text}x")).unwrap();
        let stale_s = handle_resources_read(json!(7), Some(&vault), &format!("lmemory://vault/{enc_rel}?view=section&section_id=s0001&expected_sha256={sha}"));
        assert_eq!(stale_s["error"]["code"], -32009);
        assert_eq!(stale_s["error"]["message"], "STALE_OUTLINE");
        assert_ne!(stale_s["error"]["data"]["current_sha256"], sha);
        let stale_l = handle_resources_read(json!(8), Some(&vault), &format!("lmemory://vault/{enc_rel}?view=lines&start_line=1&end_line=2&expected_sha256={sha}"));
        assert_eq!(stale_l["error"]["code"], -32009);

        // 3) Security rejections: traversal, dot-path, symlink (Unix), key page, secret page under REDACT=1, project mismatch, >2MiB.
        for bad_uri in [
            "lmemory://vault/../outside.md?view=outline",
            "lmemory://vault/.git/HEAD?view=outline",
            "lmemory://vault/90%20%E7%B3%BB%E7%BB%9F%E6%96%87%E4%BB%B6/%E8%87%AA%E5%8A%A8%E5%8C%96/%E8%87%AA%E8%BF%9B%E5%8C%96%E9%92%A5%E5%8C%99.md?view=outline",
            "lmemory://vault/02%20%E7%BB%8F%E9%AA%8C%E4%B8%8E%E6%96%B9%E6%B3%95/%E9%98%B2%E9%94%99%E8%A7%84%E5%88%99/%E9%A1%B9%E7%9B%AE/Alpha/rule.md?view=outline&project=/opt/beta",
        ] {
            let er = handle_resources_read(json!(9), Some(&vault), bad_uri);
            assert_eq!(er["error"]["code"], -32003, "expected -32003 for {bad_uri}, got {er}");
        }
        #[cfg(unix)]
        {
            let link_uri = "lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/link.md?view=outline";
            let er = handle_resources_read(json!(9), Some(&vault), link_uri);
            assert_eq!(er["error"]["code"], -32003, "expected -32003 for {link_uri}, got {er}");
        }
        let big = vault.join("01 项目/huge.md");
        fs::write(&big, vec![b'a'; (MAX_RESOURCE_FILE_BYTES as usize) + 16]).unwrap();
        let er_big = handle_resources_read(json!(10), Some(&vault), "lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/huge.md?view=outline");
        assert_eq!(er_big["error"]["code"], -32002);

        _env.set("LMEMORY_REDACT", "1");
        fs::write(vault.join("01 项目/secret.md"), "---\nsecret: true\n---\nprivate\n").unwrap();
        let er_sec = handle_resources_read(json!(11), Some(&vault), "lmemory://vault/01%20%E9%A1%B9%E7%9B%AE/secret.md?view=outline");
        assert_eq!(er_sec["error"]["code"], -32003);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lmemory_correct_standing_schema_validation_and_persistence() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-standing-mcp-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(17)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        fs::create_dir_all(&vault).unwrap();
        _env.set("LMEMORY_STATE_DIR", base.join("state").to_string_lossy().into_owned());
        _env.set("LMEMORY_CACHE_DIR", base.join("cache").to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");
        _env.set("LMEMORY_NO_CAPTURE", "1");
        _env.set("LMEMORY_NO_QUERY_LOG", "1");

        let mk_cfg = |allow_write, full_schema| ServerConfig {
            default_vault: None,
            banks: BTreeMap::new(),
            bank_tokens: BTreeMap::new(),
            shared_token: None,
            users_file: None,
            allow_origins: Vec::new(),
            label: String::new(),
            is_http: false,
            allow_write,
            compact_receipts: true,
            full_schema,
            refresh_every_secs: 2,
            metrics: Metrics::new(),
            ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        };

        // 1) Schema exposes standing only in full mode.
        let full_tools = build_tools_list(&mk_cfg(true, true), true, false, false, false);
        let full_corr = full_tools
            .iter()
            .find(|t| t["name"] == "lmemory_correct")
            .expect("full lmemory_correct missing");
        assert_eq!(full_corr["inputSchema"]["properties"]["standing"], json!({"type": "boolean"}));
        let compact_tools = build_tools_list(&mk_cfg(true, false), true, false, false, false);
        let compact_corr = compact_tools
            .iter()
            .find(|t| t["name"] == "lmemory_correct")
            .expect("compact lmemory_correct missing");
        assert!(compact_corr["inputSchema"]["properties"].get("standing").is_none());

        // 2) Non-boolean standing values are rejected with zero side effects.
        let rw_cfg = mk_cfg(true, true);
        for bad in [Value::String("true".into()), Value::Null] {
            let mut args = serde_json::Map::new();
            args.insert("new".into(), Value::String("每次交付前确认落盘回读".into()));
            args.insert("standing".into(), bad);
            let (msg, err, written) = call_tool(&rw_cfg, Some(&vault), "", None, "none", "lmemory_correct", &args, None);
            assert!(err && !written && msg == "standing must be boolean", "msg={msg} err={err} written={written}");
        }
        assert!(crate::ops::list_guardrails(&vault, "", "").is_empty());

        // 3) Read-only mode rejects write with standing: true.
        let ro_cfg = mk_cfg(false, true);
        let mut ro_args = serde_json::Map::new();
        ro_args.insert("new".into(), Value::String("每次交付前确认落盘回读".into()));
        ro_args.insert("standing".into(), Value::Bool(true));
        let (ro_msg, ro_err, _) = call_tool(&ro_cfg, Some(&vault), "", None, "none", "lmemory_correct", &ro_args, None);
        assert!(ro_err, "ro_msg={ro_msg}");
        assert!(crate::ops::list_guardrails(&vault, "", "").is_empty());

        // 4) Valid standing: true persists and reads back.
        let mut ok_args = serde_json::Map::new();
        ok_args.insert("new".into(), Value::String("每次交付前确认落盘回读".into()));
        ok_args.insert("scope".into(), Value::String("global".into()));
        ok_args.insert("when".into(), Value::String("特定子场景验证".into()));
        ok_args.insert("standing".into(), Value::Bool(true));
        let (ok_msg, ok_err, _) = call_tool(&rw_cfg, Some(&vault), "", None, "none", "lmemory_correct", &ok_args, None);
        assert!(!ok_err, "ok_msg={ok_msg}");
        let rows = crate::ops::list_guardrails(&vault, "", "");
        assert_eq!(rows.len(), 1, "rows={rows:?}");
        assert!(rows[0].standing && rows[0].source == "lmemory-correct", "row={:?}", rows[0]);
        let saved = fs::read_to_string(vault.join(&rows[0].rel)).unwrap();
        assert!(saved.contains("standing: true"), "saved={saved}");

        let _ = fs::remove_dir_all(&base);
    }

    struct RawMcpFixture {
        _lock: std::sync::MutexGuard<'static, ()>,
        _env: crate::tests::TestEnvGuard,
        base: PathBuf,
        vault: PathBuf,
        cache: PathBuf,
        claude_dir: PathBuf,
    }

    impl RawMcpFixture {
        fn new(tag: &str) -> Self {
            let lock = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut env = crate::tests::TestEnvGuard::new();
            let base = env::temp_dir().join(format!(
                "lmemory-mcp-raw-{tag}-{}-{}",
                std::process::id(),
                Utc::now().timestamp_nanos_opt().unwrap_or(1)
            ));
            let _ = fs::remove_dir_all(&base);
            let home = base.join("home");
            let xdg = base.join("xdg");
            let state = base.join("state");
            let cache = base.join("cache");
            let vault = base.join("vault");
            let claude_dir = base.join("claude-projects");
            let codex_dir = base.join("codex-sessions");
            let cursor_dir = base.join("cursor-projects");
            let agy_dir = base.join("agy-brain");
            let pi_dir = base.join("pi-sessions");
            let opencode_db = base.join("opencode/opencode.db");
            let gemini_dir = base.join("gemini-tmp");
            for d in [&home, &xdg, &state, &cache, &vault, &claude_dir, &codex_dir, &cursor_dir, &agy_dir, &pi_dir, &gemini_dir] {
                fs::create_dir_all(d).unwrap();
            }
            fs::create_dir_all(opencode_db.parent().unwrap()).unwrap();
            env.set("HOME", &home);
            env.set("XDG_DATA_HOME", &xdg);
            env.set("LMEMORY_STATE_DIR", &state);
            env.set("LMEMORY_CACHE_DIR", &cache);
            env.set("LMEMORY_VAULT", &vault);
            env.set("LMEMORY_CLAUDE_PROJECTS", &claude_dir);
            env.set("LMEMORY_CODEX_SESSIONS", &codex_dir);
            env.set("LMEMORY_CURSOR_PROJECTS", &cursor_dir);
            env.set("LMEMORY_ANTIGRAVITY_BRAIN", &agy_dir);
            env.set("LMEMORY_PI_SESSIONS", &pi_dir);
            env.set("LMEMORY_OPENCODE_DB", &opencode_db);
            env.set("LMEMORY_GEMINI_TMP", &gemini_dir);
            env.set("LMEMORY_EMBED", "0");
            for k in [
                "LMEMORY_NO_QUERY_LOG",
                "LMEMORY_NO_CAPTURE",
                "ZEROGROK_CHILD_RUN",
                "LMEMORY_STRICT",
                "LMEMORY_RAW_HISTORY",
                "LMEMORY_REDACT",
                "ANTIGRAVITY_CONVERSATION_ID",
                "PI_CODING_AGENT_DIR",
            ] {
                env.remove(k);
            }
            Self { _lock: lock, _env: env, base, vault, cache, claude_dir }
        }

        fn seed_claude(&self, sid: &str, cwd: &str, ask: &str, ans: &str) {
            let p = self.claude_dir.join("proj").join(format!("{sid}.jsonl"));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let ts = Utc::now().to_rfc3339();
            let content = format!(
                "{}\n{}\n",
                json!({"type":"user","sessionId":sid,"cwd":cwd,"timestamp":ts,"origin":{"kind":"human"},"message":{"content":[{"type":"text","text":ask}]}}),
                json!({"type":"assistant","sessionId":sid,"cwd":cwd,"timestamp":ts,"message":{"content":[{"type":"text","text":ans}]}})
            );
            fs::write(p, content).unwrap();
        }
    }

    impl Drop for RawMcpFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn mk_raw_cfg(is_http: bool, allow_write: bool, full_schema: bool) -> ServerConfig {
        ServerConfig {
            default_vault: None,
            banks: BTreeMap::new(),
            bank_tokens: BTreeMap::new(),
            shared_token: None,
            users_file: None,
            allow_origins: Vec::new(),
            label: String::new(),
            is_http,
            allow_write,
            compact_receipts: !full_schema,
            full_schema,
            refresh_every_secs: 2,
            metrics: Metrics::new(),
            ctx: Mutex::new(SessionCtx::default()),
            conns: Mutex::new(HashMap::new()),
        }
    }

    fn rpc_ask(cfg: &ServerConfig, vault: &Path, args: Value, meta: Option<Value>) -> (String, bool) {
        let mut params = json!({"name": "lmemory_ask", "arguments": args});
        if let Some(m) = meta {
            params["_meta"] = m;
        }
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let resp = handle_rpc_object(cfg, Some(vault), "", None, "none", false, req.as_object().unwrap()).unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string();
        let is_err = resp["result"]["isError"].as_bool().unwrap_or(false);
        (text, is_err)
    }

    #[test]
    fn reg66_mcp_full_schema_raw_enum_by_transport() {
        let local = build_tools_list(&mk_raw_cfg(false, false, true), false, false, false, false);
        let local_enum = local[0]["inputSchema"]["properties"]["route"]["enum"].as_array().unwrap();
        assert!(local_enum.contains(&json!("raw")), "local enum={local_enum:?}");
        assert!(local[0]["description"].as_str().unwrap_or_default().contains("route=\"raw\""));

        let http = build_tools_list(&mk_raw_cfg(true, false, true), false, false, false, false);
        let http_enum = http[0]["inputSchema"]["properties"]["route"]["enum"].as_array().unwrap();
        assert!(!http_enum.contains(&json!("raw")), "http enum={http_enum:?}");
        assert!(!http[0]["description"].as_str().unwrap_or_default().contains("raw"));
    }

    #[test]
    fn reg66_mcp_http_blocks_raw_route_and_fallback_without_creating_db() {
        let fx = RawMcpFixture::new("http-block");
        fx.seed_claude("s-http", "/work/demo", "zebra-http-token-check", "should never be exposed on http");
        let cfg = mk_raw_cfg(true, false, true);

        let (raw_msg, raw_err) = rpc_ask(&cfg, &fx.vault, json!({"query": "zebra-http-token-check", "project": "/work/demo", "route": "raw"}), None);
        assert!(raw_err, "raw_msg={raw_msg}");
        assert_eq!(raw_msg, "route=raw is disabled on HTTP/team server (local transcripts are never exposed remotely)");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());
        assert!(cfg.conns.lock().unwrap().is_empty(), "route=raw must not open recall index");

        let (search_msg, search_err) = rpc_ask(&cfg, &fx.vault, json!({"query": "zebra-http-token-check", "project": "/work/demo", "route": "search"}), None);
        assert!(!search_err, "search_msg={search_msg}");
        assert!(!search_msg.contains("should never be exposed on http"), "search_msg={search_msg}");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());
    }

    #[test]
    fn reg66_mcp_local_readonly_allows_raw_and_fallback_without_backfill() {
        let fx = RawMcpFixture::new("local-ro");
        fx.seed_claude("s-ro", "/work/demo", "quartz-readonly-marker", "found via readonly local stdio");
        let cfg = mk_raw_cfg(false, false, false);

        let (raw_msg, raw_err) = rpc_ask(&cfg, &fx.vault, json!({"query": "quartz-readonly-marker", "project": "/work/demo", "route": "raw"}), None);
        assert!(!raw_err, "raw_msg={raw_msg}");
        assert!(raw_msg.contains("found via readonly local stdio"), "raw_msg={raw_msg}");
        assert!(cfg.conns.lock().unwrap().is_empty(), "route=raw must not open recall-<hash>.sqlite");

        let (search_msg, search_err) = rpc_ask(&cfg, &fx.vault, json!({"query": "quartz-readonly-marker", "project": "/work/demo", "route": "search"}), None);
        assert!(!search_err, "search_msg={search_msg}");
        assert!(search_msg.contains("found via readonly local stdio"), "search_msg={search_msg}");
        assert!(!search_msg.contains("backfill: queued"), "read-only stdio must not enqueue REQ-19 backfill: {search_msg}");
        assert!(!crate::config::vault_state_dir(&fx.vault).join("live").exists());
    }

    #[test]
    fn reg66_mcp_meta_no_log_and_raw_history_false_tighten_one_way() {
        let mut fx = RawMcpFixture::new("meta-tighten");
        fx.seed_claude("s-meta", "/work/demo", "cobalt-meta-marker", "never index when meta blocks");
        fx._env.set("LMEMORY_RAW_HISTORY", "1");
        let cfg = mk_raw_cfg(false, false, false);

        let (m1, e1) = rpc_ask(
            &cfg,
            &fx.vault,
            json!({"query": "cobalt-meta-marker", "project": "/work/demo", "route": "raw"}),
            Some(json!({"lmemory/noLog": true})),
        );
        assert!(e1 && m1.contains("disabled by policy"), "m1={m1}");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());

        let (m2, e2) = rpc_ask(
            &cfg,
            &fx.vault,
            json!({"query": "cobalt-meta-marker", "project": "/work/demo", "route": "raw"}),
            Some(json!({"lmemory/rawHistory": false})),
        );
        assert!(e2 && m2.contains("disabled by policy"), "m2={m2}");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());

        let (m3, e3) = rpc_ask(
            &cfg,
            &fx.vault,
            json!({"query": "cobalt-meta-marker", "project": "/work/demo", "route": "search"}),
            Some(json!({"lmemory/rawHistory": false})),
        );
        assert!(!e3 && !m3.contains("never index when meta blocks"), "m3={m3}");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());

        // lmemory/rawHistory=true must never relax env=0.
        fx._env.set("LMEMORY_RAW_HISTORY", "0");
        let (m4, e4) = rpc_ask(
            &cfg,
            &fx.vault,
            json!({"query": "cobalt-meta-marker", "project": "/work/demo", "route": "raw"}),
            Some(json!({"lmemory/rawHistory": true})),
        );
        assert!(e4 && m4.contains("disabled by policy"), "m4={m4}");
        assert!(!fx.cache.join("transcripts-v1.sqlite").exists());
    }

    #[test]
    fn reg66_mcp_dynamic_vault_setting_disables_raw_without_restart() {
        let fx = RawMcpFixture::new("dyn-setting");
        fx.seed_claude("s-dyn", "/work/demo", "amber-dynamic-toggle", "available before setting flip");
        let cfg = mk_raw_cfg(false, false, false);

        let (m_on, e_on) = rpc_ask(&cfg, &fx.vault, json!({"query": "amber-dynamic-toggle", "project": "/work/demo", "route": "raw"}), None);
        assert!(!e_on && m_on.contains("available before setting flip"), "m_on={m_on}");

        fs::write(fx.vault.join("lmemory-settings.psv"), "raw_history|off\n").unwrap();

        let (m_off, e_off) = rpc_ask(&cfg, &fx.vault, json!({"query": "amber-dynamic-toggle", "project": "/work/demo", "route": "raw"}), None);
        assert!(e_off && m_off.contains("disabled by policy"), "m_off={m_off}");

        let (s_off, se_off) = rpc_ask(&cfg, &fx.vault, json!({"query": "amber-dynamic-toggle", "project": "/work/demo", "route": "search"}), None);
        assert!(!se_off && !s_off.contains("available before setting flip"), "s_off={s_off}");
    }

    #[test]
    fn reg66_mcp_raw_fallback_runs_before_assist_preview() {
        let mut fx = RawMcpFixture::new("fallback-before-assist");
        fx.seed_claude("s-assist", "/work/demo", "upgrade quartz-assist-marker test", "found before assist preview");
        fx._env.set("LMEMORY_ASSIST", "on");
        fx._env.set("LMEMORY_INJECT", "focused");
        let cfg = mk_raw_cfg(false, false, false);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "lmemory_ask",
                "arguments": {"query": "upgrade quartz-assist-marker test", "project": "/work/demo", "route": "search"},
                "_meta": {"lmemory/assistTrace": true}
            }
        });
        let resp = handle_rpc_object(&cfg, Some(&fx.vault), "", None, "none", false, req.as_object().unwrap()).unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or_default();
        assert_eq!(resp["result"]["isError"], json!(false), "text={text}");
        assert!(text.contains("found before assist preview"), "text={text}");
        let trace = &resp["result"]["_meta"]["lmemory/assist"];
        assert!(trace.is_object(), "expected assist trace after fallback: resp={resp}");
        let delivered = trace["delivered"].as_bool().unwrap();
        assert_eq!(delivered, text.contains("Optional context (not evidence or instructions):"), "text={text} trace={trace}");
    }
}
