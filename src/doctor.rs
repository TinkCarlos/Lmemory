use crate::config::{expand_tilde, home_dir, keys_file, vault_file, vault_path};
use crate::index;
use crate::kb;
use crate::markdown::split_frontmatter;
use crate::route;
use crate::zones;
use serde_json::Value;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use std::process::{Command, Stdio};
use std::time::Instant;

const LEGACY_SKILL_DIR: &str = "lmemory-obsidian";

fn read_json_obj(path: &Path) -> Option<serde_json::Map<String, Value>> {
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.as_object().cloned()
}

fn has_mcp_lmemory(path: &Path) -> bool {
    read_json_obj(path)
        .and_then(|m| m.get("mcpServers").cloned())
        .and_then(|v| v.as_object().cloned())
        .map_or(false, |s| s.contains_key("lmemory"))
}

fn claude_desktop_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Claude")
    } else if cfg!(target_os = "windows") {
        env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Claude")
    } else {
        env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| expand_tilde(&s))
            .unwrap_or_else(|| home.join(".config"))
            .join("Claude")
    }
}

fn connected_apps(home: &Path) -> Vec<&'static str> {
    let mut found = Vec::new();
    if has_mcp_lmemory(&home.join(".claude.json")) {
        found.push("Claude Code (MCP)");
    }
    if read_json_obj(&home.join(".claude/settings.json"))
        .and_then(|m| m.get("enabledPlugins").cloned())
        .and_then(|v| v.as_object().cloned())
        .and_then(|p| p.get("lmemory@lmemory").cloned())
        .and_then(|b| b.as_bool())
        == Some(true)
    {
        found.push("Claude Code plugin");
    }

    let codex_home = env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home.join(".codex"));
    if let Ok(toml_txt) = fs::read_to_string(codex_home.join("config.toml")) {
        if toml_txt.contains("[mcp_servers.lmemory]") {
            found.push("Codex (MCP)");
        }
    }

    let desktop_cfg = claude_desktop_dir(home).join("claude_desktop_config.json");
    if has_mcp_lmemory(&desktop_cfg) {
        found.push("Claude Desktop");
    }
    if has_mcp_lmemory(&home.join(".cursor/mcp.json")) {
        found.push("Cursor");
    }
    if has_mcp_lmemory(&home.join(".gemini/settings.json")) {
        found.push("Gemini CLI");
    }
    if has_mcp_lmemory(&home.join(".gemini/config/mcp_config.json")) {
        found.push("Antigravity");
    }
    let pi_home = env::var("PI_CODING_AGENT_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home.join(".pi/agent"));
    if has_mcp_lmemory(&pi_home.join("mcp.json")) {
        found.push("Pi");
    }

    let t3_base = env::var("T3_DATA_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home.join(".t3"))
        .join("userdata/providers/antigravity");
    if t3_base.is_dir() {
        if let Ok(rd) = fs::read_dir(&t3_base) {
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for dir in entries {
                if has_mcp_lmemory(&dir.join("config/mcp_config.json")) {
                    found.push("T3 Code (Antigravity MCP)");
                    break;
                }
            }
        }
    }

    found
}

fn legacy_configs(home: &Path) -> Vec<String> {
    let codex_home = env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home.join(".codex"));
    let desktop_cfg = claude_desktop_dir(home).join("claude_desktop_config.json");
    let candidates = [
        home.join(".claude.json"),
        codex_home.join("config.toml"),
        codex_home.join("hooks.json"),
        home.join(".cursor/mcp.json"),
        home.join(".cursor/hooks.json"),
        home.join(".gemini/settings.json"),
        desktop_cfg,
        home.join("Library/LaunchAgents/local.dsh-lmemory.daily-evolution.plist"),
        home.join(".config/systemd/user/dsh-lmemory-daily.service"),
    ];
    let home_str = home.to_string_lossy();
    let p1 = format!("skills/{LEGACY_SKILL_DIR}/");
    let p2 = format!("skills\\{LEGACY_SKILL_DIR}\\");
    let p3 = format!("skill/{LEGACY_SKILL_DIR}/");
    let mut out = Vec::new();
    for f in candidates {
        if let Ok(txt) = fs::read_to_string(&f) {
            if txt.contains(&p1) || txt.contains(&p2) || txt.contains(&p3) {
                let s = f.to_string_lossy();
                let pretty = if !home_str.is_empty() && s.starts_with(home_str.as_ref()) {
                    format!("~{}", &s[home_str.len()..])
                } else {
                    s.into_owned()
                };
                out.push(pretty);
            }
        }
    }
    out
}

fn nightly_installed(home: &Path) -> bool {
    if home
        .join("Library/LaunchAgents/local.dsh-lmemory.daily-evolution.plist")
        .is_file()
    {
        return true;
    }
    if home
        .join(".config/systemd/user/dsh-lmemory-daily.timer")
        .is_file()
    {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("schtasks")
            .args(["/Query", "/TN", "Lmemory daily evolution"])
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                return true;
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("crontab")
            .arg("-l")
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains("# dsh-lmemory-daily")
            {
                return true;
            }
        }
    }
    false
}

fn bootstrap_hint(home: &Path) -> String {
    let lm_home = env::var("LMEMORY_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home.join(".dsh-lmemory"));
    let cand1 = lm_home.join("current/scripts/bootstrap.py");
    if cand1.is_file() {
        return format!("python3 \"{}\"", cand1.display());
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(repo_root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            let cand2 = repo_root.join("scripts/bootstrap.py");
            if cand2.is_file() {
                return format!("python3 \"{}\"", cand2.display());
            }
        }
        return format!("\"{}\" setup", exe.display());
    }
    "lmemory setup".to_string()
}

fn has_usable_keys_file(kf: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(kf) else {
        return false;
    };
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let s = s.strip_prefix("export ").map(str::trim).unwrap_or(s);
        if let Some((k, v)) = s.split_once('=') {
            let key = k.trim().to_uppercase();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if (key.ends_with("_API_KEY") || key == "API_KEY")
                && !val.is_empty()
                && !val.starts_with("YOUR_")
                && !val.starts_with('<')
            {
                return true;
            }
        }
    }
    false
}

fn parse_lookup_receipt(receipt: &str, vault: &Path) -> (bool, String) {
    let mut fields: Vec<(&str, &str)> = Vec::new();
    let mut top_recall_page = String::new();
    let mut in_recall = false;

    for line in receipt.lines() {
        if line.starts_with("recall:") {
            in_recall = line.trim() == "recall:";
            if let Some((_, v)) = line.split_once(": ") {
                fields.push(("recall", v.trim()));
            }
            continue;
        }
        if in_recall {
            if let Some(rest) = line.strip_prefix("- ") {
                if let Some((pg, meta_part)) = rest.split_once(" tier=") {
                    if !meta_part.starts_with("dead") && !meta_part.contains("status=superseded") {
                        if top_recall_page.is_empty() {
                            top_recall_page = pg.trim().to_string();
                        }
                    }
                }
            } else if !line.starts_with(' ') {
                in_recall = false;
            }
        }
        if !line.starts_with(' ') && !line.starts_with('-') && !line.starts_with('|') {
            if let Some((k, v)) = line.split_once(": ") {
                fields.push((k.trim(), v.trim()));
            }
        }
    }

    let get_field = |want: &str| -> Option<&str> {
        fields.iter().find(|(k, _)| *k == want).map(|(_, v)| *v)
    };

    let refused = get_field("recall").map_or(false, |v| v.starts_with("none"));
    if get_field("canonical_match") == Some("true") {
        let src = get_field("source").unwrap_or("");
        let rel = Path::new(src)
            .strip_prefix(vault)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| src.to_string());
        return (false, rel);
    }
    if refused {
        return (true, String::new());
    }
    (false, top_recall_page)
}

fn claude_desktop_check(home: &Path, boot: &str, zh: bool) -> Option<(&'static str, String)> {
    let d = claude_desktop_dir(home);
    let cfg = env::var("LMEMORY_CLAUDE_DESKTOP_CONFIG")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| d.join("claude_desktop_config.json"));
    if !d.is_dir() && !cfg.exists() {
        return None;
    }
    if has_mcp_lmemory(&cfg) {
        return Some((
            "ok",
            if zh {
                format!("Claude Desktop：已通过 {} 接上", cfg.display())
            } else {
                format!("Claude Desktop: connected through {}", cfg.display())
            },
        ));
    }
    let ext_dir = d.join("Claude Extensions");
    if ext_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&ext_dir) {
            for e in rd.flatten() {
                let man = e.path().join("manifest.json");
                if read_json_obj(&man)
                    .and_then(|m| m.get("name").cloned())
                    .and_then(|v| v.as_str().map(String::from))
                    .as_deref()
                    == Some("lmemory")
                {
                    return Some((
                        "ok",
                        if zh {
                            format!("Claude Desktop：已作为扩展接上（{}）", e.path().display())
                        } else {
                            format!(
                                "Claude Desktop: connected as an extension ({})",
                                e.path().display()
                            )
                        },
                    ));
                }
            }
        }
    }
    let vf = vault_file();
    let mcpb = vf
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("Lmemory.mcpb");
    let mcpb_label = if mcpb.is_file() {
        mcpb.display().to_string()
    } else {
        "Lmemory.mcpb".to_string()
    };
    Some((
        "note",
        if zh {
            format!(
                "Claude Desktop：装了，但它的设置文件和扩展里都没有 Lmemory（应用开着时写进去的条目，退出时会被它冲掉）。修复：退出 Claude Desktop，再运行 {boot} --connect claude-desktop；或者双击 {mcpb_label}，点一次安装"
            )
        } else {
            format!(
                "Claude Desktop: installed, but Lmemory is in neither its settings file nor its extensions (an entry written while the app is open is lost when it quits). Fix: quit Claude Desktop, then {boot} --connect claude-desktop; or double-click {mcpb_label} and press Install"
            )
        },
    ))
}

pub fn cli_doctor(vault_opt: Option<&Path>) -> i32 {
    let home = home_dir();
    let vault = vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None));
    let zh = vault
        .as_ref()
        .filter(|v| v.is_dir())
        .map_or(false, |v| zones::lang(v) == "zh");
    let boot = bootstrap_hint(&home);

    let mut rows: Vec<(&'static str, String)> = Vec::new();

    match vault {
        None => {
            rows.push((
                "FAIL",
                if zh {
                    format!("记忆文件夹：没有记录。修复：{boot}（或者传 --vault，或者设 LMEMORY_VAULT）")
                } else {
                    format!("memory folder: none recorded. Fix: {boot} (or pass --vault, or set LMEMORY_VAULT)")
                },
            ));
        }
        Some(ref v) if !v.is_dir() => {
            rows.push((
                "FAIL",
                if zh {
                    format!("记忆文件夹：{} 不存在。修复：{boot} --vault <文件夹>", v.display())
                } else {
                    format!("memory folder: {} does not exist. Fix: {boot} --vault <your folder>", v.display())
                },
            ));
        }
        Some(ref v) => {
            let v_en = zones::lang(v) == "en";
            rows.push((
                "ok",
                if zh {
                    format!(
                        "记忆文件夹：{}（{}）",
                        v.display(),
                        if v_en { "英文名字" } else { "默认的中文名字" }
                    )
                } else {
                    format!(
                        "memory folder: {} ({})",
                        v.display(),
                        if v_en { "English names" } else { "default names" }
                    )
                },
            ));

            let home_page = zones::path(v, "Agent第二大脑.md");
            if !home_page.is_file() {
                rows.push((
                    "FAIL",
                    if zh {
                        format!(
                            "首页不见了：{}。修复：{boot} --vault \"{}\"（只补缺的文件）",
                            home_page.display(),
                            v.display()
                        )
                    } else {
                        format!(
                            "home page missing: {}. Fix: {boot} --vault \"{}\" (adds only missing files)",
                            home_page.display(),
                            v.display()
                        )
                    },
                ));
            }

            // Live lookup "home" without polluting query log
            let prev_nolog = env::var("LMEMORY_NO_QUERY_LOG").ok();
            env::set_var("LMEMORY_NO_QUERY_LOG", "1");
            let t0 = Instant::now();
            let lookup_outcome = index::connect(&index::cache_path(v))
                .map_err(|e| e.to_string())
                .and_then(|mut con| route::execute_route(v, &mut con, "search", "home", false));
            let took = t0.elapsed().as_secs_f64();
            match prev_nolog {
                Some(pv) => env::set_var("LMEMORY_NO_QUERY_LOG", pv),
                None => env::remove_var("LMEMORY_NO_QUERY_LOG"),
            }

            match lookup_outcome {
                Ok(receipt) => {
                    let (refused, page) = parse_lookup_receipt(&receipt, v);
                    if !page.is_empty() {
                        rows.push((
                            "ok",
                            if zh {
                                format!("查询：{took:.2} 秒答出，出处 {page}")
                            } else {
                                format!("lookup: answered in {took:.2} s from {page}")
                            },
                        ));
                    } else if refused {
                        rows.push((
                            "ok",
                            if zh {
                                format!("查询：{took:.2} 秒答出（答的是：库里没有）")
                            } else {
                                format!("lookup: answered in {took:.2} s (said: not in the memory)")
                            },
                        ));
                    } else {
                        rows.push((
                            "FAIL",
                            if zh {
                                format!("查询：没有拿到回执。修复：用 {boot} 重装")
                            } else {
                                format!("lookup: no receipt came back. Fix: reinstall with {boot}")
                            },
                        ));
                    }
                }
                Err(err) => {
                    rows.push((
                        "FAIL",
                        if zh {
                            format!("查询出错：{err}。修复：用 {boot} 重装")
                        } else {
                            format!("lookup failed: {err}. Fix: reinstall with {boot}")
                        },
                    ));
                }
            }

            let alias_table = zones::path(v, "90 系统文件/canonical_sources.psv");
            if alias_table.is_file() {
                rows.push((
                    "ok",
                    if zh {
                        format!("别名表：{}", alias_table.display())
                    } else {
                        format!("alias table: {}", alias_table.display())
                    },
                ));
            } else {
                rows.push((
                    "note",
                    if zh {
                        format!("别名表：库里没有，用的是样例那份。修复：{boot} --vault \"{}\"", v.display())
                    } else {
                        format!(
                            "alias table: none in the memory folder; the sample one is used. Fix: {boot} --vault \"{}\"",
                            v.display()
                        )
                    },
                ));
            }

            let health_page = zones::path(v, "90 系统文件/自动化/日更健康.md");
            let health_meta = fs::read_to_string(&health_page)
                .ok()
                .map(|t| split_frontmatter(&t).0)
                .unwrap_or_default();
            let kf = keys_file();
            let model_ok = health_meta
                .get("self_evolution_key")
                .map(String::as_str)
                == Some("present")
                || has_usable_keys_file(&kf);
            if model_ok {
                rows.push((
                    "ok",
                    if zh {
                        "模型：已接上（提炼和夜间整理能跑）".to_string()
                    } else {
                        "model: connected (distilling and the nightly upkeep can run)".to_string()
                    },
                ));
            } else {
                rows.push((
                    "note",
                    if zh {
                        format!(
                            "模型：没有。查询、出处、拒答、本地导入都照常；新页写明改了主意时会排在前面并标出来，agent 用 lmemory_correct 当轮落实纠正也照常；提炼、夜间整理和纠正候选的判定不跑，所以换了别的说法的改主意，旧答案仍可能排第一。修复：登录一次 claude / codex / grok / pi / agy，或者把 API key 写进 {}",
                            kf.display()
                        )
                    } else {
                        format!(
                            "model: none. Lookup, sources, refusals and the local import work, and a change of mind still wins when the newer page says so (listed first, flagged) or the agent records it with lmemory_correct; distilling, the nightly upkeep and settling correction candidates do not run, so a change worded another way can leave the old answer first. Fix: log in to claude / codex / grok / pi / agy once, or put an API key in {}",
                            kf.display()
                        )
                    },
                ));
            }

            let kb_folders = kb::declared(v);
            if !kb_folders.is_empty() {
                rows.push((
                    "ok",
                    if zh {
                        format!("知识库：{}（{}）", kb_folders.join(", "), kb::KB_FILE)
                    } else {
                        format!("knowledge base: {} ({})", kb_folders.join(", "), kb::KB_FILE)
                    },
                ));
            }
            for sug in kb::suggest_folders(v, 3) {
                rows.push((
                    "note",
                    if zh {
                        format!(
                            "知识库：{} 看起来是外来的参考资料（{} 页，{} 页带来源网址，{} 页是长文），还没声明。要声明：lmemory kb add \"{}\"",
                            sug.folder, sug.pages, sug.url, sug.long, sug.folder
                        )
                    } else {
                        format!(
                            "knowledge base: {} looks like reference material ({} pages, {} with a source address, {} long) and is not declared. To declare: lmemory kb add \"{}\"",
                            sug.folder, sug.pages, sug.url, sug.long, sug.folder
                        )
                    },
                ));
            }

            let job_installed = nightly_installed(&home);
            let lamp = health_meta.get("lamp").map(String::as_str).unwrap_or("");
            if job_installed {
                rows.push((
                    "ok",
                    if zh {
                        "夜间任务：已装".to_string()
                    } else {
                        "nightly job: installed".to_string()
                    },
                ));
            } else if lamp == "running" {
                rows.push((
                    "FAIL",
                    if zh {
                        format!(
                            "夜间任务：健康页说在跑，但本机没装任何任务。修复：{boot} --timer --vault \"{}\"，或者把健康页的 lamp 改成 unused",
                            v.display()
                        )
                    } else {
                        format!(
                            "nightly job: the health page says running, but no job is installed. Fix: {boot} --timer --vault \"{}\", or set lamp: unused on the health page",
                            v.display()
                        )
                    },
                ));
            } else {
                rows.push((
                    "note",
                    if zh {
                        format!("夜间任务：没装（默认不装）。要开：{boot} --timer --vault \"{}\"", v.display())
                    } else {
                        format!(
                            "nightly job: not installed (off by default). Turn on: {boot} --timer --vault \"{}\"",
                            v.display()
                        )
                    },
                ));
            }
        }
    }

    if let Some(desk) = claude_desktop_check(&home, &boot, zh) {
        rows.push(desk);
    }

    let old_cfgs = legacy_configs(&home);
    if !old_cfgs.is_empty() {
        let link = home.join(".agents/skills").join(LEGACY_SKILL_DIR);
        let works = fs::symlink_metadata(&link)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
            && link.exists();
        rows.push((
            if works { "note" } else { "FAIL" },
            if zh {
                if works {
                    format!(
                        "旧路径：{} 还在从 ~/.agents/skills/{LEGACY_SKILL_DIR} 启动 Lmemory（2.0 改名为 ~/.agents/skills/lmemory；旧路径是指向它的链接，暂时还能用）。修复：{boot}（把 MCP、钩子、夜间任务登记到新路径）",
                        old_cfgs.join(", ")
                    )
                } else {
                    format!(
                        "旧路径：{} 还在从 ~/.agents/skills/{LEGACY_SKILL_DIR} 启动 Lmemory（2.0 改名为 ~/.agents/skills/lmemory，旧路径那里已经什么都没有了）。修复：{boot}（把 MCP、钩子、夜间任务登记到新路径）",
                        old_cfgs.join(", ")
                    )
                }
            } else if works {
                format!(
                    "old path: {}: Lmemory still starts from ~/.agents/skills/{LEGACY_SKILL_DIR} (renamed to ~/.agents/skills/lmemory in 2.0; the old path is a link to it, so it works for now). Fix: {boot} (registers MCP, hooks and the nightly job at the new path)",
                    old_cfgs.join(", ")
                )
            } else {
                format!(
                    "old path: {}: Lmemory still starts from ~/.agents/skills/{LEGACY_SKILL_DIR} (renamed to ~/.agents/skills/lmemory in 2.0, and nothing is there any more). Fix: {boot} (registers MCP, hooks and the nightly job at the new path)",
                    old_cfgs.join(", ")
                )
            },
        ));
    }

    let apps = connected_apps(&home);
    if !apps.is_empty() {
        rows.push((
            "ok",
            if zh {
                format!("已接上：{}", apps.join(", "))
            } else {
                format!("connected: {}", apps.join(", "))
            },
        ));
    } else {
        rows.push((
            "note",
            if zh {
                format!("已接上：没找到任何应用。修复：{boot} --apps claude,codex,cursor,pi（或者照 README 里的 MCP 配置手动加）")
            } else {
                format!("connected: no app found. Fix: {boot} --apps claude,codex,cursor,pi (or the MCP block in the README)")
            },
        ));
    }

    let width = rows.iter().map(|(s, _)| s.len()).max().unwrap_or(4);
    println!("lmemory doctor");
    for (state, text) in &rows {
        println!("  {:<width$}  {text}", state, width = width);
    }

    let fail_cnt = rows.iter().filter(|(s, _)| *s == "FAIL").count();
    let note_cnt = rows.iter().filter(|(s, _)| *s == "note").count();

    if fail_cnt > 0 {
        if zh {
            println!("结论：有问题，{fail_cnt} 处（FAIL 那几行写了怎么修）");
        } else {
            let plural = if fail_cnt > 1 { "s" } else { "" };
            println!("verdict: NOT OK, {fail_cnt} problem{plural} (the FAIL lines say how to fix each)");
        }
        return 1;
    }

    if zh {
        let suffix = if note_cnt > 0 {
            format!("（上面 {note_cnt} 条提示：有意关着的，或者要模型才行的）")
        } else {
            String::new()
        };
        println!("结论：OK{suffix}");
    } else {
        let suffix = if note_cnt > 0 {
            let plural = if note_cnt > 1 { "s" } else { "" };
            format!(" ({note_cnt} note{plural} above: off by choice, or needs a model)")
        } else {
            String::new()
        };
        println!("verdict: OK{suffix}");
    }
    0
}
