use crate::config::{env_flag_on, expand_tilde, home_dir, keys_file, sha256_hex, vault_path, without_query_log};
use crate::index;
use crate::kb;
use crate::markdown::split_frontmatter;
use crate::route;
use crate::zones;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const LEGACY_SKILL_DIR: &str = "lmemory-obsidian";

fn read_json_obj(path: &Path) -> Option<serde_json::Map<String, Value>> {
    fs::read_to_string(path).ok()?.parse::<Value>().ok()?.as_object().cloned()
}

fn has_mcp_lmemory(path: &Path) -> bool {
    read_json_obj(path).and_then(|m| m.get("mcpServers")?.as_object().map(|s| s.contains_key("lmemory"))).unwrap_or(false)
}

fn claude_desktop_dir(home: &Path) -> PathBuf {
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

fn bootstrap_hint_for(home: &Path, exe: Option<&Path>, lm_home_opt: Option<&Path>) -> String {
    let lm_home = lm_home_opt.map(Path::to_path_buf).unwrap_or_else(|| home.join(".dsh-lmemory"));
    let c1 = lm_home.join("current").join("scripts").join("bootstrap.py");
    if c1.is_file() { return format!("python3 \"{}\"", c1.display()); }
    if let Some(ex) = exe {
        if let Some(root) = ex.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let c2 = root.join("scripts").join("bootstrap.py");
            if c2.is_file() { return format!("python3 \"{}\"", c2.display()); }
        }
    }
    "npx --yes dsh-lmemory".into()
}

fn bootstrap_hint(home: &Path) -> String {
    let lm_home = env::var("LMEMORY_HOME").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s));
    let exe = env::current_exe().ok();
    bootstrap_hint_for(home, exe.as_deref(), lm_home.as_deref())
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
    let disk_sha = fs::read(&bin_path).ok().map(|b| sha256_hex(&b)).unwrap_or_default();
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
        if !scripts.is_empty() || raw.contains("lmemory_capture") || raw.contains("lmemory-agy") || raw.contains("lmemory@lmemory") {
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
    let boot = bootstrap_hint(&home);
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
                push(&mut checks, "model_lane", "ok", "OK", t("模型：已接上（提炼和夜间整理可运行）".into(), "model: connected".into()), String::new(), json!({"connected": true}));
            } else {
                push(&mut checks, "model_lane", "note", "NO_EXTERNAL_KEY", t(format!("模型：未配置外部 key（本地语义向量/词法召回照常）；可登录 CLI 或配置 {}", kf.display()), format!("model: no external key (local embeddings/lexical still active); configure {}", kf.display())), String::new(), json!({"connected": false, "keys_file": kf.display().to_string()}));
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
                push(&mut checks, "nightly_job", "fail", "NIGHTLY_MISSING", t(format!("夜间任务：健康页显示 running 但未安装。修复：{boot} --timer"), format!("nightly job: missing. Fix: {boot} --timer")), format!("{boot} --timer"), json!({"installed": false, "lamp": lamp}));
            } else {
                push(&mut checks, "nightly_job", "note", "NIGHTLY_NOT_INSTALLED", t(format!("夜间任务：未装。开启：{boot} --timer"), format!("nightly job: not installed. Enable: {boot} --timer")), format!("{boot} --timer"), json!({"installed": false}));
            }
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
    println!("lmemory doctor");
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
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("lmemory-doc-hint-{nanos}"));
        let standalone = root.join("bin").join("lmemory");
        fs::create_dir_all(standalone.parent().unwrap()).unwrap();
        let fallback = bootstrap_hint_for(&root, Some(&standalone), Some(&root.join("missing-home")));
        assert_eq!(fallback, "npx --yes dsh-lmemory");
        assert!(!fallback.contains(" setup"));

        let cur_boot = root.join("dsh").join("current").join("scripts").join("bootstrap.py");
        fs::create_dir_all(cur_boot.parent().unwrap()).unwrap();
        fs::write(&cur_boot, "#!/usr/bin/env python3\n").unwrap();
        let with_boot = bootstrap_hint_for(&root, Some(&standalone), Some(&root.join("dsh")));
        assert_eq!(with_boot, format!("python3 \"{}\"", cur_boot.display()));
        let _ = fs::remove_dir_all(&root);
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
}
