use crate::redact::unwrap_user_text;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

static FILE_ANCHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b[a-z0-9_.-]+\.(?:py|rs|js|mjs|cjs|ts|tsx|jsx|md|json|jsonl|yml|yaml|toml|sh|sql|psv|html|css|vue|go|java|kt|swift|plist|lock|env)\b").unwrap()
});
static FLAG_ANCHOR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|\s)(--[a-zA-Z0-9][a-zA-Z0-9_-]+)").unwrap());
static IDENT_ANCHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\b(?:[A-Za-z]+_[A-Za-z0-9_]+|[a-z]+[A-Z][A-Za-z0-9]+|[A-Z][a-z0-9]+[A-Z][A-Za-z0-9]*|[A-Z]{2,}[0-9A-Z_-]*|v?\d+\.\d+(?:\.\d+)+|\d{4,})\b").unwrap()
});
static DIGIT_ALPHA_GLUE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(\d+[a-z]?)([a-z]{2,})$").unwrap());
static UPPER_SNAKE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?-u:\b)[A-Z][A-Z0-9]*_[A-Z0-9_]+(?-u:\b)").unwrap());
static SEPARATE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)分别|各自|逐项|逐一|\b(?:respectively|separately|individually|for each|chacun|jeweils|cada uno|それぞれ)\b").unwrap()
});

#[inline]
pub fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF | 0x2A700..=0x2B73F
    )
}

#[inline]
pub fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

#[inline]
pub fn is_katakana(c: char) -> bool {
    matches!(c as u32, 0x30A0..=0x30FF | 0x31F0..=0x31FF)
}

#[inline]
pub fn is_hiragana_only(tok: &str) -> bool {
    !tok.is_empty() && tok.chars().all(|c| matches!(c as u32, 0x3040..=0x309F | 0x30FC))
}

#[inline]
fn nospace_class(c: char) -> u8 {
    let u = c as u32;
    if is_cjk(c) {
        1
    } else if matches!(u, 0x3040..=0x309F) {
        2
    } else if matches!(u, 0x0E00..=0x0E7F | 0x0E80..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x0F00..=0x0FFF) {
        3
    } else {
        0
    }
}

#[inline]
fn is_nospace_script(c: char) -> bool {
    nospace_class(c) != 0
}

/// NFKC + lowercase + diacritic folding on Latin blocks only (preserves Hangul, Kana, Thai, Devanagari, Bengali, Arabic marks).
pub fn fold_text(text: &str) -> String {
    let s: String = text.nfkc().collect::<String>().to_lowercase();
    if s.is_ascii() {
        return s;
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'ß' => out.push_str("ss"),
            'ø' => out.push('o'),
            'ð' => out.push('d'),
            'þ' => out.push_str("th"),
            'ł' => out.push('l'),
            'đ' => out.push('d'),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            c if (c as u32) < 128 => out.push(c),
            c if matches!(c as u32, 0x00C0..=0x024F | 0x1E00..=0x1EFF) => {
                for d in c.nfd() {
                    if !is_combining_mark(d) {
                        out.push(d);
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[inline]
pub fn fold_latin(text: &str) -> String {
    fold_text(text)
}

fn push_grapheme_ngrams(span: &str, out: &mut Vec<String>) {
    let gs: Vec<&str> = span.graphemes(true).collect();
    if gs.len() <= 1 {
        if let Some(&g) = gs.first() {
            if g.chars().any(|c| c.is_alphanumeric()) {
                out.push(g.to_string());
            }
        }
        return;
    }
    for w in gs.windows(2) {
        out.push(format!("{}{}", w[0], w[1]));
    }
    // Emit grapheme trigrams for Southeast Asian scripts so base+mark clusters preserve syllable context.
    if gs.len() >= 3
        && gs[0].chars().next().is_some_and(|c| {
            matches!(c as u32, 0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF)
        })
    {
        for w in gs.windows(3) {
            out.push(format!("{}{}{}", w[0], w[1], w[2]));
        }
    }
}

pub fn is_en_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "a" | "an" | "the"
            | "is" | "are" | "was" | "were" | "be" | "been" | "being" | "am"
            | "do" | "does" | "did" | "done"
            | "has" | "have" | "had"
            | "can" | "could" | "will" | "would" | "shall" | "should" | "may" | "might" | "must"
            | "what" | "where" | "when" | "why" | "who" | "whom" | "whose" | "which" | "how"
            | "this" | "that" | "these" | "those" | "it" | "its"
            | "of" | "to" | "in" | "on" | "at" | "by" | "for" | "with" | "from" | "as" | "into" | "about"
            | "and" | "or" | "but" | "if" | "so" | "than" | "then" | "there" | "here"
            | "she" | "he" | "they" | "her" | "his" | "their" | "we" | "you" | "my" | "your" | "our"
            | "me" | "him" | "them" | "us"
    )
}

/// Conservative ASCII lowercase English plural/3rd-person-singular stemmer (skips identifiers/digits/non-ASCII).
pub fn english_stem(word: &str) -> Option<String> {
    if word.len() < 4 || !word.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if word.len() >= 5 && word.ends_with("ies") {
        return Some(format!("{}y", &word[..word.len() - 3]));
    }
    if ["ches", "shes", "xes", "zes", "oes"].iter().any(|s| word.ends_with(s)) {
        return Some(word[..word.len() - 2].to_string());
    }
    if word.ends_with('s') && !["ss", "us", "is", "os", "as", "ys"].iter().any(|s| word.ends_with(s)) {
        return Some(word[..word.len() - 1].to_string());
    }
    None
}

fn emit_identifier_parts(raw_word: &str, out: &mut Vec<String>) {
    let trimmed = raw_word.trim_matches('_');
    if trimmed.is_empty() {
        return;
    }
    out.push(trimmed.to_string());
    if !trimmed.contains('_') {
        if let Some(stem) = english_stem(trimmed) {
            if stem != trimmed {
                out.push(stem);
            }
        }
    }
    if trimmed.contains('_') {
        for part in trimmed.split('_') {
            if part.chars().count() >= 2 {
                out.push(part.to_string());
            }
        }
    } else if let Some(caps) = DIGIT_ALPHA_GLUE_RE.captures(trimmed) {
        out.push(caps[1].to_string());
        if caps[2].len() >= 2 {
            out.push(caps[2].to_string());
        }
    }
}

/// Language-agnostic tokenizer:
/// - Scans contiguous runs of no-space scripts (CJK, Kana, Thai, Lao, Khmer, Myanmar, Tibetan) into grapheme 2/3-grams
/// - Segments all other Unicode scripts (Latin, Cyrillic, Hangul, Devanagari, Bengali, Arabic, Tamil, etc.) via UAX #29 `unicode_words()`.
pub fn tokens(text: &str) -> Vec<String> {
    let norm = fold_text(text);
    let mut out = Vec::new();
    let mut ns_buf = String::new();
    let mut sp_buf = String::new();
    let flush_sp = |buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        for word in buf.unicode_words() {
            emit_identifier_parts(word, out);
        }
        buf.clear();
    };
    let flush_ns = |buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        push_grapheme_ngrams(buf, out);
        buf.clear();
    };
    let mut cur_cls: u8 = 0;
    for g in norm.graphemes(true) {
        let cls = g.chars().next().map_or(0, nospace_class);
        if cls != 0 {
            flush_sp(&mut sp_buf, &mut out);
            if cur_cls != cls {
                flush_ns(&mut ns_buf, &mut out);
                cur_cls = cls;
            }
            ns_buf.push_str(g);
        } else {
            flush_ns(&mut ns_buf, &mut out);
            cur_cls = 0;
            // Separate Katakana runs from adjacent ASCII/Cyrillic/Hangul inside sp_buf.
            let g_kata = g.chars().next().is_some_and(is_katakana);
            if g_kata && sp_buf.chars().last().is_some_and(|c| !is_katakana(c) && !c.is_whitespace()) {
                sp_buf.push(' ');
            } else if !g_kata && !g.chars().all(|c| c.is_whitespace()) && sp_buf.chars().last().is_some_and(is_katakana) {
                sp_buf.push(' ');
            }
            sp_buf.push_str(g);
        }
    }
    flush_ns(&mut ns_buf, &mut out);
    flush_sp(&mut sp_buf, &mut out);
    // Preserve camelCase sub-parts from original casing before lowercase folding.
    for m in IDENT_ANCHOR_RE.find_iter(text) {
        let s = m.as_str();
        if s.chars().any(|c| c.is_ascii_lowercase()) && s.chars().any(|c| c.is_ascii_uppercase()) {
            let mut part = String::new();
            for ch in s.chars() {
                if ch.is_ascii_uppercase() && !part.is_empty() {
                    if part.len() >= 2 {
                        out.push(part.to_lowercase());
                    }
                    part.clear();
                }
                if ch.is_ascii_alphanumeric() {
                    part.push(ch);
                }
            }
            if part.len() >= 2 {
                out.push(part.to_lowercase());
            }
        }
    }
    out
}

/// Multilingual subword n-grams over graphemes (Hangul: 3-grams from >=3 syllables; other scripts: 4-grams from >=5 graphemes).
pub fn subword_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for word in tokens(text) {
        if word.contains('_') || word.chars().any(is_nospace_script) {
            continue;
        }
        let is_hangul = word.chars().any(|c| matches!(c as u32, 0xAC00..=0xD7AF));
        let (min_len, n) = if is_hangul { (3, 3) } else { (5, 4) };
        let gs: Vec<&str> = word.graphemes(true).collect();
        if gs.len() < min_len {
            continue;
        }
        for win in gs.windows(n).take(12) {
            let gn = win.concat();
            if gn.chars().all(|c| !c.is_ascii_digit()) && seen.insert(gn.clone()) {
                out.push(gn);
            }
        }
    }
    out
}

pub fn fts_token_stream(text: &str) -> String {
    tokens(text).join(" ")
}

pub fn is_cjk_bigram(tok: &str) -> bool {
    let mut chars = tok.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(a), Some(b), None) => is_cjk(a) && is_cjk(b),
        _ => false,
    }
}

/// Normalize text across all scripts for exact alias/question comparison (preserves combining marks on non-Latin scripts).
pub fn compact_norm(text: &str) -> String {
    let nfkc = fold_text(text);
    nfkc.chars()
        .filter(|&c| c.is_alphanumeric() || is_combining_mark(c))
        .collect()
}

pub fn literal_upper_identifiers(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in UPPER_SNAKE_RE.find_iter(query) {
        let s = m.as_str().to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

pub fn separate_identifiers(query: &str, ids: &[String]) -> Vec<(String, String)> {
    if ids.len() < 2 || !SEPARATE_RE.is_match(query) {
        return Vec::new();
    }
    ids.iter()
        .map(|id| {
            let part = UPPER_SNAKE_RE.replace_all(query, |m: &regex::Captures| {
                if &m[0] == id { id.as_str() } else { " " }
            });
            (id.clone(), part.into_owned())
        })
        .collect()
}

pub fn identifier_position(text: &str, id: &str) -> Option<usize> {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    text.match_indices(id).map(|(i, _)| i).find(|&i| {
        !text.as_bytes()[..i].last().is_some_and(word)
            && !text.as_bytes()[i + id.len()..].first().is_some_and(word)
    })
}

pub fn extract_anchors(text: &str) -> Vec<String> {
    let mut anchors = Vec::new();
    let mut push_uniq = |s: String| {
        let low = s.to_lowercase();
        if low.len() >= 3
            && !matches!(low.as_str(), "2024" | "2025" | "2026" | "true" | "false" | "null" | "json" | "http" | "https")
            && !anchors.iter().any(|x: &String| x.eq_ignore_ascii_case(&s))
        {
            anchors.push(s);
        }
    };
    for m in FILE_ANCHOR_RE.find_iter(text) {
        push_uniq(m.as_str().to_string());
    }
    for caps in FLAG_ANCHOR_RE.captures_iter(text) {
        push_uniq(caps[1].to_string());
    }
    for m in IDENT_ANCHOR_RE.find_iter(text) {
        push_uniq(m.as_str().to_string());
    }
    anchors
}

pub fn char_bigrams(norm: &str) -> HashSet<(char, char)> {
    let chars: Vec<char> = norm.chars().collect();
    let mut set = HashSet::with_capacity(chars.len());
    for w in chars.windows(2) {
        set.insert((w[0], w[1]));
    }
    set
}

pub fn dice_similarity(a: &HashSet<(char, char)>, b: &HashSet<(char, char)>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    (2.0 * inter as f64) / ((a.len() + b.len()) as f64)
}

#[derive(Debug, Clone)]
pub struct QueryAnalysis {
    pub cleaned: String,
    pub norm: String,
    pub raw_tokens: Vec<String>,
    pub content_tokens: Vec<String>,
    pub subwords: Vec<String>,
    pub anchors: Vec<String>,
    pub upper_identifiers: Vec<String>,
    pub char_bgs: HashSet<(char, char)>,
}

pub fn analyze_query(query: &str) -> QueryAnalysis {
    let cleaned = unwrap_user_text(query);
    let effective = if cleaned.is_empty() { query } else { &cleaned };
    let norm = compact_norm(effective);
    let mut raw_tokens = Vec::new();
    for tok in tokens(effective) {
        if tok.chars().count() == 1 && !tok.chars().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        if !raw_tokens.contains(&tok) {
            raw_tokens.push(tok);
        }
    }
    let filtered_content: Vec<String> = raw_tokens
        .iter()
        .filter(|t| {
            t.graphemes(true).count() >= 2
                && !is_en_stopword(t)
                && !english_stem(t).is_some_and(|st| st != **t && raw_tokens.contains(&st))
        })
        .cloned()
        .collect();
    let content_tokens: Vec<String> = if filtered_content.is_empty() {
        raw_tokens.iter().filter(|t| t.graphemes(true).count() >= 2).cloned().collect()
    } else {
        filtered_content
    };
    let subwords = subword_tokens(effective);
    let anchors = extract_anchors(effective);
    let upper_identifiers = literal_upper_identifiers(effective);
    let char_bgs = char_bigrams(&norm);
    QueryAnalysis {
        cleaned: effective.to_string(),
        norm,
        raw_tokens,
        content_tokens,
        subwords,
        anchors,
        upper_identifiers,
        char_bgs,
    }
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [&*FILE_ANCHOR_RE, &*FLAG_ANCHOR_RE, &*IDENT_ANCHOR_RE, &*DIGIT_ALPHA_GLUE_RE, &*UPPER_SNAKE_RE, &*SEPARATE_RE] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multilingual_scripts_and_subwords() {
        assert_eq!(fold_text("Café München Straße Øresund"), "cafe munchen strasse oresund");
        assert_eq!(fold_text("データベース・가나다"), "データベース・가나다");

        let cases = [
            ("JA", "データベース・設計"),
            ("KO", "결제 서비스의 타임아웃"),
            ("TH", "ระบบชำระเงิน เวลาหมดเวลา"),
            ("HI", "डेटाबेस बैकअप उत्पादन"),
            ("BN", "প্রোডাকশন সার্ভারে রেট লিমিট"),
            ("AR", "المصادقة الثنائية حسابات الإدارة"),
            ("RU", "Резервное копирование баз данных"),
            ("DE", "Produktionsdatenbank Migrationsprüfung"),
            ("VI", "Dịch vụ thanh toán mật khẩu"),
            ("TA", "தரவுத்தள காப்புப் பிரதி"),
            ("KM", "ការបម្រុងទុកទិន្នន័យ"),
        ];
        for (lang, text) in cases {
            let toks = tokens(text);
            assert!(!toks.is_empty(), "{lang} produced empty tokens");
        }

        // Inflected Russian & compound German share subword 4-grams
        let ru1: HashSet<_> = subword_tokens("Резервное копирование").into_iter().collect();
        let ru2: HashSet<_> = subword_tokens("резервного копирования").into_iter().collect();
        assert!(!ru1.is_disjoint(&ru2));

        let de1: HashSet<_> = subword_tokens("Produktionsdatenbank").into_iter().collect();
        let de2: HashSet<_> = subword_tokens("datenbank").into_iter().collect();
        assert!(!de1.is_disjoint(&de2));
    }
}
