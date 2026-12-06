use crate::config::expand_tilde;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const ZONES_EN_PSV: &str = include_str!("../skill/lmemory/scripts/zones_en.psv");
pub const DEFAULT_CANONICAL_PSV: &str = include_str!("../skill/lmemory/scripts/canonical_sources.psv");

#[derive(Debug, Clone)]
pub struct ZoneTable {
    pub lang: String,
    pub pairs: Vec<(String, String)>,
}

fn trim_rel(s: &str) -> String {
    s.replace('\\', "/").trim().trim_matches('/').to_string()
}

impl ZoneTable {
    pub fn load(vault: &Path) -> Self {
        let custom = env::var("LMEMORY_ZONES")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| expand_tilde(&s));
        let file = custom.unwrap_or_else(|| {
            let p1 = vault.join("lmemory-zones.psv");
            if p1.is_file() { p1 } else {
                let p2 = vault.join("krouter-zones.psv");
                if p2.is_file() { p2 } else { p1 }
            }
        });
        let raw = fs::read_to_string(file).unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Self {
        let mut lang = "zh".to_string();
        let mut pairs = Vec::new();
        for line in raw.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') { continue; }
            if let Some((left, right)) = s.split_once('|') {
                let (l, r) = (left.trim(), right.trim());
                if l.eq_ignore_ascii_case("@lang") {
                    let low = r.to_lowercase();
                    lang = if low.starts_with("en") {
                        "en".to_string()
                    } else if low.starts_with("zh") || low.is_empty() {
                        "zh".to_string()
                    } else {
                        low
                    };
                    continue;
                }
                let (dl, vr) = (trim_rel(l), trim_rel(r));
                if !dl.is_empty() && !vr.is_empty() { pairs.push((dl, vr)); }
            }
        }
        Self { lang, pairs }
    }

    pub fn real(&self, default_rel: &str) -> String {
        let clean = trim_rel(default_rel);
        if clean.is_empty() { return String::new(); }
        let mut sorted = self.pairs.clone();
        sorted.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        for (src, dst) in sorted {
            if clean == src { return dst; }
            if let Some(rest) = clean.strip_prefix(&(src + "/")) {
                return format!("{dst}/{rest}");
            }
        }
        clean
    }

    pub fn canon(&self, vault_rel: &str) -> String {
        let clean = trim_rel(vault_rel);
        if clean.is_empty() { return String::new(); }
        let mut sorted = self.pairs.clone();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
        for (src, dst) in sorted {
            if clean == dst { return src; }
            if let Some(rest) = clean.strip_prefix(&(dst + "/")) {
                return format!("{src}/{rest}");
            }
        }
        clean
    }
}

pub fn lang(vault: &Path) -> String { ZoneTable::load(vault).lang }
pub fn real(vault: &Path, default_rel: &str) -> String { ZoneTable::load(vault).real(default_rel) }
pub fn canon(vault: &Path, vault_rel: &str) -> String { ZoneTable::load(vault).canon(vault_rel) }

pub fn path(vault: &Path, default_rel: &str) -> PathBuf {
    let r = real(vault, default_rel);
    if r.is_empty() { vault.to_path_buf() } else { vault.join(r) }
}

fn localized_sub(vault: &Path, default_rel: &str, zh_tail: &str, en_tail: &str) -> String {
    let z = ZoneTable::load(vault);
    let r = z.real(default_rel);
    if z.lang != "zh" {
        if let Some(prefix) = r.strip_suffix(zh_tail) {
            return format!("{prefix}{en_tail}");
        }
        if let Some((_, short_zh)) = zh_tail.rsplit_once('/') {
            if let Some((_, short_en)) = en_tail.rsplit_once('/') {
                if let Some(prefix) = r.strip_suffix(&format!("/{short_zh}")) {
                    return format!("{prefix}/{short_en}");
                }
            }
        }
    }
    r
}

pub fn skills_rel(vault: &Path) -> String { localized_sub(vault, "02 经验与方法/技能", "/技能", "/Skills") }
pub fn experience_rel(vault: &Path) -> String { real(vault, "02 经验与方法/经验卡") }
pub fn guardrails_rel(vault: &Path) -> String { localized_sub(vault, "02 经验与方法/防错规则", "/防错规则", "/Guardrails") }
pub fn guardrails_global_rel(vault: &Path) -> String { localized_sub(vault, "02 经验与方法/防错规则/通用", "/防错规则/通用", "/Guardrails/Global") }

pub fn guardrails_project_rel(vault: &Path, project_slug: &str) -> String {
    let dir = localized_sub(vault, "02 经验与方法/防错规则/项目", "/防错规则/项目", "/Guardrails/Projects");
    let slug = project_slug.trim().trim_matches('/');
    if slug.is_empty() { dir } else { format!("{dir}/{slug}") }
}

pub fn normalize_inside_vault(vault: &Path, rel: &str) -> Result<PathBuf, String> {
    let clean = rel.replace('\\', "/");
    let rel_path = Path::new(clean.trim_start_matches('/'));
    for comp in rel_path.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err(format!("path escapes vault: {rel}"));
        }
    }
    let vault_canon = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let candidate = vault_canon.join(rel_path);
    if candidate.exists() {
        let cand_canon = fs::canonicalize(&candidate).map_err(|e| e.to_string())?;
        if !cand_canon.starts_with(&vault_canon) {
            return Err(format!("resolved symlink escapes vault: {rel}"));
        }
    }
    Ok(vault.join(rel_path))
}

pub fn cli_zones(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("usage: lmemory zones <real|install-path|lang> <VAULT> [REL]");
        return 2;
    }
    let sub = args[0].as_str();
    let vault = expand_tilde(&args[1]);
    match sub {
        "lang" => { println!("{}", lang(&vault)); 0 }
        "real" if args.len() >= 3 => { println!("{}", path(&vault, &args[2]).display()); 0 }
        "install-path" if args.len() >= 3 => match normalize_inside_vault(&vault, &real(&vault, &args[2])) {
            Ok(p) => { println!("{}", p.display()); 0 }
            Err(e) => { eprintln!("{e}"); 2 }
        },
        _ => { eprintln!("usage: lmemory zones <real|install-path|lang> <VAULT> [REL]"); 2 }
    }
}
