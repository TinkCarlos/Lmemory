//! Lossless, opt-in transport for a private stdio connection to a co-located vault.
//! Only encode the final authorized receipt. Never accept a path or a line from the client.
use crate::config::sha256_hex;
use std::collections::VecDeque;
use std::path::{Component, Path};

const HISTORY: usize = 1024;
const MAX_PAGE: u64 = 1 << 20;
const IMPORTED: &str = "log status=imported";

#[derive(Default)]
pub(crate) struct Delta {
    recent: VecDeque<String>,
}

fn page_text(root: &Path, rel: &str) -> Option<String> {
    if crate::redact::redact_enabled()
        || !Path::new(rel)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return None;
    }
    let path = root.join(rel).canonicalize().ok()?;
    if !path.starts_with(root) || path.extension()? != "md" {
        return None;
    }
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_PAGE {
        return None;
    }
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_PAGE + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= MAX_PAGE as usize).then_some(text)
}

// Span offsets count UTF-8 bytes in the same trim/join representation as the renderer.
// Do not assume a citation starts at the first byte of a Markdown line.
fn span(row: &str, page: &str) -> Option<String> {
    let (line, quote) = row.strip_prefix("  L")?.split_once(": ")?;
    let start = line.parse::<usize>().ok()?.checked_sub(1)?;
    let (tag, text) = [
        ('a', "**答**："),
        ('q', "- **问**："),
        ('A', "**A**: "),
        ('Q', "- **Q**: "),
    ]
    .into_iter()
    .find_map(|(tag, prefix)| quote.strip_prefix(prefix).map(|s| (tag, s)))?;
    let body = text.strip_suffix('…').unwrap_or(text);
    if body.len() < 24 {
        return None;
    }
    let normalized = page
        .lines()
        .skip(start)
        .take(128)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let offset = normalized.find(body)?;
    let suffix = if text.len() == body.len() { "" } else { "…" };
    Some(format!("@{tag}{line}:{offset}:{}{suffix}", body.len()))
}

impl Delta {
    fn reference(&mut self, row: &str) -> Option<usize> {
        if !(32..=8192).contains(&row.len()) {
            return None;
        }
        let key = sha256_hex(row.as_bytes());
        let previous = self.recent.iter().position(|h| h == &key);
        if self.recent.len() == HISTORY {
            self.recent.pop_back();
        }
        self.recent.push_front(key);
        previous
    }

    pub(crate) fn encode(&mut self, vault: &Path, text: &str) -> String {
        if !(256..(1 << 20)).contains(&text.len()) || !text.starts_with("memory: ") {
            return text.to_owned();
        }
        let Ok(root) = vault.canonicalize() else {
            return text.to_owned();
        };
        let mut encoded = format!("@LD1:{}", &sha256_hex(text.as_bytes())[..32]);
        let mut current = None;
        let mut source = None;
        for row in text.split('\n') {
            encoded.push('\n');
            let header = row
                .strip_prefix("- ")
                .and_then(|s| s.rsplit_once(" tier="))
                .filter(|(path, _)| path.ends_with(".md"));
            if let Some((rel, _)) = header {
                current = Some(rel);
                source = None;
            }
            if let Some(index) = self.reference(row) {
                encoded.push_str(&format!("@r{index}"));
            } else if let Some((rel, attrs)) = header {
                // The address is only a lookup hint; the full receipt digest checks reconstruction.
                let key = &sha256_hex(rel.as_bytes())[..12];
                if let Some(rest) = attrs.strip_prefix(IMPORTED) {
                    encoded.push_str(&format!("@i{key}{rest}"));
                } else {
                    encoded.push_str(&format!("@p{key} {attrs}"));
                }
            } else {
                if row.starts_with("  L") {
                    if let Some(rel) = current {
                        let page = source.get_or_insert_with(|| page_text(&root, rel));
                        if let Some(token) = page.as_deref().and_then(|s| span(row, s)) {
                            encoded.push_str(&token);
                            continue;
                        }
                    }
                }
                if row.starts_with('@') {
                    encoded.push('@');
                }
                encoded.push_str(row);
            }
        }
        encoded
    }
}
