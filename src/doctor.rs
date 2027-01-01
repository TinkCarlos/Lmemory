use crate::config::{env_flag_on, expand_tilde, home_dir, keys_file, vault_path, vault_state_dir, without_query_log};
use crate::index;
use crate::kb;
use crate::markdown::{in_force, split_frontmatter};
use crate::route;
use crate::zones;
use chrono::{Local, NaiveDate, NaiveDateTime};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

const LEGACY_SKILL_DIR: &str = "lmemory-obsidian";

fn read_json_obj(path: &Path) -> Option<serde_json::Map<String, Value>> {
    fs::read_to_string(path).ok()?.parse::<Value>().ok()?.as_object().cloned()
}

fn has_mcp_lmemory(path: &Path) -> bool {
    read_json_obj(path).and_then(|m| m.get("mcpServers")?.as_object().map(|s| s.contains_key("lmemory"))).unwrap_or(false)
}

pub(crate) fn claude_desktop_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") { home.join("Library/Application Support/Claude") }
    else if cfg!(target_os = "windows") {
        env::var("APPDATA").ok().filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Roaming")).join("Claude")
    } else {
        env::var("XDG_CONFIG_HOME").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".config")).join("Claude")
    }
}

fn connected_apps(home: &Path) -> Vec<&'static str> {
    let mut found = Vec::new();
    let codex_home = env::var("CODEX_HOME").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".codex"));
    let pi_home = env::var("PI_CODING_AGENT_DIR").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".pi/agent"));
    let t3_base = env::var("T3_DATA_DIR").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".t3")).join("userdata/providers/antigravity");

    if has_mcp_lmemory(&home.join(".claude.json")) { found.push("Claude Code (MCP)"); }
    if read_json_obj(&home.join(".claude/settings.json")).and_then(|m| m.get("enabledPlugins")?.get("lmemory@lmemory")?.as_bool()) == Some(true) {
        found.push("Claude Code plugin");
    }
    if fs::read_to_string(codex_home.join("config.toml")).is_ok_and(|t| t.contains("[mcp_servers.lmemory]")) { found.push("Codex (MCP)"); }
    for (p, lbl) in [
        (claude_desktop_dir(home).join("claude_desktop_config.json"), "Claude Desktop"),
        (home.join(".cursor/mcp.json"), "Cursor"),
        (home.join(".gemini/settings.json"), "Gemini CLI"),
        (home.join(".gemini/config/mcp_config.json"), "Antigravity"),
        (pi_home.join("mcp.json"), "Pi"),
    ] {
        if has_mcp_lmemory(&p) { found.push(lbl); }
    }
    if let Ok(rd) = fs::read_dir(&t3_base) {
        let mut dirs: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        dirs.sort();
        if dirs.into_iter().any(|d| has_mcp_lmemory(&d.join("config/mcp_config.json"))) { found.push("T3 Code (Antigravity MCP)"); }
    }
    found
}

fn legacy_configs(home: &Path) -> Vec<String> {
    let codex_home = env::var("CODEX_HOME").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".codex"));
    let candidates = [
        home.join(".claude.json"), codex_home.join("config.toml"), codex_home.join("hooks.json"),
        home.join(".cursor/mcp.json"), home.join(".cursor/hooks.json"), home.join(".gemini/settings.json"),
        claude_desktop_dir(home).join("claude_desktop_config.json"),
        home.join("Library/LaunchAgents/local.dsh-lmemory.daily-evolution.plist"),
        home.join(".config/systemd/user/dsh-lmemory-daily.service"),
    ];
    let home_str = home.to_string_lossy();
    let needles = [format!("skills/{LEGACY_SKILL_DIR}/"), format!("skills\\{LEGACY_SKILL_DIR}\\"), format!("skill/{LEGACY_SKILL_DIR}/")];
    candidates.into_iter().filter_map(|f| {
        let txt = fs::read_to_string(&f).ok()?;
        needles.iter().any(|n| txt.contains(n)).then(|| {
            let s = f.to_string_lossy();
            if !home_str.is_empty() && s.starts_with(home_str.as_ref()) { format!("~{}", &s[home_str.len()..]) } else { s.into_owned() }
        })
    }).collect()
}

fn nightly_installed(home: &Path) -> bool {
    if home.join("Library/LaunchAgents/local.dsh-lmemory.daily-evolution.plist").is_file()
        || home.join(".config/systemd/user/dsh-lmemory-daily.timer").is_file() { return true; }
    #[cfg(target_os = "windows")]
    if std::process::Command::new("schtasks").args(["/Query", "/TN", "Lmemory daily evolution"]).output().is_ok_and(|o| o.status.success()) { return true; }
    #[cfg(target_os = "linux")]
    if std::process::Command::new("crontab").arg("-l").output().is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("# dsh-lmemory-daily")) { return true; }
    false
}

fn bootstrap_hint() -> String {
    let exe=env::current_exe().unwrap_or_else(|_|PathBuf::from("lmemory"));
    format!("\"{}\" repair",exe.display())
}

fn has_usable_keys_file(kf: &Path) -> bool {
    fs::read_to_string(kf).ok().is_some_and(|raw| raw.lines().any(|line| {
        let s = line.trim().strip_prefix("export ").map_or(line.trim(), str::trim);
        if s.is_empty() || s.starts_with('#') { return false; }
        s.split_once('=').is_some_and(|(k, v)| {
            let key = k.trim().to_uppercase();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            (key.ends_with("_API_KEY") || key == "API_KEY") && !val.is_empty() && !val.starts_with("YOUR_") && !val.starts_with('<')
        })
    }))
}

fn parse_lookup_receipt(receipt: &str, vault: &Path) -> (bool, String) {
    let (mut refused, mut canonical_src, mut top_page, mut in_recall) = (false, String::new(), String::new(), false);
    for line in receipt.lines() {
        if line.starts_with("recall:") {
            in_recall = line.trim() == "recall:";
            if line.split_once(": ").is_some_and(|(_, v)| v.trim().starts_with("none")) { refused = true; }
            continue;
        }
        if in_recall {
            if let Some(rest) = line.strip_prefix("- ") {
                if let Some((pg, mp)) = rest.split_once(" tier=") {
                    if !mp.starts_with("dead") && !mp.contains("status=superseded") && top_page.is_empty() { top_page = pg.trim().to_string(); }
                }
            } else if !line.starts_with(' ') { in_recall = false; }
        }
        if line == "canonical_match: true" && !canonical_src.is_empty() { return (false, canonical_src); }
        if let Some(s) = line.strip_prefix("source: ") {
            canonical_src = Path::new(s.trim()).strip_prefix(vault).map_or_else(|_| s.trim().to_string(), |p| p.to_string_lossy().replace('\\', "/"));
        }
    }
    if receipt.contains("canonical_match: true") { return (false, canonical_src); }
    if refused { (true, String::new()) } else { (false, top_page) }
}

#[derive(Debug, Clone, Serialize)]
struct DoctorCheck {
    id: &'static str,
    status: &'static str, // "ok" | "note" | "fail"
    reason_code: &'static str,
    message: String,
    fix: String,
    details: Value,
}

fn check_sqlite_index(vault: &Path, zh: bool) -> DoctorCheck {
    let db_p = index::cache_path(vault);
    if !db_p.is_file() {
        return DoctorCheck {
            id: "sqlite_index",
            status: "note",
            reason_code: "INDEX_NOT_BUILT",
            message: if zh { "索引：尚未建缓存（首次查询将自动构建）".into() } else { "index: cache not built yet (builds on first lookup)".into() },
            fix: String::new(),
            details: json!({"path": db_p.display().to_string(), "exists": false}),
        };
    }
    let Ok(con) = Connection::open_with_flags(&db_p, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return DoctorCheck {
            id: "sqlite_index",
            status: "fail",
            reason_code: "SQLITE_OPEN_FAILED",
            message: if zh { "索引：无法以只读方式打开缓存数据库".into() } else { "index: failed to open sqlite cache read-only".into() },
            fix: "lmemory recall --rebuild".into(),
            details: json!({"path": db_p.display().to_string()}),
        };
    };
    let qc: String = con.query_row("PRAGMA quick_check(1)", [], |r| r.get(0)).unwrap_or_else(|_| "error".into());
    let schema: String = con.query_row("SELECT v FROM meta WHERE k = 'schema'", [], |r| r.get(0)).unwrap_or_default();
    let docs: i64 = con.query_row("SELECT COUNT(*) FROM docs_meta", [], |r| r.get(0)).unwrap_or(0);
    let embed_dirty: String = con.query_row("SELECT v FROM meta WHERE k = 'embed_dirty'", [], |r| r.get(0)).unwrap_or_default();
    let vector_profile: String = con.query_row("SELECT v FROM meta WHERE k = 'vector_profile'", [], |r| r.get(0)).unwrap_or_default();
    let details = json!({
        "path": db_p.display().to_string(),
        "quick_check": qc,
        "schema": schema,
        "docs": docs,
        "embed_dirty": embed_dirty == "1",
        "vector_profile": vector_profile,
    });
    if qc != "ok" {
        return DoctorCheck {
            id: "sqlite_index",
            status: "fail",
            reason_code: "SQLITE_INTEGRITY_FAILED",
            message: if zh { format!("索引：数据库完整性检查失败（{qc}）") } else { format!("index: sqlite quick_check failed ({qc})") },
            fix: "lmemory recall --rebuild".into(),
            details,
        };
    }
    if schema != index::SCHEMA_VERSION {
        return DoctorCheck {
            id: "sqlite_index",
            status: "note",
            reason_code: "SCHEMA_VERSION_MISMATCH",
            message: if zh { format!("索引：缓存版本为 {schema}（期望 {}），下次查询将重建", index::SCHEMA_VERSION) } else { format!("index: schema {schema} (expected {}), will rebuild on next query", index::SCHEMA_VERSION) },
            fix: "lmemory recall --rebuild".into(),
            details,
        };
    }
    if embed_dirty == "1" && env_flag_on("LMEMORY_EMBED", true) {
        return DoctorCheck {
            id: "sqlite_index",
            status: "note",
            reason_code: "EMBED_DIRTY_BACKLOG",
            message: if zh { format!("索引：{schema}，{docs} 页，完整性正常（有待补向量队列）") } else { format!("index: {schema}, {docs} pages, integrity ok (embedding backlog pending)") },
            fix: "lmemory recall --rebuild".into(),
            details,
        };
    }
    if env_flag_on("LMEMORY_EMBED", true)
        && crate::embed::model_tag() == crate::embed::DEFAULT_MODEL_ID
        && !crate::embed::align_questions()
        && !crate::embed::remote_embedding_configured()
        && vector_profile != index::ask_profile()
    {
        return DoctorCheck {
            id: "sqlite_index",
            status: "note",
            reason_code: "EMBED_DIRTY_BACKLOG",
            message: if zh { format!("索引：{schema}，{docs} 页，完整性正常（待补齐独立问句向量，当前 {vector_profile}）") } else { format!("index: {schema}, {docs} pages, integrity ok (ask vectors pending, current {vector_profile})") },
            fix: "lmemory recall --stats".into(),
            details,
        };
    }
    DoctorCheck {
        id: "sqlite_index",
        status: "ok",
        reason_code: "OK",
        message: if zh { format!("索引：{schema}，{docs} 页，完整性正常") } else { format!("index: {schema}, {docs} pages, integrity ok") },
        fix: String::new(),
        details,
    }
}

fn dir_has_onnx_model(dir: &Path) -> bool {
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue; };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("onnx") {
                return true;
            }
            if depth < 4 && p.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
                stack.push((p, depth + 1));
            }
        }
    }
    false
}

fn check_embedding_runtime(zh: bool) -> DoctorCheck {
    let enabled = env_flag_on("LMEMORY_EMBED", true);
    let model_dir = crate::embed::model_cache_dir();
    let mut cached_models = 0usize;
    if let Ok(rd) = fs::read_dir(&model_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && !e.file_name().to_string_lossy().starts_with('.') && dir_has_onnx_model(&p) {
                cached_models += 1;
            }
        }
    }
    let details = json!({
        "enabled": enabled,
        "model_dir": model_dir.display().to_string(),
        "cached_models": cached_models,
    });
    if !enabled {
        return DoctorCheck {
            id: "embedding_runtime",
            status: "note",
            reason_code: "EMBED_DISABLED",
            message: if zh { "本地向量：已关闭（当前使用纯词法召回）".into() } else { "local embeddings: disabled (lexical mode active)".into() },
            fix: String::new(),
            details,
        };
    }
    if cached_models == 0 {
        return DoctorCheck {
            id: "embedding_runtime",
            status: "note",
            reason_code: "EMBED_MODEL_MISSING",
            message: if zh { "本地向量：已开启但模型目录暂无本地 ONNX 文件（首次查询将自动下载或降级词法）".into() } else { "local embeddings: enabled but no local ONNX model files found (will download on first run or fall back to lexical)".into() },
            fix: String::new(),
            details,
        };
    }
    DoctorCheck {
        id: "embedding_runtime",
        status: "ok",
        reason_code: "OK",
        message: if zh { format!("本地向量：已开启（缓存目录已就绪 {cached_models} 套模型）") } else { format!("local embeddings: enabled ({cached_models} cached model dir(s))") },
        fix: String::new(),
        details,
    }
}

#[cfg(unix)]
fn check_shared_mcp_bridge(home: &Path, zh: bool) -> Option<DoctorCheck> {
    use std::io::{BufRead, Write};
    use std::os::unix::{fs::{FileTypeExt, MetadataExt}, net::UnixStream};
    use std::time::Duration;

    let sock = env::var_os("LMEMORY_SHARED_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share/lmemory-shared/mcp.sock"));
    let meta = fs::symlink_metadata(&sock).ok()?;
    let dir_meta = sock.parent().and_then(|p| fs::symlink_metadata(p).ok());
    let unsafe_perms = !meta.file_type().is_socket()
        || (meta.mode() & 0o077) != 0
        || dir_meta.as_ref().is_some_and(|d| (d.mode() & 0o077) != 0);
    if unsafe_perms {
        return Some(DoctorCheck {
            id: "shared_mcp_bridge",
            status: "fail",
            reason_code: "SOCKET_PERMS_UNSAFE",
            message: if zh { format!("共享服务：套接字权限过宽（{}）", sock.display()) } else { format!("shared mcp bridge: unsafe socket permissions ({})", sock.display()) },
            fix: format!("chmod 700 \"{}\" && chmod 600 \"{}\"", sock.parent().unwrap_or(home).display(), sock.display()),
            details: json!({"socket": sock.display().to_string(), "mode": format!("{:o}", meta.mode() & 0o777)}),
        });
    }
    let probe = (|| -> Option<Value> {
        let mut s = UnixStream::connect(&sock).ok()?;
        let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
        writeln!(s, "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"lmemory/bridgeStatus\"}}").ok()?;
        let mut line = String::new();
        std::io::BufReader::new(s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    })();
    let Some(resp) = probe else {
        return Some(DoctorCheck {
            id: "shared_mcp_bridge",
            status: "note",
            reason_code: "SHARED_BRIDGE_UNREACHABLE",
            message: if zh { "共享服务：套接字存在但探活无响应".into() } else { "shared mcp bridge: socket present but unreachable".into() },
            fix: String::new(),
            details: json!({"socket": sock.display().to_string(), "reachable": false}),
        });
    };
    let live_sha = resp.pointer("/result/sha256").and_then(Value::as_str).unwrap_or("").to_string();
    let bin_path = home.join(".local/bin/lmemory");
    let disk_sha = fs::read(&bin_path).ok().map(|b| crate::config::sha256_hex(&b)).unwrap_or_default();
    let details = json!({
        "socket": sock.display().to_string(),
        "reachable": true,
        "pid": resp.pointer("/result/pid").cloned().unwrap_or(Value::Null),
        "worker_sha256": live_sha,
        "installed_sha256": disk_sha,
    });
    if !live_sha.is_empty() && !disk_sha.is_empty() && live_sha != disk_sha {
        return Some(DoctorCheck {
            id: "shared_mcp_bridge",
            status: "note",
            reason_code: "SHARED_BRIDGE_STALE",
            message: if zh { "共享服务：运行中进程与本机已安装版本哈希不一致".into() } else { "shared mcp bridge: running worker binary hash differs from installed binary".into() },
            fix: String::new(),
            details,
        });
    }
    Some(DoctorCheck {
        id: "shared_mcp_bridge",
        status: "ok",
        reason_code: "OK",
        message: if zh { "共享服务：本地共享套接字运行正常".into() } else { "shared mcp bridge: local socket healthy".into() },
        fix: String::new(),
        details,
    })
}

#[cfg(not(unix))]
fn check_shared_mcp_bridge(_home: &Path, _zh: bool) -> Option<DoctorCheck> { None }

fn collect_managed_hook_scripts(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            if s.contains("lmemory_capture.py") || s.contains("lmemory-agy.py") {
                for tok in s.split_whitespace() {
                    let clean = tok.trim_matches(&['"', '\''][..]);
                    if clean.ends_with("lmemory_capture.py") || clean.ends_with("lmemory-agy.py") {
                        out.push(clean.to_string());
                    }
                }
            }
        }
        Value::Array(arr) => for it in arr { collect_managed_hook_scripts(it, out); },
        Value::Object(map) => {
            if let Some(cmd) = map.get("command").and_then(Value::as_str) {
                // Native installers register the binary directly, including
                // quoted paths and an optional leading env assignment.
                static BIN: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(||
                    regex::Regex::new(r#"(?i)(?:^|\s)("[^"]*[/\\]lmemory(?:\.exe)?"|'[^']*[/\\]lmemory(?:\.exe)?'|(?:\S+[/\\])?lmemory(?:\.exe)?)\s+(?:--vault\s+(?:"[^"]+"|'[^']+'|\S+)\s+)?(?:capture|agy-hook)\s"#).unwrap());
                if let Some(c) = BIN.captures(cmd) {
                    out.push(c[1].trim_matches(['\'', '"']).to_string());
                }
            }
            for val in map.values() { collect_managed_hook_scripts(val, out); }
        }
        _ => {}
    }
}

mod hooks;

fn check_host_hooks(home: &Path, zh: bool) -> DoctorCheck {
    let codex_home = env::var("CODEX_HOME").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".codex"));
    let t3_base = env::var("T3_DATA_DIR").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| home.join(".t3")).join("userdata/providers/antigravity");
    let mut cfg_paths = vec![
        codex_home.join("hooks.json"),
        home.join(".cursor/hooks.json"),
        home.join(".gemini/config/hooks.json"),
        home.join(".claude/settings.json"),
    ];
    let mut agy_scripts = vec![home.join(".gemini/config/hooks/lmemory-agy.py")];
    if let Ok(rd) = fs::read_dir(&t3_base) {
        let mut dirs: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for d in dirs {
            cfg_paths.push(d.join("config/hooks.json"));
            agy_scripts.push(d.join("config/hooks/lmemory-agy.py"));
        }
    }

    let mut managed = 0usize;
    let mut missing_scripts: Vec<String> = Vec::new();
    let mut missing_stop_arg: Vec<String> = Vec::new();
    for cfg_p in &cfg_paths {
        let Ok(raw) = fs::read_to_string(cfg_p) else { continue; };
        let mut scripts = Vec::new();
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            collect_managed_hook_scripts(&val, &mut scripts);
        }
        if !scripts.is_empty() || raw.contains("lmemory_capture") || raw.contains("lmemory-agy") || raw.contains("lmemory@lmemory") || (raw.contains("lmemory") && (raw.contains(" capture ") || raw.contains(" agy-hook "))) {
            managed += 1;
            for sp in scripts {
                let p = expand_tilde(&sp);
                if p.is_absolute() && !p.is_file() && !missing_scripts.contains(&sp) {
                    missing_scripts.push(sp);
                }
            }
        }
    }
    for agy_hook in agy_scripts {
        if agy_hook.is_file() {
            if let Ok(src) = fs::read_to_string(&agy_hook) {
                if src.contains("\"import-bg\", tpath, cid, cwd]") && !src.contains("\"import-bg\", tpath, cid, cwd, \"stop\"]") {
                    missing_stop_arg.push(agy_hook.display().to_string());
                }
            }
        }
    }
    let codex_cfg = codex_home.join("hooks.json");
    let codex = fs::read_to_string(&codex_cfg).ok().filter(|raw| raw.contains("lmemory") && raw.contains("capture"))
        .map(|_| hooks::inspect(&codex_cfg).unwrap_or_else(|error| json!({"unavailable":error})));
    let details = json!({
        "codex": codex,
        "managed_configs": managed,
        "missing_scripts": missing_scripts,
        "missing_stop_arg": missing_stop_arg,
    });
    if !missing_scripts.is_empty() {
        return DoctorCheck {
            id: "host_hooks",
            status: "note",
            reason_code: "HOST_HOOK_SCRIPT_MISSING",
            message: if zh { format!("宿主钩子：检测到 {} 个钩子引用的脚本不存在", missing_scripts.len()) } else { format!("host hooks: {} referenced hook script(s) missing on disk", missing_scripts.len()) },
            fix: String::new(),
            details,
        };
    }
    if !missing_stop_arg.is_empty() {
        return DoctorCheck {
            id: "host_hooks",
            status: "note",
            reason_code: "AGY_HOOK_MISSING_STOP_ARG",
            message: if zh { "宿主钩子：检测到旧版 Antigravity 钩子漏传 stop 参数".into() } else { "host hooks: outdated Antigravity hook missing stop arg".into() },
            fix: String::new(),
            details,
        };
    }
    if let Some(states) = codex {
        if ["sessionStart","userPromptSubmit","stop","sessionEnd"].iter().any(|k| states[*k] != "trusted") {
            return DoctorCheck { id:"host_hooks",status:"note",reason_code:"CODEX_HOOKS_NEED_REVIEW",
                message: if zh {format!("Codex 采集未确认，请用 /hooks 核对运行状态 {states}")}
                    else {format!("Codex capture unverified. Review /hooks {states}")},
                fix:"codex /hooks".into(), details };
        }
    }
    if managed == 0 {
        return DoctorCheck {
            id: "host_hooks",
            status: "note",
            reason_code: "NO_HOST_HOOKS",
            message: if zh { "宿主钩子：未检测到已安装的宿主生命周期钩子".into() } else { "host hooks: none detected".into() },
            fix: String::new(),
            details,
        };
    }
    DoctorCheck {
        id: "host_hooks",
        status: "ok",
        reason_code: "OK",
        message: if zh { format!("宿主钩子：已检测到 {managed} 处受管配置，状态正常") } else { format!("host hooks: {managed} managed config(s) verified") },
        fix: String::new(),
        details,
    }
}

fn has_percent_escape(name: &str) -> bool {
    let b = name.as_bytes();
    b.windows(3).any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
        || (name.len() >= 12 && b.windows(2).last().is_some_and(|w| w[0] == b'%' && w[1].is_ascii_hexdigit()))
}

fn check_nightly_health(vault: &Path, hmeta: &BTreeMap<String, String>, job_installed: bool, zh: bool) -> DoctorCheck {
    let timing = crate::nightly::maintenance_status(vault, hmeta, false);
    let open = crate::nightly::open_receipts(vault);
    let open_steps = open.as_object().map_or(0, |m| m.len());
    let open_inputs: usize = open.as_object().map_or(0, |m| {
        m.values().map(|v| v["inputs"].as_u64().unwrap_or(1) as usize).sum()
    });
    let state = timing["state"].as_str().unwrap_or("unknown");
    let last_ok_at = timing["last_ok_at"].as_str().unwrap_or("");
    let now_naive = Local::now().naive_local();
    let fallback_attempt = ["nightly_started_at", "nightly_at", "daily_seal_at"]
        .into_iter()
        .find_map(|k| hmeta.get(k).map(String::as_str).filter(|s| !s.is_empty()))
        .unwrap_or("");
    let ref_ts = if !last_ok_at.is_empty() { last_ok_at } else { fallback_attempt };
    let stale_nightly_hours = NaiveDateTime::parse_from_str(ref_ts, "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|dt| (now_naive - dt).num_hours());
    let seal_status = hmeta.get("daily_seal_status").map(String::as_str).unwrap_or("");
    let seal_last_ok = hmeta.get("daily_seal_last_ok").map(String::as_str).unwrap_or("");
    let stale_seal_days = NaiveDate::parse_from_str(seal_last_ok, "%Y-%m-%d")
        .ok()
        .map(|d| (crate::ops::effective_today() - d).num_days());
    let active_schedule = job_installed || hmeta.get("lamp").map(String::as_str) == Some("running");
    let details = json!({
        "state": state,
        "last_ok_at": last_ok_at,
        "stale_nightly_hours": stale_nightly_hours,
        "daily_seal_status": seal_status,
        "daily_seal_last_ok": seal_last_ok,
        "stale_seal_days": stale_seal_days,
        "open_receipt_steps": open_steps,
        "open_receipt_inputs": open_inputs,
        "open_receipts": open,
    });
    if matches!(state, "failed" | "interrupted" | "degraded") || seal_status == "failed" {
        return DoctorCheck {
            id: "nightly_health",
            status: "fail",
            reason_code: "NIGHTLY_FAILED",
            message: if zh {
                format!("夜间维护健康：异常（nightly={state}，封账={seal_status}，上次成功={}，未决回执={open_inputs}）", if last_ok_at.is_empty() { "未知" } else { last_ok_at })
            } else {
                format!("nightly health: failed (nightly={state}, seal={seal_status}, last_ok={}, open_receipts={open_inputs})", if last_ok_at.is_empty() { "unknown" } else { last_ok_at })
            },
            fix: "lmemory nightly --status".into(),
            details,
        };
    }
    if open_steps > 0 {
        return DoctorCheck {
            id: "nightly_health",
            status: "fail",
            reason_code: "OPEN_RECEIPTS",
            message: if zh {
                format!("夜间维护健康：存在未决回执积压（{open_steps} 个步骤，共 {open_inputs} 项）")
            } else {
                format!("nightly health: {open_inputs} open receipt(s) across {open_steps} step(s)")
            },
            fix: "lmemory nightly --status".into(),
            details,
        };
    }
    let nightly_lag = stale_nightly_hours.is_some_and(|h| h > 48);
    let seal_lag = stale_seal_days.is_some_and(|d| d > 2);
    if active_schedule && (nightly_lag || seal_lag) {
        return DoctorCheck {
            id: "nightly_health",
            status: "fail",
            reason_code: "NIGHTLY_STALE",
            message: if zh {
                format!("夜间维护健康：超过 48 小时未成功完成（上次维护={}，上次封账={}）", if last_ok_at.is_empty() { "未知" } else { last_ok_at }, if seal_last_ok.is_empty() { "未知" } else { seal_last_ok })
            } else {
                format!("nightly health: stale >48h (last_ok={}, seal_last_ok={})", if last_ok_at.is_empty() { "unknown" } else { last_ok_at }, if seal_last_ok.is_empty() { "unknown" } else { seal_last_ok })
            },
            fix: "lmemory daily-evolution --dry-run".into(),
            details,
        };
    }
    if hmeta.is_empty() && !active_schedule {
        return DoctorCheck {
            id: "nightly_health",
            status: "note",
            reason_code: "NIGHTLY_NOT_RUN",
            message: if zh { "夜间维护健康：尚无运行记录".into() } else { "nightly health: no run recorded yet".into() },
            fix: String::new(),
            details,
        };
    }
    DoctorCheck {
        id: "nightly_health",
        status: "ok",
        reason_code: "OK",
        message: if zh {
            format!("夜间维护健康：正常（状态 {state}，未决回执 0 项）")
        } else {
            format!("nightly health: ok (state={state}, open_receipts=0)")
        },
        fix: String::new(),
        details,
    }
}

fn check_guardrail_hygiene(vault: &Path, zh: bool) -> DoctorCheck {
    let g_root = zones::path(vault, &zones::guardrails_rel(vault));
    let today = crate::ops::effective_today().to_string();
    let mut percent_dirs = Vec::new();
    let mut unscoped_active = 0usize;
    let mut hidden_active_rules = 0usize;
    let mut hidden_active_reasons: BTreeMap<String, usize> = BTreeMap::new();
    if g_root.is_dir() {
        for f in WalkDir::new(&g_root).into_iter().flatten() {
            if !f.file_type().is_file() || f.path().extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(f.path()) {
                let meta = split_frontmatter(&raw).0;
                let st_ok = meta.get("status").is_none_or(|s| s.trim().is_empty() || s.trim().eq_ignore_ascii_case("active"));
                if meta.get("type").map(String::as_str) == Some("guardrail") && st_ok && in_force(&meta, &today) {
                    if let Some(reason) = crate::import::privacy::hidden_page_reason(vault, &meta, &raw) {
                        hidden_active_rules += 1;
                        *hidden_active_reasons.entry(reason.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    for sub in ["项目", "Projects"] {
        let pdir = g_root.join(sub);
        if !pdir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&pdir).ok().into_iter().flatten().flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if has_percent_escape(&name) && !percent_dirs.contains(&name) {
                percent_dirs.push(name.clone());
            }
            if matches!(name.as_str(), "未归类" | "unscoped") {
                for f in WalkDir::new(&path).into_iter().flatten() {
                    if f.file_type().is_file() && f.path().extension().and_then(|s| s.to_str()) == Some("md") {
                        if let Ok(raw) = fs::read_to_string(f.path()) {
                            let meta = split_frontmatter(&raw).0;
                            if in_force(&meta, &today) {
                                unscoped_active += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    percent_dirs.sort();
    let review_dir = vault_state_dir(vault).join("rule-review");
    let mut pending_reviews = 0usize;
    let mut conflict_reviews = 0usize;
    if review_dir.is_dir() {
        for f in WalkDir::new(&review_dir).into_iter().flatten() {
            if f.file_type().is_file() && f.path().extension().and_then(|s| s.to_str()) == Some("json") {
                pending_reviews += 1;
                let fname = f.file_name().to_string_lossy();
                let in_intent = f.path().parent().and_then(|p| p.file_name()).is_some_and(|n| n == "intent");
                if !in_intent && !fname.starts_with("unscoped-")
                    && fs::read_to_string(f.path()).ok().is_some_and(|s| s.contains("\"conflict\""))
                {
                    conflict_reviews += 1;
                }
            }
        }
    }
    let details = json!({
        "percent_encoded_dirs": percent_dirs,
        "unscoped_active_rules": unscoped_active,
        "pending_rule_reviews": pending_reviews,
        "conflict_rule_reviews": conflict_reviews,
        "hidden_active_rules": hidden_active_rules,
        "hidden_active_reasons": hidden_active_reasons,
    });
    if !percent_dirs.is_empty() || unscoped_active > 0 {
        return DoctorCheck {
            id: "guardrail_hygiene",
            status: "fail",
            reason_code: "MISFILED_GUARDRAILS",
            message: if zh {
                format!("防错规则卫生：发现 {} 个 URL 编码错位目录、{} 条未归类活跃规则", percent_dirs.len(), unscoped_active)
            } else {
                format!("guardrail hygiene: {} percent-encoded dir(s), {} unscoped active rule(s)", percent_dirs.len(), unscoped_active)
            },
            fix: "lmemory checkup --dry-run".into(),
            details,
        };
    }
    if hidden_active_rules > 0 {
        let mut msg = if zh {
            format!("防错规则卫生：有 {hidden_active_rules} 条 active 规则被隐私/证据门禁隐藏（原因：{hidden_active_reasons:?}）")
        } else {
            format!("guardrail hygiene: {hidden_active_rules} active guardrail(s) hidden by privacy/evidence gates ({hidden_active_reasons:?})")
        };
        if conflict_reviews > 0 || pending_reviews > 500 {
            if zh {
                msg.push_str(&format!("；另存在待审积压（冲突 {conflict_reviews} 条，共 {pending_reviews} 条）"));
            } else {
                msg.push_str(&format!("; also review backlog ({conflict_reviews} conflict(s), {pending_reviews} pending)"));
            }
        }
        return DoctorCheck {
            id: "guardrail_hygiene",
            status: "note",
            reason_code: "HIDDEN_ACTIVE_GUARDRAILS",
            message: msg,
            fix: if zh {
                "运行 lmemory doctor --json 查看 hidden_active_reasons，并核对受限规则的出处摘录与隐私状态".into()
            } else {
                "Run `lmemory doctor --json` for hidden_active_reasons and inspect the cited excerpts and privacy state".into()
            },
            details,
        };
    }
    if conflict_reviews > 0 || pending_reviews > 500 {
        return DoctorCheck {
            id: "guardrail_hygiene",
            status: "note",
            reason_code: "GUARDRAIL_REVIEW_BACKLOG",
            message: if zh {
                format!("防错规则卫生：存在待审规则积压（冲突候选 {conflict_reviews} 条，待审候选共 {pending_reviews} 条）")
            } else {
                format!("guardrail hygiene: review backlog ({conflict_reviews} conflict(s), {pending_reviews} pending total)")
            },
            fix: "lmemory guardrails list".into(),
            details,
        };
    }
    DoctorCheck {
        id: "guardrail_hygiene",
        status: "ok",
        reason_code: "OK",
        message: if zh {
            format!("防错规则卫生：正常（0 个乱码目录，0 条未归类活跃规则，待审候选 {pending_reviews} 条）")
        } else {
            format!("guardrail hygiene: ok (0 percent-encoded dirs, 0 unscoped active rules, {pending_reviews} pending review(s))")
        },
        fix: String::new(),
        details,
    }
}

fn check_backup_health(zh: bool) -> DoctorCheck {
    let st = crate::ops::backup_status_json();
    if st["backup"].as_str() != Some("on") {
        return DoctorCheck {
            id: "backup_health",
            status: "note",
            reason_code: "BACKUP_OFF",
            message: if zh { "加密备份：未开启".into() } else { "encrypted backup: off".into() },
            fix: "lmemory backup init --dir <folder>".into(),
            details: st,
        };
    }
    let last_good = st["last_good"].as_str().unwrap_or("never");
    let archives = st["archives"].as_u64().unwrap_or(0);
    let host_action = st["host_action"].as_str().map(|s| s.replace(['\r', '\n'], " ").trim().to_string()).unwrap_or_default();
    if host_action.is_empty() {
        return DoctorCheck {
            id: "backup_health",
            status: "ok",
            reason_code: "OK",
            message: if zh { format!("加密备份：正常（最近验证 {last_good}，共 {archives} 个归档）") } else { format!("encrypted backup: ok (last good {last_good}, {archives} archive(s))") },
            fix: String::new(),
            details: st,
        };
    }
    DoctorCheck {
        id: "backup_health",
        status: "note",
        reason_code: "BACKUP_ATTENTION",
        message: if zh { format!("加密备份：需要关注（{host_action}）") } else { format!("encrypted backup: needs attention ({host_action})") },
        fix: "lmemory backup status".into(),
        details: st,
    }
}

pub fn cli_doctor(vault_opt: Option<&Path>, as_json: bool) -> i32 {
    let home = home_dir();
    let vault = vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None));
    let zh = vault.as_ref().filter(|v| v.is_dir()).is_some_and(|v| zones::lang(v) == "zh");
    let t = |zh_s: String, en_s: String| if zh { zh_s } else { en_s };
    let boot = bootstrap_hint();
    let mut checks: Vec<DoctorCheck> = Vec::new();
    let push = |list: &mut Vec<DoctorCheck>, id: &'static str, status: &'static str, reason_code: &'static str, message: String, fix: String, details: Value| {
        list.push(DoctorCheck { id, status, reason_code, message, fix, details });
    };

    match vault {
        None => push(&mut checks, "vault", "fail", "VAULT_NOT_RECORDED", t(format!("记忆文件夹：没有记录。修复：{boot}"), format!("memory folder: none recorded. Fix: {boot}")), boot.clone(), json!({})),
        Some(ref v) if !v.is_dir() => push(&mut checks, "vault", "fail", "VAULT_MISSING", t(format!("记忆文件夹：{} 不存在。修复：{boot} --vault <文件夹>", v.display()), format!("memory folder: {} does not exist. Fix: {boot} --vault <folder>", v.display())), format!("{boot} --vault <folder>"), json!({"vault": v.display().to_string()})),
        Some(ref v) => {
            let v_en = zones::lang(v) == "en";
            push(&mut checks, "vault", "ok", "OK", t(format!("记忆文件夹：{}（{}）", v.display(), if v_en { "英文名字" } else { "默认的中文名字" }), format!("memory folder: {} ({})", v.display(), if v_en { "English names" } else { "default names" })), String::new(), json!({"vault": v.display().to_string(), "lang": if v_en { "en" } else { "zh" }}));
            let home_page = zones::path(v, "Agent第二大脑.md");
            if !home_page.is_file() {
                push(&mut checks, "home_page", "fail", "HOME_PAGE_MISSING", t(format!("首页不见了：{}。修复：{boot} --vault \"{}\"", home_page.display(), v.display()), format!("home page missing: {}. Fix: {boot} --vault \"{}\"", home_page.display(), v.display())), format!("{boot} --vault \"{}\"", v.display()), json!({"path": home_page.display().to_string()}));
            }
            // Run read-only SQLite integrity inspection BEFORE lookup so corruption is reported rather than masked.
            let idx_chk = check_sqlite_index(v, zh);
            let can_open_ro = idx_chk.status == "ok" || idx_chk.reason_code == "EMBED_DIRTY_BACKLOG";
            checks.push(idx_chk);

            // Keep doctor strictly read-only: use read-only existing cache when healthy, or in-memory preview snapshot otherwise.
            let t0 = Instant::now();
            let outcome = without_query_log(|| {
                let con_res = if can_open_ro {
                    Connection::open_with_flags(&index::cache_path(v), OpenFlags::SQLITE_OPEN_READ_ONLY)
                } else {
                    index::preview_snapshot(v)
                };
                con_res
                    .map_err(|e| e.to_string())
                    .and_then(|mut c| route::execute_route_lexical(v, &mut c, "search", "home", false))
            });
            let took = t0.elapsed().as_secs_f64();
            match outcome {
                Ok(rcp) => {
                    let (refused, page) = parse_lookup_receipt(&rcp, v);
                    if !page.is_empty() {
                        push(&mut checks, "lookup", "ok", "OK", t(format!("查询：{took:.2} 秒答出，出处 {page}"), format!("lookup: answered in {took:.2} s from {page}")), String::new(), json!({"seconds": (took * 1000.0).round() / 1000.0, "page": page}));
                    } else if refused {
                        push(&mut checks, "lookup", "ok", "OK", t(format!("查询：{took:.2} 秒答出（库里没有）"), format!("lookup: answered in {took:.2} s (not in memory)")), String::new(), json!({"seconds": (took * 1000.0).round() / 1000.0, "refused": true}));
                    } else {
                        push(&mut checks, "lookup", "fail", "LOOKUP_NO_RECEIPT", t(format!("查询：无回执。修复：{boot}"), format!("lookup: no receipt. Fix: {boot}")), boot.clone(), json!({}));
                    }
                }
                Err(e) => push(&mut checks, "lookup", "fail", "LOOKUP_ERROR", t(format!("查询出错：{e}"), format!("lookup failed: {e}")), String::new(), json!({"error": e})),
            }

            let alias_p = zones::path(v, "90 系统文件/canonical_sources.psv");
            if alias_p.is_file() {
                push(&mut checks, "alias_table", "ok", "OK", t(format!("别名表：{}", alias_p.display()), format!("alias table: {}", alias_p.display())), String::new(), json!({"path": alias_p.display().to_string()}));
            } else {
                push(&mut checks, "alias_table", "note", "ALIAS_SAMPLE_USED", t(format!("别名表：使用样例表。修复：{boot} --vault \"{}\"", v.display()), format!("alias table: sample used. Fix: {boot} --vault \"{}\"", v.display())), format!("{boot} --vault \"{}\"", v.display()), json!({}));
            }

            let hmeta = fs::read_to_string(zones::path(v, "90 系统文件/自动化/日更健康.md")).ok().map(|s| split_frontmatter(&s).0).unwrap_or_default();
            let kf = keys_file();
            if hmeta.get("self_evolution_key").map(String::as_str) == Some("present") || has_usable_keys_file(&kf) {
                push(&mut checks,"model_lane","ok","OK",t("找到模型配置记录，未测试网络与凭据有效性".into(),"Model configuration found. Credentials and network have not been tested.".into()),String::new(),json!({"connected": true,"probed":false}));
            } else {
                push(&mut checks, "model_lane", "note", "NO_EXTERNAL_KEY", t(format!("模型：未配置外部 key（本地语义向量/词法召回照常）；可登录 CLI 或配置 {}", kf.display()), format!("model: no external key (local embeddings/lexical still active); configure {}", kf.display())), String::new(), json!({"connected": false, "keys_file": kf.display().to_string()}));
            }
            let info=crate::import::live::status(v);
            let needs_review=["unknown","invalid","received","prior_unknown","prior_received","retry"].iter().any(|k|info["queue"][*k].as_u64().unwrap_or(0)>0);
            push(&mut checks,"live_capture",if needs_review{"note"}else{"ok"},if needs_review{"CAPTURE_REVIEW"}else{"OK"},
                 t(format!("会话归档队列 {}",info["queue"]),format!("Capture queue {}",info["queue"])),
                 if needs_review{"lmemory capture status".into()}else{String::new()},info);
            match crate::import::admission::daily_usage(){
                Ok(info)=>{
                    let held=info["unresolved"].as_u64().unwrap_or(0)>0;
                    let paused=info["api"]["remaining"].as_u64().unwrap_or(0)==0;
                    let issue=if held{"BUDGET_HELD"}else if paused{"API_BUDGET_PAUSED"}else{"OK"};
                    let limit=info["api"]["limit"].as_u64().map(|n|n.to_string()).unwrap_or_else(||"–".into());
                    let msg=format!("API {}/{limit} · CLI {}/{} · {} {}",info["api"]["occupied"],info["cli"]["occupied"],info["cli"]["limit"],if zh{"未决"}else{"unresolved"},info["unresolved"]);
                    let fix=if held{t("先核对未决回执，保留原预算占用".into(),"Reconcile pending receipts before retrying.".into())}
                        else if paused{t("API 暂停发送，检查 LMEMORY_API_MAX 和当日占用".into(),"API submissions paused. Check LMEMORY_API_MAX and daily usage.".into())}else{String::new()};
                    push(&mut checks,"model_budget",if held||paused{"note"}else{"ok"},issue,msg,fix,info);
                }
                Err(_)=>push(&mut checks,"model_budget","fail","BUDGET_UNREADABLE",t("无法核实今日模型额度".into(),"Cannot verify daily model usage".into()),t("核对 model-usage 与 host-calls.jsonl，保留原账本".into(),"Inspect model-usage and host-calls.jsonl. Preserve the ledger.".into()),json!({})),
            }
            checks.push(check_embedding_runtime(zh));
            let kbs = kb::declared(v);
            if !kbs.is_empty() {
                push(&mut checks, "knowledge_base", "ok", "OK", t(format!("知识库：{}", kbs.join(", ")), format!("knowledge base: {}", kbs.join(", "))), String::new(), json!({"folders": kbs}));
            }
            for sug in kb::suggest_folders(v, 3) {
                push(&mut checks, "kb_suggestion", "note", "KB_SUGGESTED", t(format!("知识库建议：{}（{} 页），声明：lmemory kb add \"{}\"", sug.folder, sug.pages, sug.folder), format!("kb suggestion: {} ({} pages) -> lmemory kb add \"{}\"", sug.folder, sug.pages, sug.folder)), format!("lmemory kb add \"{}\"", sug.folder), json!({"folder": sug.folder, "pages": sug.pages}));
            }
            let job = nightly_installed(&home);
            let lamp = hmeta.get("lamp").map(String::as_str).unwrap_or("");
            if job {
                push(&mut checks, "nightly_job", "ok", "OK", t("夜间任务：已装".into(), "nightly job: installed".into()), String::new(), json!({"installed": true}));
            } else if lamp == "running" {
                push(&mut checks, "nightly_job", "fail", "NIGHTLY_MISSING", t("夜间任务：健康页显示运行中，但系统没有任务。请核对原计划。".into(), "nightly job: missing; verify the previous schedule".into()), "lmemory nightly --status".into(), json!({"installed": false, "lamp": lamp}));
            } else {
                push(&mut checks, "nightly_job", "note", "NIGHTLY_NOT_INSTALLED", t("夜间任务：未启用。可先预览每日维护。".into(), "nightly job: not installed. Preview maintenance first.".into()), "lmemory daily-evolution --dry-run".into(), json!({"installed": false}));
            }
            checks.push(check_nightly_health(v, &hmeta, job, zh));
            checks.push(check_guardrail_hygiene(v, zh));
            checks.push(check_backup_health(zh));
        }
    }

    if let Some(bridge) = check_shared_mcp_bridge(&home, zh) {
        checks.push(bridge);
    }
    checks.push(check_host_hooks(&home, zh));

    let d_cfg = env::var("LMEMORY_CLAUDE_DESKTOP_CONFIG").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| claude_desktop_dir(&home).join("claude_desktop_config.json"));
    if d_cfg.parent().is_some_and(Path::is_dir) || d_cfg.exists() {
        if has_mcp_lmemory(&d_cfg) {
            push(&mut checks, "claude_desktop", "ok", "OK", t(format!("桌面客户端 Claude Desktop：{}", d_cfg.display()), format!("Claude Desktop: {}", d_cfg.display())), String::new(), json!({"path": d_cfg.display().to_string()}));
        } else {
            push(&mut checks, "claude_desktop", "note", "CLAUDE_DESKTOP_UNCONFIGURED", t(format!("Claude Desktop：已安装但未配置 Lmemory。修复：{boot} --connect claude-desktop"), format!("Claude Desktop: installed without Lmemory. Fix: {boot} --connect claude-desktop")), format!("{boot} --connect claude-desktop"), json!({"path": d_cfg.display().to_string()}));
        }
    }
    let old_cfgs = legacy_configs(&home);
    if !old_cfgs.is_empty() {
        let link = home.join(".agents/skills").join(LEGACY_SKILL_DIR);
        let works = fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) && link.exists();
        push(&mut checks, "legacy_configs", if works { "note" } else { "fail" }, "LEGACY_PATH_REF", t(format!("旧路径：{} 仍指向 {LEGACY_SKILL_DIR}。修复：{boot}", old_cfgs.join(", ")), format!("old path: {} -> {LEGACY_SKILL_DIR}. Fix: {boot}", old_cfgs.join(", "))), boot.clone(), json!({"files": old_cfgs, "symlink_ok": works}));
    }
    let apps = connected_apps(&home);
    if !apps.is_empty() {
        push(&mut checks, "connected_apps", "ok", "OK", t(format!("已接上：{}", apps.join(", ")), format!("connected: {}", apps.join(", "))), String::new(), json!({"apps": apps}));
    } else {
        push(&mut checks, "connected_apps", "note", "NO_CONNECTED_APPS", t(format!("已接上：无。修复：{boot} --apps claude,codex,cursor,pi"), format!("connected: none. Fix: {boot} --apps claude,codex,cursor,pi")), format!("{boot} --apps claude,codex,cursor,pi"), json!({"apps": []}));
    }

    let ok_cnt = checks.iter().filter(|c| c.status == "ok").count();
    let note_cnt = checks.iter().filter(|c| c.status == "note").count();
    let fail_cnt = checks.iter().filter(|c| c.status == "fail").count();

    if as_json {
        let payload = json!({
            "schema_version": "doctor-v1",
            "sqlite_version": rusqlite::version(),
            "verdict": if fail_cnt > 0 { "fail" } else { "ok" },
            "lang": if zh { "zh" } else { "en" },
            "vault": vault.as_ref().map(|p| p.display().to_string()),
            "summary": { "ok": ok_cnt, "note": note_cnt, "fail": fail_cnt },
            "checks": checks,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return i32::from(fail_cnt > 0);
    }

    let lbl = |st: &'static str| -> &'static str { if st == "fail" { "FAIL" } else { st } };
    let width = checks.iter().map(|c| lbl(c.status).len()).max().unwrap_or(4);
    println!("lmemory doctor · SQLite {}", rusqlite::version());
    for c in &checks { println!("  {:<width$}  {}", lbl(c.status), c.message); }
    if fail_cnt > 0 {
        println!("{}", t(format!("结论：有问题，{fail_cnt} 处"), format!("verdict: NOT OK, {fail_cnt} problem(s)")));
        return 1;
    }
    println!("{}", t(format!("结论：OK{}", if note_cnt > 0 { format!("（{note_cnt} 条提示）") } else { String::new() }), format!("verdict: OK{}", if note_cnt > 0 { format!(" ({note_cnt} note(s))") } else { String::new() })));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_hint_never_suggests_nonexistent_setup_subcommand() {
        let cmd=bootstrap_hint();
        assert!(cmd.ends_with(" repair"));
        assert!(cmd.contains(&env::current_exe().unwrap().to_string_lossy().to_string()));
        assert!(!cmd.contains(" setup"));
    }

    #[test]
    fn reg41_doctor_sqlite_index_detects_missing_dirty_and_corrupted_without_writing() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-reg41-doc-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(41)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let cache = base.join("cache");
        fs::create_dir_all(&vault).unwrap();
        fs::write(vault.join("Agent第二大脑.md"), "---\ntitle: Agent第二大脑\nstatus: active\n---\n\n# Agent第二大脑\n").unwrap();
        _env.set("LMEMORY_CACHE_DIR", cache.to_string_lossy().into_owned());
        _env.set("LMEMORY_STATE_DIR", base.join("state").to_string_lossy().into_owned());
        _env.set("LMEMORY_EMBED", "0");

        // 1) Before index built: reports INDEX_NOT_BUILT without creating cache file.
        let c_miss = check_sqlite_index(&vault, true);
        assert_eq!(c_miss.status, "note");
        assert_eq!(c_miss.reason_code, "INDEX_NOT_BUILT");
        assert!(!index::cache_path(&vault).exists());

        // 2) Built index -> OK (when LMEMORY_EMBED=0, embed_dirty does not warn); with LMEMORY_EMBED=1 & embed_dirty=1 -> EMBED_DIRTY_BACKLOG.
        let mut con = index::connect(&index::cache_path(&vault)).unwrap();
        index::refresh(&vault, &mut con, true).unwrap();
        let c_ok = check_sqlite_index(&vault, false);
        assert_eq!(c_ok.status, "ok");
        assert_eq!(c_ok.reason_code, "OK");
        con.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('embed_dirty', '1')", []).unwrap();
        drop(con);
        _env.set("LMEMORY_EMBED", "1");
        let c_dirty = check_sqlite_index(&vault, true);
        assert_eq!(c_dirty.status, "note");
        assert_eq!(c_dirty.reason_code, "EMBED_DIRTY_BACKLOG");

        // 2b) Cleared embed_dirty without ask vector_profile still flags EMBED_DIRTY_BACKLOG when default local E5 is active.
        let con = rusqlite::Connection::open(index::cache_path(&vault)).unwrap();
        con.execute("DELETE FROM meta WHERE k = 'embed_dirty'", []).unwrap();
        con.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('vector_profile', 'multilingual-e5-small')", []).unwrap();
        drop(con);
        let c_ask_miss = check_sqlite_index(&vault, true);
        assert_eq!(c_ask_miss.status, "note");
        assert_eq!(c_ask_miss.reason_code, "EMBED_DIRTY_BACKLOG");
        assert_eq!(c_ask_miss.fix, "lmemory recall --stats");
        let con = rusqlite::Connection::open(index::cache_path(&vault)).unwrap();
        con.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('vector_profile', ?1)", [index::ask_profile()]).unwrap();
        drop(con);
        let c_ask_ok = check_sqlite_index(&vault, true);
        assert_eq!(c_ask_ok.status, "ok");
        assert_eq!(c_ask_ok.reason_code, "OK");
        _env.set("LMEMORY_EMBED", "0");

        // 3) Corrupted SQLite file -> fail SQLITE_INTEGRITY_FAILED.
        fs::write(index::cache_path(&vault), b"not a sqlite database file at all").unwrap();
        let c_bad = check_sqlite_index(&vault, false);
        assert_eq!(c_bad.status, "fail");
        assert!(matches!(c_bad.reason_code, "SQLITE_INTEGRITY_FAILED" | "SQLITE_OPEN_FAILED"));

        // 4) Embedding runtime detects standard HF/fastembed nested layout models--*/snapshots/<sha>/onnx/model.onnx (depth 3).
        let models_dir = base.join("models");
        fs::create_dir_all(&models_dir).unwrap();
        _env.set("LMEMORY_EMBED", "1");
        _env.set("LMEMORY_MODEL_DIR", models_dir.to_string_lossy().into_owned());
        let e_empty = check_embedding_runtime(true);
        assert_eq!(e_empty.status, "note");
        assert_eq!(e_empty.reason_code, "EMBED_MODEL_MISSING");

        let onnx_p = models_dir.join("models--intfloat--multilingual-e5-small/snapshots/614241f6/onnx/model.onnx");
        fs::create_dir_all(onnx_p.parent().unwrap()).unwrap();
        fs::write(&onnx_p, b"onnx").unwrap();
        let e_ok = check_embedding_runtime(true);
        assert_eq!(e_ok.status, "ok");
        assert_eq!(e_ok.reason_code, "OK");
        assert_eq!(e_ok.details["cached_models"], 1);
        _env.set("LMEMORY_EMBED", "0");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn stage_b_doctor_nightly_and_guardrail_hygiene_readonly() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!("lmemory-stage-b-doc-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(5)));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let state = base.join("state");
        let cache = base.join("cache");
        fs::create_dir_all(vault.join("90 系统文件/自动化")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/%E6%A1%88%E4%BE%8B")).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/未归类")).unwrap();
        fs::write(vault.join("Agent第二大脑.md"), "---\ntitle: Agent第二大脑\nstatus: active\n---\n\n# Agent第二大脑\n").unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/未归类/2026-12-30｜未归类规则.md"),
            "---\ntitle: 未归类规则\ntype: guardrail\nstatus: active\n---\n\n- 正确规则：测试\n",
        ).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_CACHE_DIR", &cache);
        _env.set("LMEMORY_EMBED", "0");

        // 1) Misfiled %XX dir + unscoped active rule -> MISFILED_GUARDRAILS; failed nightly -> NIGHTLY_FAILED.
        let h_fail = BTreeMap::from([
            ("lamp".into(), "running".into()),
            ("nightly".into(), "failed".into()),
            ("nightly_at".into(), "2026-12-31T09:10:00".into()),
            ("nightly_last_ok_at".into(), "2026-12-16T09:57:36".into()),
            ("daily_seal_status".into(), "deferred".into()),
        ]);
        let nh1 = check_nightly_health(&vault, &h_fail, true, true);
        assert_eq!(nh1.status, "fail");
        assert_eq!(nh1.reason_code, "NIGHTLY_FAILED");
        let gh1 = check_guardrail_hygiene(&vault, true);
        assert_eq!(gh1.status, "fail");
        assert_eq!(gh1.reason_code, "MISFILED_GUARDRAILS");

        // 2) Clean dirs + retired unscoped rule -> guardrail_hygiene OK; open receipt -> OPEN_RECEIPTS; clean recent run -> OK.
        fs::remove_dir_all(vault.join("02 经验与方法/防错规则/项目/%E6%A1%88%E4%BE%8B")).unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/未归类/2026-12-30｜未归类规则.md"),
            "---\ntitle: 未归类规则\ntype: guardrail\nstatus: superseded\n---\n",
        ).unwrap();
        assert_eq!(check_guardrail_hygiene(&vault, true).status, "ok");

        let now_s = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let today_s = crate::ops::effective_today().to_string();
        fs::write(
            vault.join("90 系统文件/自动化/夜间维护.md"),
            format!("---\nnightly: ok\nnightly_at: {now_s}\nnightly_run_id: r1\nnightly_last_ok_at: {now_s}\n---\n"),
        ).unwrap();
        let h_ok = BTreeMap::from([
            ("lamp".into(), "running".into()),
            ("nightly".into(), "ok".into()),
            ("nightly_at".into(), now_s.clone()),
            ("nightly_completed_at".into(), now_s.clone()),
            ("nightly_run_id".into(), "r1".into()),
            ("nightly_last_ok_at".into(), now_s),
            ("daily_seal_status".into(), "sealed".into()),
            ("daily_seal_last_ok".into(), today_s.clone()),
        ]);
        let mut reqs = crate::nightly::NightlyRequests::load(&vault, "skills").unwrap();
        let bid = reqs.begin(&[crate::config::sha256_hex(b"pending")]).unwrap();
        let nh_open = check_nightly_health(&vault, &h_ok, true, true);
        assert_eq!(nh_open.status, "fail");
        assert_eq!(nh_open.reason_code, "OPEN_RECEIPTS");
        reqs.finish(&bid).unwrap();
        let nh_ok = check_nightly_health(&vault, &h_ok, true, true);
        assert_eq!(nh_ok.status, "ok");
        assert_eq!(nh_ok.reason_code, "OK");

        // 3) degraded nightly & never-succeeded >48h schedule both trigger fail; conflict review triggers note.
        let mut h_deg = h_ok.clone();
        h_deg.insert("nightly".into(), "degraded".into());
        fs::write(
            vault.join("90 系统文件/自动化/夜间维护.md"),
            format!("---\nnightly: degraded\nnightly_at: {today_s}T09:00:00\nnightly_run_id: r1\nnightly_last_ok_at: {today_s}T09:00:00\n---\n"),
        ).unwrap();
        h_deg.insert("nightly_at".into(), format!("{today_s}T09:00:00"));
        h_deg.insert("nightly_completed_at".into(), format!("{today_s}T09:00:00"));
        h_deg.insert("nightly_last_ok_at".into(), format!("{today_s}T09:00:00"));
        assert_eq!(check_nightly_health(&vault, &h_deg, true, true).reason_code, "NIGHTLY_FAILED");

        let h_never = BTreeMap::from([
            ("lamp".into(), "running".into()),
            ("nightly".into(), "skipped".into()),
            ("nightly_started_at".into(), "2026-12-20T09:10:00".into()),
            ("nightly_at".into(), "2026-12-20T09:10:00".into()),
        ]);
        assert_eq!(check_nightly_health(&vault, &h_never, true, true).reason_code, "NIGHTLY_STALE");

        let conflict_p = vault_state_dir(&vault).join("rule-review/conflict-1.json");
        fs::create_dir_all(conflict_p.parent().unwrap()).unwrap();
        fs::write(&conflict_p, "{\"status\":\"pending_review\",\"conflict\":true}").unwrap();
        assert_eq!(check_guardrail_hygiene(&vault, true).reason_code, "GUARDRAIL_REVIEW_BACKLOG");

        // Hidden active guardrail (restricted_excerpt) must be surfaced with reason breakdown.
        fs::create_dir_all(vault.join("05 时间日志/会话摘录")).unwrap();
        fs::write(
            vault.join("05 时间日志/会话摘录/2026-11-24｜受限摘录.md"),
            "---\ntitle: 受限摘录\ntype: session-excerpt\nstatus: imported\ncoverage_pending: true\nturn_evidence: [{\"interrupted\":true}]\n---\n",
        ).unwrap();
        fs::create_dir_all(vault.join("02 经验与方法/防错规则/项目/demo")).unwrap();
        fs::write(
            vault.join("02 经验与方法/防错规则/项目/demo/2026-12-30｜受限规则.md"),
            "---\ntitle: 受限规则\ntype: guardrail\nstatus: active\nscope: project\nproject: demo\nsource: lmemory-guardrails-extract\n---\n\n- 出处：[[05 时间日志/会话摘录/2026-11-24｜受限摘录]]\n",
        ).unwrap();
        let gh_hid = check_guardrail_hygiene(&vault, true);
        assert_eq!(gh_hid.status, "note");
        assert_eq!(gh_hid.reason_code, "HIDDEN_ACTIVE_GUARDRAILS");
        assert_eq!(gh_hid.details["hidden_active_rules"], 1);
        assert_eq!(gh_hid.details["hidden_active_reasons"]["restricted_excerpt"], 1);
        assert_ne!(gh_hid.fix, "lmemory guardrails list");
        assert!(gh_hid.fix.contains("lmemory doctor --json"), "fix={}", gh_hid.fix);

        // Zero SQLite cache or query log created by read-only checks.
        assert!(!index::cache_path(&vault).exists());
        assert!(!vault_state_dir(&vault).join("queries.jsonl").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
