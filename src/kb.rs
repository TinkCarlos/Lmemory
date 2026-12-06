use crate::config::{atomic_write, env_flag_on, expand_tilde, vault_settings};
use crate::markdown::{first_heading, split_frontmatter};
use crate::zones;
use chrono::Utc;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use walkdir::WalkDir;

pub const KB_FILE: &str = "lmemory-kb.txt";

static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static SCRIPT_STYLE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>").unwrap());

#[derive(Debug, Clone, Default)]
pub struct KbConfig { pub declared: Vec<String>, pub mine: Vec<String> }

pub fn load_kb_config(vault: &Path) -> KbConfig {
    let mut cfg = KbConfig::default();
    for s in fs::read_to_string(vault.join(KB_FILE)).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')) {
        if let Some(m) = s.strip_prefix('!') {
            let c = m.trim().replace('\\', "/").trim_matches('/').to_string();
            if !c.is_empty() && !cfg.mine.contains(&c) { cfg.mine.push(c); }
        } else {
            let c = s.replace('\\', "/").trim_matches('/').to_string();
            if !c.is_empty() && !cfg.declared.contains(&c) { cfg.declared.push(c); }
        }
    }
    cfg
}

pub fn save_kb_config(vault: &Path, cfg: &KbConfig) -> std::io::Result<()> {
    let mut lines: Vec<String> = cfg.declared.clone();
    lines.extend(cfg.mine.iter().map(|m| format!("!{m}")));
    atomic_write(&vault.join(KB_FILE), (if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) }).as_bytes())
}

pub fn declared(vault: &Path) -> Vec<String> { load_kb_config(vault).declared }
pub fn kb_auto_on(vault: &Path) -> bool {
    if let Ok(v) = std::env::var("LMEMORY_KB_AUTO") {
        let l = v.trim().to_lowercase();
        if matches!(l.as_str(), "0" | "off" | "false" | "no") { return false; }
        if matches!(l.as_str(), "1" | "on" | "true" | "yes") { return true; }
    }
    !matches!(vault_settings(vault).get("kb_auto").map(|s| s.to_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}
fn path_matches_prefix(rel: &str, pfx: &str) -> bool { rel == pfx || rel.starts_with(&format!("{pfx}/")) }
pub fn is_marked_mine(cfg: &KbConfig, rel: &str) -> bool { cfg.mine.iter().any(|m| path_matches_prefix(rel, m)) }

pub fn classify_page(_vault: &Path, cfg: &KbConfig, auto_on: bool, rel: &str, canon_rel: &str, meta: &BTreeMap<String, String>, body: &str) -> (String, String, f64, String) {
    let src_url = ["source_url", "url", "link", "original", "source_file", "来源", "原文", "source"].iter()
        .filter_map(|k| meta.get(*k).map(|v| v.trim())).find(|v| !v.is_empty() && !matches!(*v, "lmemory-import" | "krouter-import" | "lmemory-mcp" | "lmemory-correct" | "lmemory-learn" | "lmemory-skills" | "lmemory-capture" | "lmemory-hook" | "lmemory-claude-mem"))
        .map(String::from).unwrap_or_default();
    if cfg.declared.iter().any(|d| path_matches_prefix(rel, d)) { return ("declared".into(), "declared".into(), 1.0, src_url); }
    if rel.starts_with("Clippings/") || canon_rel.starts_with("Clippings/") { return ("clippings".into(), "clippings".into(), 1.0, src_url); }
    if is_marked_mine(cfg, rel) || !auto_on { return (String::new(), String::new(), 0.0, src_url); }
    let dt = meta.get("type").map(String::as_str);
    if matches!(dt, Some("session-excerpt" | "correction" | "correction-candidates" | "agent-notes" | "experience-card" | "lmemory-skill" | "daily-log" | "automation-log"))
        || ((canon_rel.starts_with("02 经验与方法/") || canon_rel.starts_with("05 时间日志/") || canon_rel.starts_with("90 系统文件/") || matches!(canon_rel, "Agent第二大脑.md" | "AGENTS.md")) && dt != Some("imported"))
    { return (String::new(), String::new(), 0.0, src_url); }
    let (mut sigs, mut sc) = (Vec::new(), 0.0_f64);
    if dt == Some("imported") { sigs.push("imported"); sc += 1.0; }
    if src_url.starts_with("http://") || src_url.starts_with("https://") { sigs.push("source"); sc += 0.65; }
    if meta.contains_key("author") && !meta.contains_key("written_at") { sigs.push("author"); sc += 0.35; }
    if body.chars().count() >= 4500 && !body.contains("- **问**") { sigs.push("long"); sc += 0.35; }
    (if sc >= 0.95 { "auto".into() } else { String::new() }, sigs.join(","), sc, src_url)
}

pub fn is_kb_rel(vault: &Path, rel: &str) -> bool {
    let cfg = load_kb_config(vault);
    if cfg.declared.iter().any(|d| path_matches_prefix(rel, d)) || rel.starts_with("Clippings/") { return true; }
    fs::read_to_string(vault.join(rel)).ok().is_some_and(|txt| {
        let (m, b) = split_frontmatter(&txt);
        !classify_page(vault, &cfg, kb_auto_on(vault), rel, &zones::canon(vault, rel), &m, b).0.is_empty()
    })
}

#[derive(Debug, Clone)]
pub struct KbFolderSuggestion { pub folder: String, pub pages: usize, pub url: usize, pub long: usize }

pub fn suggest_folders(vault: &Path, limit: usize) -> Vec<KbFolderSuggestion> {
    let cfg = load_kb_config(vault);
    let mut stats: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    for e in WalkDir::new(vault).into_iter().filter_entry(|d| {
        let n = d.file_name().to_string_lossy();
        d.depth() == 0 || (!n.starts_with('.') && !matches!(n.as_ref(), "Clippings" | "迁移备份" | "node_modules" | "target"))
    }).flatten().filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md")) {
        let Ok(rel) = e.path().strip_prefix(vault).map(|p| p.to_string_lossy().replace('\\', "/")) else { continue; };
        let Some((folder, _)) = rel.rsplit_once('/') else { continue; };
        if cfg.declared.iter().any(|d| path_matches_prefix(folder, d)) { continue; }
        let cf = zones::canon(vault, folder);
        if cf.starts_with("05 时间日志") || cf.starts_with("90 系统文件") { continue; }
        let Ok(txt) = fs::read_to_string(e.path()) else { continue; };
        let (meta, body) = split_frontmatter(&txt);
        let st = stats.entry(folder.into()).or_default();
        st.0 += 1;
        if meta.values().any(|v| v.starts_with("http://") || v.starts_with("https://")) { st.1 += 1; }
        if body.chars().count() >= 3000 { st.2 += 1; }
        if matches!(meta.get("source").map(String::as_str), Some("lmemory-import" | "lmemory-correct" | "lmemory-learn")) { st.3 += 1; }
    }
    let mut out: Vec<_> = stats.into_iter().filter(|(_, (p, u, l, o))| *p >= 3 && o * 5 <= *p && (u * 5 >= p * 3 || l * 5 >= p * 3))
        .map(|(folder, (pages, url, long, _))| KbFolderSuggestion { folder, pages, url, long }).collect();
    out.sort_by(|a, b| b.pages.cmp(&a.pages).then_with(|| a.folder.cmp(&b.folder)));
    out.truncate(limit); out
}

fn html_to_markdown(html: &str) -> String {
    let no_sc = SCRIPT_STYLE_RE.replace_all(html, "");
    let wb = no_sc.replace("</p>", "\n\n").replace("<br>", "\n").replace("<br/>", "\n").replace("<br />", "\n").replace("</h1>", "\n\n").replace("</h2>", "\n\n").replace("</h3>", "\n\n").replace("</li>", "\n");
    HTML_TAG_RE.replace_all(&wb, "").replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
        .lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().into()
}

pub fn cli_kb(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let (mut vault, mut rest, mut i) = (vault_opt.map(Path::to_path_buf), Vec::new(), 0);
    while i < args.len() {
        if args[i] == "--vault" && i + 1 < args.len() { vault = Some(expand_tilde(&args[i + 1])); i += 2; }
        else { rest.push(args[i].clone()); i += 1; }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else { eprintln!("set LMEMORY_VAULT or pass --vault"); return 2; };
    let (sub, mut cfg) = (rest.first().map(String::as_str).unwrap_or("list"), load_kb_config(&v));
    let clean_f = |f: &str| f.replace('\\', "/").trim_matches('/').to_string();
    match sub {
        "list" => {
            if cfg.declared.is_empty() { println!("no knowledge-base folders declared ({KB_FILE})"); }
            else { for d in &cfg.declared {
                let cnt = WalkDir::new(v.join(d)).into_iter().flatten().filter(|e| e.file_type().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("md")).count();
                println!("{d}\t{cnt} pages");
            } }
            0
        }
        "add" => {
            if rest.len() < 2 { eprintln!("usage: lmemory kb add <folder...>"); return 2; }
            for f in &rest[1..] {
                let c = clean_f(f);
                let Ok(p) = zones::normalize_inside_vault(&v, &c) else { eprintln!("invalid folder: {f}"); return 2; };
                if !p.is_dir() { eprintln!("folder not found in vault: {c}"); return 1; }
                if !cfg.declared.contains(&c) { cfg.declared.push(c.clone()); }
                println!("added: {c}");
            }
            let _ = save_kb_config(&v, &cfg); 0
        }
        "remove" => { for f in &rest[1..] { let c = clean_f(f); cfg.declared.retain(|x| x != &c); println!("removed: {c}"); } let _ = save_kb_config(&v, &cfg); 0 }
        "mine" => { for f in &rest[1..] { let c = clean_f(f); if !cfg.mine.contains(&c) { cfg.mine.push(c.clone()); } println!("marked mine: {c}"); } let _ = save_kb_config(&v, &cfg); 0 }
        "unmine" => { for f in &rest[1..] { let c = clean_f(f); cfg.mine.retain(|x| x != &c); println!("unmarked mine: {c}"); } let _ = save_kb_config(&v, &cfg); 0 }
        "suggest" => {
            let sugs = suggest_folders(&v, 10);
            if sugs.is_empty() { println!("suggestions: none"); }
            else { for s in sugs { println!("{}\t{} pages ({} with URL, {} long)", s.folder, s.pages, s.url, s.long); } }
            0
        }
        "import" => {
            let (mut dest_f, mut force, mut files, mut j) = (zones::real(&v, "03 资料与证据/导入资料"), false, Vec::new(), 1);
            while j < rest.len() {
                match rest[j].as_str() { "--to" if j + 1 < rest.len() => { dest_f = clean_f(&rest[j + 1]); j += 2; } "--force" => { force = true; j += 1; } o => { files.push(expand_tilde(o)); j += 1; } }
            }
            if files.is_empty() { eprintln!("usage: lmemory kb import <files...> [--to FOLDER] [--force]"); return 2; }
            let Ok(out_dir) = zones::normalize_inside_vault(&v, &dest_f) else { eprintln!("target folder escapes vault: {dest_f}"); return 2; };
            let _ = fs::create_dir_all(&out_dir);
            for src in files {
                if !src.is_file() { eprintln!("file not found: {}", src.display()); return 1; }
                let (ext, stem) = (src.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase(), src.file_stem().and_then(|s| s.to_str()).unwrap_or("imported"));
                let dst = out_dir.join(format!("{stem}.md"));
                if dst.exists() && !force { eprintln!("already exists (pass --force): {}", dst.display()); continue; }
                let (body, tool) = match ext.as_str() {
                    "md" | "txt" => (fs::read_to_string(&src).unwrap_or_default(), "plain"),
                    "html" | "htm" | "xhtml" => (html_to_markdown(&fs::read_to_string(&src).unwrap_or_default()), "builtin-html"),
                    _ => {
                        let ss = src.to_string_lossy().into_owned();
                        let Some(pair) = [("markitdown", vec![ss.clone()]), ("pandoc", vec!["-t".into(), "gfm".into(), ss.clone()]), ("pdftotext", vec![ss, "-".into()])]
                            .into_iter().find_map(|(b, a)| Command::new(b).args(&a).output().ok().filter(|o| o.status.success()).map(|o| (String::from_utf8_lossy(&o.stdout).into_owned(), b)))
                        else { eprintln!("no converter (markitdown/pandoc/pdftotext) for {}", src.display()); return 1; };
                        pair
                    }
                };
                let h = first_heading(&body);
                let title = if h.is_empty() { stem } else { &h };
                let _ = atomic_write(&dst, format!("---\ntitle: \"{}\"\ntype: imported\nstatus: active\nsource_file: \"{}\"\nimported_at: {}\nimported_with: {tool}\n---\n\n{}\n", title.replace('"', "'"), src.display(), Utc::now().format("%Y-%m-%d"), body.trim()).as_bytes());
                println!("imported: {dest_f}/{stem}.md");
            }
            if !cfg.declared.contains(&dest_f) { cfg.declared.push(dest_f); let _ = save_kb_config(&v, &cfg); }
            let _ = env_flag_on("LMEMORY_KB_AUTO", true);
            0
        }
        o => { eprintln!("unknown kb subcommand: {o}"); 2 }
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*HTML_TAG_RE, &*SCRIPT_STYLE_RE] { let _ = re.as_str(); }
    assert_eq!(html_to_markdown("<style>body{color:red}</style><script>alert(1)</script><p>Hello</p>"), "Hello");
}
