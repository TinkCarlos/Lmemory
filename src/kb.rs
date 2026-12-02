use crate::config::{atomic_write, env_flag_on, expand_tilde, vault_settings};
use crate::markdown::{first_heading, split_frontmatter};
use crate::zones;
use chrono::Utc;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

pub const KB_FILE: &str = "lmemory-kb.txt";

static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static SCRIPT_STYLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>").unwrap()
});

#[derive(Debug, Clone, Default)]
pub struct KbConfig {
    pub declared: Vec<String>,
    pub mine: Vec<String>,
}

pub fn load_kb_config(vault: &Path) -> KbConfig {
    let mut cfg = KbConfig::default();
    let p = vault.join(KB_FILE);
    if let Ok(raw) = fs::read_to_string(p) {
        for line in raw.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            if let Some(m) = s.strip_prefix('!') {
                let clean = m.trim().replace('\\', "/").trim_matches('/').to_string();
                if !clean.is_empty() && !cfg.mine.contains(&clean) {
                    cfg.mine.push(clean);
                }
            } else {
                let clean = s.replace('\\', "/").trim_matches('/').to_string();
                if !clean.is_empty() && !cfg.declared.contains(&clean) {
                    cfg.declared.push(clean);
                }
            }
        }
    }
    cfg
}

pub fn save_kb_config(vault: &Path, cfg: &KbConfig) -> std::io::Result<()> {
    let mut lines = Vec::new();
    for d in &cfg.declared {
        lines.push(d.clone());
    }
    for m in &cfg.mine {
        lines.push(format!("!{m}"));
    }
    let body = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    atomic_write(&vault.join(KB_FILE), body.as_bytes())
}

pub fn declared(vault: &Path) -> Vec<String> {
    load_kb_config(vault).declared
}

pub fn kb_auto_on(vault: &Path) -> bool {
    if let Ok(v) = std::env::var("LMEMORY_KB_AUTO") {
        let low = v.trim().to_lowercase();
        if matches!(low.as_str(), "0" | "off" | "false" | "no") {
            return false;
        }
        if matches!(low.as_str(), "1" | "on" | "true" | "yes") {
            return true;
        }
    }
    let st = vault_settings(vault);
    !matches!(
        st.get("kb_auto").map(|s| s.to_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn path_matches_prefix(rel: &str, prefix: &str) -> bool {
    rel == prefix || rel.starts_with(&format!("{prefix}/"))
}

pub fn is_marked_mine(cfg: &KbConfig, rel: &str) -> bool {
    cfg.mine.iter().any(|m| path_matches_prefix(rel, m))
}

/// Classify a page into `""` (user's own memory), `"declared"`, `"clippings"`, or `"auto"`,
/// returning `(kb_kind, signals, score, source_url)`.
pub fn classify_page(
    _vault: &Path,
    cfg: &KbConfig,
    auto_on: bool,
    rel: &str,
    canon_rel: &str,
    meta: &BTreeMap<String, String>,
    body: &str,
) -> (String, String, f64, String) {
    let mut source_url = String::new();
    for k in [
        "source_url",
        "url",
        "link",
        "original",
        "source_file",
        "来源",
        "原文",
        "source",
    ] {
        if let Some(v) = meta.get(k) {
            let v = v.trim();
            if !v.is_empty()
                && !matches!(
                    v,
                    "lmemory-import"
                        | "krouter-import"
                        | "lmemory-mcp"
                        | "lmemory-correct"
                        | "lmemory-learn"
                        | "lmemory-skills"
                        | "lmemory-capture"
                        | "lmemory-hook"
                        | "lmemory-claude-mem"
                )
            {
                source_url = v.to_string();
                break;
            }
        }
    }

    if cfg.declared.iter().any(|d| path_matches_prefix(rel, d)) {
        return ("declared".to_string(), "declared".to_string(), 1.0, source_url);
    }
    if rel.starts_with("Clippings/") || canon_rel.starts_with("Clippings/") {
        return (
            "clippings".to_string(),
            "clippings".to_string(),
            1.0,
            source_url,
        );
    }
    if is_marked_mine(cfg, rel) || !auto_on {
        return (String::new(), String::new(), 0.0, source_url);
    }
    // Own-memory pages are NEVER auto-classified as external KB
    if matches!(
        meta.get("type").map(|s| s.as_str()),
        Some(
            "session-excerpt"
                | "correction"
                | "correction-candidates"
                | "agent-notes"
                | "experience-card"
                | "lmemory-skill"
                | "daily-log"
                | "automation-log"
        )
    ) {
        return (String::new(), String::new(), 0.0, source_url);
    }
    if canon_rel.starts_with("02 经验与方法/")
        || canon_rel.starts_with("05 时间日志/")
        || canon_rel.starts_with("90 系统文件/")
        || canon_rel == "Agent第二大脑.md"
        || canon_rel == "AGENTS.md"
    {
        if meta.get("type").map(|s| s.as_str()) != Some("imported") {
            return (String::new(), String::new(), 0.0, source_url);
        }
    }

    let mut signals = Vec::new();
    let mut score: f64 = 0.0;
    if meta.get("type").map(|s| s.as_str()) == Some("imported") {
        signals.push("imported");
        score += 1.0;
    }
    if source_url.starts_with("http://") || source_url.starts_with("https://") {
        signals.push("source");
        score += 0.65;
    }
    if meta.contains_key("author") && !meta.contains_key("written_at") {
        signals.push("author");
        score += 0.35;
    }
    if body.chars().count() >= 4500 && !body.contains("- **问**") {
        signals.push("long");
        score += 0.35;
    }
    if score >= 0.95 {
        ("auto".to_string(), signals.join(","), score, source_url)
    } else {
        (String::new(), signals.join(","), score, source_url)
    }
}

pub fn is_kb_rel(vault: &Path, rel: &str) -> bool {
    let cfg = load_kb_config(vault);
    if cfg.declared.iter().any(|d| path_matches_prefix(rel, d)) || rel.starts_with("Clippings/") {
        return true;
    }
    let p = vault.join(rel);
    if let Ok(txt) = fs::read_to_string(p) {
        let (meta, body) = split_frontmatter(&txt);
        let canon_rel = zones::canon(vault, rel);
        let (kind, _, _, _) =
            classify_page(vault, &cfg, kb_auto_on(vault), rel, &canon_rel, &meta, body);
        return !kind.is_empty();
    }
    false
}

#[derive(Debug, Clone)]
pub struct KbFolderSuggestion {
    pub folder: String,
    pub pages: usize,
    pub url: usize,
    pub long: usize,
}

pub fn suggest_folders(vault: &Path, limit: usize) -> Vec<KbFolderSuggestion> {
    let cfg = load_kb_config(vault);
    let mut stats: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new(); // (pages, url, long, own)
    for entry in WalkDir::new(vault)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0
                || (!name.starts_with('.')
                    && !matches!(
                        name.as_ref(),
                        "Clippings" | "迁移备份" | "node_modules" | "target"
                    ))
        })
        .flatten()
    {
        if !entry.file_type().is_file()
            || entry.path().extension().and_then(|s| s.to_str()) != Some("md")
        {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(vault) else {
            continue;
        };
        let rel = rel_path.to_string_lossy().replace('\\', "/");
        let Some((folder, _)) = rel.rsplit_once('/') else {
            continue;
        };
        if cfg.declared.iter().any(|d| path_matches_prefix(folder, d)) {
            continue;
        }
        let canon_folder = zones::canon(vault, folder);
        if canon_folder.starts_with("05 时间日志") || canon_folder.starts_with("90 系统文件") {
            continue;
        }
        let Ok(txt) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let (meta, body) = split_frontmatter(&txt);
        let e = stats.entry(folder.to_string()).or_default();
        e.0 += 1;
        if meta
            .values()
            .any(|v| v.starts_with("http://") || v.starts_with("https://"))
        {
            e.1 += 1;
        }
        if body.chars().count() >= 3000 {
            e.2 += 1;
        }
        if matches!(
            meta.get("source").map(|s| s.as_str()),
            Some("lmemory-import" | "lmemory-correct" | "lmemory-learn")
        ) {
            e.3 += 1;
        }
    }
    let mut out = Vec::new();
    for (folder, (pages, url, long, own)) in stats {
        if pages >= 3 && own * 5 <= pages && (url * 5 >= pages * 3 || long * 5 >= pages * 3) {
            out.push(KbFolderSuggestion {
                folder,
                pages,
                url,
                long,
            });
        }
    }
    out.sort_by(|a, b| b.pages.cmp(&a.pages).then_with(|| a.folder.cmp(&b.folder)));
    out.truncate(limit);
    out
}

fn html_to_markdown(html: &str) -> String {
    let no_script = SCRIPT_STYLE_RE.replace_all(html, "");
    let with_breaks = no_script
        .replace("</p>", "\n\n")
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</h1>", "\n\n")
        .replace("</h2>", "\n\n")
        .replace("</h3>", "\n\n")
        .replace("</li>", "\n");
    let stripped = HTML_TAG_RE.replace_all(&with_breaks, "");
    stripped
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

pub fn cli_kb(vault_opt: Option<&Path>, args: &[String]) -> i32 {
    let mut vault = vault_opt.map(Path::to_path_buf);
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--vault" && i + 1 < args.len() {
            vault = Some(expand_tilde(&args[i + 1]));
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    let Some(v) = vault.or_else(|| crate::config::vault_path(None)) else {
        eprintln!("set LMEMORY_VAULT or pass --vault");
        return 2;
    };
    let sub = rest.first().map(|s| s.as_str()).unwrap_or("list");
    let mut cfg = load_kb_config(&v);
    match sub {
        "list" => {
            if cfg.declared.is_empty() {
                println!("no knowledge-base folders declared ({KB_FILE})");
            } else {
                for d in &cfg.declared {
                    let dir = v.join(d);
                    let cnt = if dir.is_dir() {
                        WalkDir::new(&dir)
                            .into_iter()
                            .flatten()
                            .filter(|e| {
                                e.file_type().is_file()
                                    && e.path().extension().and_then(|s| s.to_str()) == Some("md")
                            })
                            .count()
                    } else {
                        0
                    };
                    println!("{d}\t{cnt} pages");
                }
            }
            0
        }
        "add" => {
            if rest.len() < 2 {
                eprintln!("usage: lmemory kb add <folder...>");
                return 2;
            }
            for f in &rest[1..] {
                let clean = f.replace('\\', "/").trim_matches('/').to_string();
                let Ok(p) = zones::normalize_inside_vault(&v, &clean) else {
                    eprintln!("invalid folder: {f}");
                    return 2;
                };
                if !p.is_dir() {
                    eprintln!("folder not found in vault: {clean}");
                    return 1;
                }
                if !cfg.declared.contains(&clean) {
                    cfg.declared.push(clean.clone());
                }
                println!("added: {clean}");
            }
            let _ = save_kb_config(&v, &cfg);
            0
        }
        "remove" => {
            for f in &rest[1..] {
                let clean = f.replace('\\', "/").trim_matches('/').to_string();
                cfg.declared.retain(|x| x != &clean);
                println!("removed: {clean}");
            }
            let _ = save_kb_config(&v, &cfg);
            0
        }
        "mine" => {
            for f in &rest[1..] {
                let clean = f.replace('\\', "/").trim_matches('/').to_string();
                if !cfg.mine.contains(&clean) {
                    cfg.mine.push(clean.clone());
                }
                println!("marked mine: {clean}");
            }
            let _ = save_kb_config(&v, &cfg);
            0
        }
        "unmine" => {
            for f in &rest[1..] {
                let clean = f.replace('\\', "/").trim_matches('/').to_string();
                cfg.mine.retain(|x| x != &clean);
                println!("unmarked mine: {clean}");
            }
            let _ = save_kb_config(&v, &cfg);
            0
        }
        "suggest" => {
            let sugs = suggest_folders(&v, 10);
            if sugs.is_empty() {
                println!("suggestions: none");
            } else {
                for s in sugs {
                    println!(
                        "{}\t{} pages ({} with URL, {} long)",
                        s.folder, s.pages, s.url, s.long
                    );
                }
            }
            0
        }
        "import" => {
            let mut dest_folder = zones::real(&v, "03 资料与证据/导入资料");
            let mut force = false;
            let mut files: Vec<PathBuf> = Vec::new();
            let mut j = 1;
            while j < rest.len() {
                match rest[j].as_str() {
                    "--to" if j + 1 < rest.len() => {
                        dest_folder = rest[j + 1].replace('\\', "/").trim_matches('/').to_string();
                        j += 2;
                    }
                    "--force" => {
                        force = true;
                        j += 1;
                    }
                    other => {
                        files.push(expand_tilde(other));
                        j += 1;
                    }
                }
            }
            if files.is_empty() {
                eprintln!("usage: lmemory kb import <files...> [--to FOLDER] [--force]");
                return 2;
            }
            let Ok(out_dir) = zones::normalize_inside_vault(&v, &dest_folder) else {
                eprintln!("target folder escapes vault: {dest_folder}");
                return 2;
            };
            let _ = fs::create_dir_all(&out_dir);
            for src in files {
                if !src.is_file() {
                    eprintln!("file not found: {}", src.display());
                    return 1;
                }
                let ext = src
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let stem = src
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("imported");
                let dst = out_dir.join(format!("{stem}.md"));
                if dst.exists() && !force {
                    eprintln!("already exists (pass --force): {}", dst.display());
                    continue;
                }
                let (body, tool) = match ext.as_str() {
                    "md" | "txt" => (fs::read_to_string(&src).unwrap_or_default(), "plain"),
                    "html" | "htm" | "xhtml" => (
                        html_to_markdown(&fs::read_to_string(&src).unwrap_or_default()),
                        "builtin-html",
                    ),
                    _ => {
                        let mut conv = None;
                        for (bin, args) in [
                            ("markitdown", vec![src.to_string_lossy().to_string()]),
                            (
                                "pandoc",
                                vec![
                                    "-t".to_string(),
                                    "gfm".to_string(),
                                    src.to_string_lossy().to_string(),
                                ],
                            ),
                            (
                                "pdftotext",
                                vec![src.to_string_lossy().to_string(), "-".to_string()],
                            ),
                        ] {
                            if let Ok(out) = Command::new(bin).args(&args).output() {
                                if out.status.success() {
                                    conv = Some((
                                        String::from_utf8_lossy(&out.stdout).to_string(),
                                        bin,
                                    ));
                                    break;
                                }
                            }
                        }
                        match conv {
                            Some(pair) => pair,
                            None => {
                                eprintln!(
                                    "no converter (markitdown/pandoc/pdftotext) for {}",
                                    src.display()
                                );
                                return 1;
                            }
                        }
                    }
                };
                let title = {
                    let h = first_heading(&body);
                    if h.is_empty() {
                        stem.to_string()
                    } else {
                        h
                    }
                };
                let now = Utc::now().format("%Y-%m-%d").to_string();
                let page = format!(
                    "---\ntitle: \"{}\"\ntype: imported\nstatus: active\nsource_file: \"{}\"\nimported_at: {}\nimported_with: {}\n---\n\n{}\n",
                    title.replace('"', "'"),
                    src.display(),
                    now,
                    tool,
                    body.trim()
                );
                let _ = atomic_write(&dst, page.as_bytes());
                println!("imported: {}/{stem}.md", dest_folder);
            }
            if !cfg.declared.contains(&dest_folder) {
                cfg.declared.push(dest_folder);
                let _ = save_kb_config(&v, &cfg);
            }
            if !env_flag_on("LMEMORY_KB_AUTO", true) {
                // no-op
            }
            0
        }
        _ => {
            eprintln!("unknown kb subcommand: {sub}");
            2
        }
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*HTML_TAG_RE, &*SCRIPT_STYLE_RE] {
        let _ = re.as_str();
    }
    assert_eq!(
        html_to_markdown("<style>body{color:red}</style><script>alert(1)</script><p>Hello</p>"),
        "Hello"
    );
}
