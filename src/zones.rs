use crate::config::expand_tilde;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const ZONES_EN_PSV: &str = include_str!("../skill/lmemory/scripts/zones_en.psv");
pub const DEFAULT_CANONICAL_PSV: &str = include_str!("../skill/lmemory/scripts/canonical_sources.psv");

#[derive(Debug, Clone)]
pub struct ZoneTable {
    pub lang: &'static str,
    pub pairs: Vec<(String, String)>, // (default_prefix, vault_prefix)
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
            if p1.is_file() {
                p1
            } else {
                let p2 = vault.join("krouter-zones.psv");
                if p2.is_file() { p2 } else { p1 }
            }
        });
        let raw = fs::read_to_string(file).unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Self {
        let mut lang = "zh";
        let mut pairs = Vec::new();
        for line in raw.lines() {
            let s = line.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            if let Some((left, right)) = s.split_once('|') {
                let l = left.trim();
                let r = right.trim();
                if l.eq_ignore_ascii_case("@lang") {
                    if r.to_lowercase().starts_with("en") {
                        lang = "en";
                    } else {
                        lang = "zh";
                    }
                    continue;
                }
                let dl = trim_rel(l);
                let vr = trim_rel(r);
                if !dl.is_empty() && !vr.is_empty() {
                    pairs.push((dl, vr));
                }
            }
        }
        Self { lang, pairs }
    }

    pub fn real(&self, default_rel: &str) -> String {
        let clean = trim_rel(default_rel);
        if clean.is_empty() {
            return String::new();
        }
        let mut sorted = self.pairs.clone();
        sorted.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        for (src, dst) in sorted {
            if clean == src {
                return dst;
            }
            if let Some(rest) = clean.strip_prefix(&(src + "/")) {
                return format!("{dst}/{rest}");
            }
        }
        clean
    }

    pub fn canon(&self, vault_rel: &str) -> String {
        let clean = trim_rel(vault_rel);
        if clean.is_empty() {
            return String::new();
        }
        let mut sorted = self.pairs.clone();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
        for (src, dst) in sorted {
            if clean == dst {
                return src;
            }
            if let Some(rest) = clean.strip_prefix(&(dst + "/")) {
                return format!("{src}/{rest}");
            }
        }
        clean
    }
}

pub fn lang(vault: &Path) -> &'static str {
    ZoneTable::load(vault).lang
}

pub fn real(vault: &Path, default_rel: &str) -> String {
    ZoneTable::load(vault).real(default_rel)
}

pub fn canon(vault: &Path, vault_rel: &str) -> String {
    ZoneTable::load(vault).canon(vault_rel)
}

pub fn path(vault: &Path, default_rel: &str) -> PathBuf {
    let r = real(vault, default_rel);
    if r.is_empty() {
        vault.to_path_buf()
    } else {
        vault.join(r)
    }
}

pub fn skills_rel(vault: &Path) -> String {
    let z = ZoneTable::load(vault);
    let r = z.real("02 经验与方法/技能");
    if z.lang == "en" && r.ends_with("/技能") {
        format!("{}/Skills", &r[..r.len() - "/技能".len()])
    } else {
        r
    }
}

pub fn experience_rel(vault: &Path) -> String {
    real(vault, "02 经验与方法/经验卡")
}

pub fn guardrails_rel(vault: &Path) -> String {
    let z = ZoneTable::load(vault);
    let r = z.real("02 经验与方法/防错规则");
    if z.lang == "en" && r.ends_with("/防错规则") {
        format!("{}/Guardrails", &r[..r.len() - "/防错规则".len()])
    } else {
        r
    }
}

pub fn guardrails_global_rel(vault: &Path) -> String {
    let z = ZoneTable::load(vault);
    let r = z.real("02 经验与方法/防错规则/通用");
    if z.lang == "en" && r.ends_with("/防错规则/通用") {
        format!("{}/Guardrails/Global", &r[..r.len() - "/防错规则/通用".len()])
    } else if z.lang == "en" && r.ends_with("/通用") {
        format!("{}/Global", &r[..r.len() - "/通用".len()])
    } else {
        r
    }
}

pub fn guardrails_project_rel(vault: &Path, project_slug: &str) -> String {
    let z = ZoneTable::load(vault);
    let base = z.real("02 经验与方法/防错规则/项目");
    let dir = if z.lang == "en" && base.ends_with("/防错规则/项目") {
        format!("{}/Guardrails/Projects", &base[..base.len() - "/防错规则/项目".len()])
    } else if z.lang == "en" && base.ends_with("/项目") {
        format!("{}/Projects", &base[..base.len() - "/项目".len()])
    } else {
        base
    };
    let slug = project_slug.trim().trim_matches('/');
    if slug.is_empty() {
        dir
    } else {
        format!("{dir}/{slug}")
    }
}

pub fn normalize_inside_vault(vault: &Path, rel: &str) -> Result<PathBuf, String> {
    let clean = rel.replace('\\', "/");
    let rel_path = Path::new(clean.trim_start_matches('/'));
    for comp in rel_path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path escapes vault: {rel}"));
            }
            _ => {}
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
        "lang" => {
            println!("{}", lang(&vault));
            0
        }
        "real" if args.len() >= 3 => {
            println!("{}", path(&vault, &args[2]).display());
            0
        }
        "install-path" if args.len() >= 3 => {
            let r = real(&vault, &args[2]);
            match normalize_inside_vault(&vault, &r) {
                Ok(p) => {
                    println!("{}", p.display());
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            }
        }
        _ => {
            eprintln!("usage: lmemory zones <real|install-path|lang> <VAULT> [REL]");
            2
        }
    }
}
