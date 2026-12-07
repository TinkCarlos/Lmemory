use crate::config::{expand_tilde, home_dir, keys_file, vault_path};
use crate::index;
use crate::kb;
use crate::markdown::split_frontmatter;
use crate::route;
use crate::zones;
use serde_json::Value;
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

pub fn cli_doctor(vault_opt: Option<&Path>) -> i32 {
    let home = home_dir();
    let vault = vault_opt.map(Path::to_path_buf).or_else(|| vault_path(None));
    let zh = vault.as_ref().filter(|v| v.is_dir()).is_some_and(|v| zones::lang(v) == "zh");
    let t = |zh_s: String, en_s: String| if zh { zh_s } else { en_s };
    let boot = bootstrap_hint(&home);
    let mut rows: Vec<(&'static str, String)> = Vec::new();

    match vault {
        None => rows.push(("FAIL", t(format!("记忆文件夹：没有记录。修复：{boot}"), format!("memory folder: none recorded. Fix: {boot}")))),
        Some(ref v) if !v.is_dir() => rows.push(("FAIL", t(format!("记忆文件夹：{} 不存在。修复：{boot} --vault <文件夹>", v.display()), format!("memory folder: {} does not exist. Fix: {boot} --vault <folder>", v.display())))),
        Some(ref v) => {
            let v_en = zones::lang(v) == "en";
            rows.push(("ok", t(format!("记忆文件夹：{}（{}）", v.display(), if v_en { "英文名字" } else { "默认的中文名字" }), format!("memory folder: {} ({})", v.display(), if v_en { "English names" } else { "default names" }))));
            let home_page = zones::path(v, "Agent第二大脑.md");
            if !home_page.is_file() {
                rows.push(("FAIL", t(format!("首页不见了：{}。修复：{boot} --vault \"{}\"", home_page.display(), v.display()), format!("home page missing: {}. Fix: {boot} --vault \"{}\"", home_page.display(), v.display()))));
            }
            let prev = env::var("LMEMORY_NO_QUERY_LOG").ok();
            env::set_var("LMEMORY_NO_QUERY_LOG", "1");
            let t0 = Instant::now();
            let outcome = index::connect(&index::cache_path(v)).map_err(|e| e.to_string()).and_then(|mut c| route::execute_route(v, &mut c, "search", "home", false));
            let took = t0.elapsed().as_secs_f64();
            if let Some(p) = prev { env::set_var("LMEMORY_NO_QUERY_LOG", p); } else { env::remove_var("LMEMORY_NO_QUERY_LOG"); }
            match outcome {
                Ok(rcp) => {
                    let (refused, page) = parse_lookup_receipt(&rcp, v);
                    if !page.is_empty() { rows.push(("ok", t(format!("查询：{took:.2} 秒答出，出处 {page}"), format!("lookup: answered in {took:.2} s from {page}")))); }
                    else if refused { rows.push(("ok", t(format!("查询：{took:.2} 秒答出（库里没有）"), format!("lookup: answered in {took:.2} s (not in memory)")))); }
                    else { rows.push(("FAIL", t(format!("查询：无回执。修复：{boot}"), format!("lookup: no receipt. Fix: {boot}")))); }
                }
                Err(e) => rows.push(("FAIL", t(format!("查询出错：{e}"), format!("lookup failed: {e}")))),
            }

            let alias_p = zones::path(v, "90 系统文件/canonical_sources.psv");
            rows.push(if alias_p.is_file() {
                ("ok", t(format!("别名表：{}", alias_p.display()), format!("alias table: {}", alias_p.display())))
            } else {
                ("note", t(format!("别名表：使用样例表。修复：{boot} --vault \"{}\"", v.display()), format!("alias table: sample used. Fix: {boot} --vault \"{}\"", v.display())))
            });

            let hmeta = fs::read_to_string(zones::path(v, "90 系统文件/自动化/日更健康.md")).ok().map(|s| split_frontmatter(&s).0).unwrap_or_default();
            let kf = keys_file();
            if hmeta.get("self_evolution_key").map(String::as_str) == Some("present") || has_usable_keys_file(&kf) {
                rows.push(("ok", t("模型：已接上（提炼和夜间整理可运行）".into(), "model: connected".into())));
            } else {
                rows.push(("note", t(format!("模型：未配置外部 key（本地语义向量/词法召回照常）；可登录 CLI 或配置 {}", kf.display()), format!("model: no external key (local embeddings/lexical still active); configure {}", kf.display()))));
            }
            let kbs = kb::declared(v);
            if !kbs.is_empty() { rows.push(("ok", t(format!("知识库：{}", kbs.join(", ")), format!("knowledge base: {}", kbs.join(", "))))); }
            for sug in kb::suggest_folders(v, 3) {
                rows.push(("note", t(format!("知识库建议：{}（{} 页），声明：lmemory kb add \"{}\"", sug.folder, sug.pages, sug.folder), format!("kb suggestion: {} ({} pages) -> lmemory kb add \"{}\"", sug.folder, sug.pages, sug.folder))));
            }
            let job = nightly_installed(&home);
            let lamp = hmeta.get("lamp").map(String::as_str).unwrap_or("");
            if job { rows.push(("ok", t("夜间任务：已装".into(), "nightly job: installed".into()))); }
            else if lamp == "running" { rows.push(("FAIL", t(format!("夜间任务：健康页显示 running 但未安装。修复：{boot} --timer"), format!("nightly job: missing. Fix: {boot} --timer")))); }
            else { rows.push(("note", t(format!("夜间任务：未装。开启：{boot} --timer"), format!("nightly job: not installed. Enable: {boot} --timer")))); }
        }
    }

    let d_cfg = env::var("LMEMORY_CLAUDE_DESKTOP_CONFIG").ok().filter(|s| !s.is_empty()).map(|s| expand_tilde(&s)).unwrap_or_else(|| claude_desktop_dir(&home).join("claude_desktop_config.json"));
    if d_cfg.parent().is_some_and(Path::is_dir) || d_cfg.exists() {
        rows.push(if has_mcp_lmemory(&d_cfg) {
            ("ok", format!("Claude Desktop: {}", d_cfg.display()))
        } else {
            ("note", t(format!("Claude Desktop：已安装但未配置 Lmemory。修复：{boot} --connect claude-desktop"), format!("Claude Desktop: installed without Lmemory. Fix: {boot} --connect claude-desktop")))
        });
    }
    let old_cfgs = legacy_configs(&home);
    if !old_cfgs.is_empty() {
        let link = home.join(".agents/skills").join(LEGACY_SKILL_DIR);
        let works = fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) && link.exists();
        rows.push((if works { "note" } else { "FAIL" }, t(format!("旧路径：{} 仍指向 {LEGACY_SKILL_DIR}。修复：{boot}", old_cfgs.join(", ")), format!("old path: {} -> {LEGACY_SKILL_DIR}. Fix: {boot}", old_cfgs.join(", ")))));
    }
    let apps = connected_apps(&home);
    rows.push(if !apps.is_empty() {
        ("ok", t(format!("已接上：{}", apps.join(", ")), format!("connected: {}", apps.join(", "))))
    } else {
        ("note", t(format!("已接上：无。修复：{boot} --apps claude,codex,cursor,pi"), format!("connected: none. Fix: {boot} --apps claude,codex,cursor,pi")))
    });

    let width = rows.iter().map(|(s, _)| s.len()).max().unwrap_or(4);
    println!("lmemory doctor");
    for (st, txt) in &rows { println!("  {:<width$}  {txt}", st); }
    let fail_cnt = rows.iter().filter(|(s, _)| *s == "FAIL").count();
    let note_cnt = rows.iter().filter(|(s, _)| *s == "note").count();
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
}
