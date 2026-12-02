use crate::redact::unwrap_user_text;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashSet;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

const LEXICON_RAW: &str = include_str!("../skill/lmemory/scripts/lexicon_zh2.txt");

pub static LEXICON_GENERIC_ZH: Lazy<HashSet<String>> = Lazy::new(|| {
    let mut set = HashSet::new();
    let mut count = 0usize;
    for line in LEXICON_RAW.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let w = s.split(|c: char| c.is_whitespace() || c == '|').next().unwrap_or("");
        if !w.is_empty() {
            count += 1;
            if count <= 1000 {
                set.insert(w.to_string());
            } else {
                break;
            }
        }
    }
    set
});

pub static LEXICON_CONTENT_ZH: Lazy<HashSet<String>> = Lazy::new(|| {
    let mut set = HashSet::new();
    let mut count = 0usize;
    for line in LEXICON_RAW.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let w = s.split(|c: char| c.is_whitespace() || c == '|').next().unwrap_or("");
        if !w.is_empty() {
            count += 1;
            if count > 1000 {
                set.insert(w.to_string());
            }
        }
    }
    set
});

pub static EN_STOP: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "a", "an", "and", "are", "as", "at", "be", "been", "being", "but", "by", "can", "could",
        "did", "do", "does", "for", "from", "had", "has", "have", "he", "her", "here", "him",
        "his", "how", "i", "if", "in", "into", "is", "it", "its", "just", "me", "my", "no", "not",
        "now", "of", "on", "only", "or", "our", "out", "please", "she", "should", "so", "some",
        "still", "than", "that", "the", "their", "them", "then", "there", "these", "they", "this",
        "to", "up", "us", "use", "used", "using", "very", "was", "we", "were", "what", "when",
        "where", "which", "who", "why", "will", "with", "would", "you", "your",
    ]
    .into_iter()
    .collect()
});

pub static EURO_STOP: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "der", "die", "das", "und", "ist", "ein", "eine", "nicht", "mit", "fur", "von", "auf",
        "den", "dem", "des", "le", "la", "les", "un", "une", "de", "du", "et", "est", "pour",
        "avec", "dans", "pas", "que", "qui", "el", "los", "las", "para", "con", "por", "una",
        "del", "como", "pero", "wie", "was", "wir", "sie", "vous", "nous", "elle", "sono", "che",
        "non", "per", "gli",
    ]
    .into_iter()
    .collect()
});

pub static ZH_QUERY_STOP: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "的是", "是在", "了吗", "怎么", "什么", "这个", "那个", "可以", "需要", "帮我", "一下",
        "请问", "现在", "当前", "如果", "因为", "所以", "以及", "或者", "但是", "然后", "我们",
        "你们", "他们", "已经", "没有", "一个", "一些", "是否", "有没有", "是不", "不是", "还是",
        "看看", "看下", "想下", "如何", "为什", "为什么", "觉得", "应该", "必须", "继续", "一下吧",
        "关于", "规定", "定的", "在是", "么规", "做法", "体做", "具体", "和规", "规则", "则什", "后来",
    ]
    .into_iter()
    .collect()
});

pub static GENERIC_WORKFLOW_TERMS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "修改", "问题", "检查", "验证", "确认", "结果", "文件", "内容", "代码", "测试", "执行",
        "查看", "处理", "返回", "完成", "情况", "记录", "使用", "通过", "相关", "对应", "方案",
        "优化", "功能", "支持", "实现", "设置", "配置", "更新", "添加", "增加", "修复", "报错",
        "失败", "成功", "正常", "工具", "模型", "项目", "目录", "路径", "页面", "接口", "数据",
        "关于", "规定", "做法", "规则", "具体", "改成", "改为", "后来",
        "check", "fix", "update", "add", "test", "run", "file", "files", "code", "error", "issue",
        "project", "config", "model", "tool", "page", "api", "use", "make", "set", "get",
    ]
    .into_iter()
    .collect()
});

static FILE_ANCHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b[a-z0-9_.-]+\.(?:py|rs|js|mjs|cjs|ts|tsx|jsx|md|json|jsonl|yml|yaml|toml|sh|sql|psv|html|css|vue|go|java|kt|swift|plist|lock|env)\b")
        .unwrap()
});
static FLAG_ANCHOR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|\s)(--[a-zA-Z0-9][a-zA-Z0-9_-]+)").unwrap());
static IDENT_ANCHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\b(?:[A-Za-z]+_[A-Za-z0-9_]+|[a-z]+[A-Z][A-Za-z0-9]+|[A-Z][a-z0-9]+[A-Z][A-Za-z0-9]*|[A-Z]{2,}[0-9A-Z_-]*|v?\d+\.\d+(?:\.\d+)+|\d{4,})\b")
        .unwrap()
});
static DIGIT_ALPHA_GLUE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(\d+[a-z]?)([a-z]{2,})$").unwrap());
static UPPER_SNAKE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Z][A-Z0-9]*_[A-Z0-9_]+\b").unwrap());

#[inline]
pub fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
    )
}

#[inline]
pub fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

#[inline]
fn is_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F | 0x30A1..=0x30FA | 0x30FC | 0x31F0..=0x31FF
    )
}

#[inline]
fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7AF)
}

#[inline]
fn is_thai_base(c: char) -> bool {
    matches!(
        c as u32,
        0x0E01..=0x0E2E | 0x0E2F | 0x0E30 | 0x0E32 | 0x0E33 | 0x0E40..=0x0E46
    )
}

#[inline]
fn is_devanagari_base(c: char) -> bool {
    matches!(
        c as u32,
        0x0904..=0x0939 | 0x093D | 0x0958..=0x0961 | 0x0971..=0x097F
    )
}

#[inline]
fn is_euro_semitic_alpha(c: char) -> bool {
    matches!(
        c as u32,
        0x0400..=0x04FF | 0x0370..=0x03FF | 0x0590..=0x05FF | 0x0600..=0x06FF
    )
}

/// NFKC + lowercase + diacritic folding on Latin blocks only (leaves Hangul syllables and Kana dakuten intact).
pub fn fold_latin(text: &str) -> String {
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

fn push_char_bigrams(slice: &[char], out: &mut Vec<String>) {
    if slice.len() <= 1 {
        if let Some(&c) = slice.first() {
            out.push(c.to_string());
        }
        return;
    }
    for w in slice.windows(2) {
        let mut bg = String::with_capacity(6);
        bg.push(w[0]);
        bg.push(w[1]);
        out.push(bg);
    }
}

pub fn is_cjk_bigram(tok: &str) -> bool {
    let mut chars = tok.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(a), Some(b), None) => is_cjk(a) && is_cjk(b),
        _ => false,
    }
}

/// Tokenize text into lowercase Latin/number words, sub-identifiers, multilingual scripts, and overlapping CJK bigrams.
/// Also splits digit-alpha glue tokens (e.g. `1mde` -> `1mde`, `1m`, `de`) so Pinyin-glued queries match cleanly.
pub fn tokens(text: &str) -> Vec<String> {
    let norm = fold_latin(text);
    let mut out = Vec::new();
    let chars: Vec<char> = norm.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if is_cjk(ch) {
            let start = i;
            while i < chars.len() && is_cjk(chars[i]) {
                i += 1;
            }
            push_char_bigrams(&chars[start..i], &mut out);
        } else if ch.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let trimmed = word.trim_matches('_');
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
                if trimmed.contains('_') {
                    for part in trimmed.split('_') {
                        if part.len() >= 2 {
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
        } else if is_kana(ch) {
            let start = i;
            while i < chars.len() && is_kana(chars[i]) {
                i += 1;
            }
            if i - start >= 2 {
                push_char_bigrams(&chars[start..i], &mut out);
            }
        } else if is_hangul(ch) {
            let start = i;
            while i < chars.len() && is_hangul(chars[i]) {
                i += 1;
            }
            if i - start >= 2 {
                out.push(chars[start..i].iter().collect());
                if i - start >= 3 {
                    push_char_bigrams(&chars[start..i], &mut out);
                }
            }
        } else if is_thai_base(ch) {
            let start = i;
            while i < chars.len() && is_thai_base(chars[i]) {
                i += 1;
            }
            if i - start >= 2 {
                out.push(chars[start..i].iter().collect());
            }
        } else if is_devanagari_base(ch) {
            let start = i;
            while i < chars.len() && is_devanagari_base(chars[i]) {
                i += 1;
            }
            if i - start >= 2 {
                out.push(chars[start..i].iter().collect());
            }
        } else if is_euro_semitic_alpha(ch) {
            let start = i;
            while i < chars.len() && is_euro_semitic_alpha(chars[i]) {
                i += 1;
            }
            if i - start >= 2 {
                out.push(chars[start..i].iter().collect());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// FTS5-ready space-joined unique/ordered token stream for indexing.
pub fn fts_token_stream(text: &str) -> String {
    tokens(text).join(" ")
}

/// Normalize text for exact alias/question comparison: fold Latin diacritics, lowercase, strip punctuation/whitespace,
/// and remove CJK structural particles (`的/了/过/着`) inside long CJK runs while preserving fixed words.
pub fn compact_norm(text: &str) -> String {
    let nfkc = fold_latin(text);
    let mut raw_keep = String::with_capacity(nfkc.len());
    for c in nfkc.chars() {
        if is_cjk(c) || c.is_alphanumeric() {
            raw_keep.push(c);
        }
    }
    // Strip structural particles inside CJK spans >= 4 chars unless part of protected pairs
    let chars: Vec<char> = raw_keep.chars().collect();
    if chars.len() < 4 {
        return raw_keep;
    }
    let mut res = String::with_capacity(raw_keep.len());
    for idx in 0..chars.len() {
        let c = chars[idx];
        if matches!(c, '的' | '了' | '过' | '着') {
            let prev = if idx > 0 { Some(chars[idx - 1]) } else { None };
            let next = chars.get(idx + 1).copied();
            let protected = matches!(
                (prev, c, next),
                (Some('目'), '的', _)
                    | (_, '的', Some('确'))
                    | (_, '了', Some('解'))
                    | (Some('通'), '过', _)
                    | (Some('超'), '过', _)
                    | (Some('经'), '过', _)
                    | (Some('跳'), '过', _)
                    | (Some('着'), _, _)
                    | (Some('显'), '著', _)
            );
            if !protected && (prev.map_or(false, is_cjk) || next.map_or(false, is_cjk)) {
                continue;
            }
        }
        res.push(c);
    }
    res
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

pub fn extract_anchors(text: &str) -> Vec<String> {
    let mut anchors = Vec::new();
    let mut push_uniq = |s: String| {
        let low = s.to_lowercase();
        if low.len() >= 3
            && !EN_STOP.contains(low.as_str())
            && !GENERIC_WORKFLOW_TERMS.contains(low.as_str())
            && !matches!(low.as_str(), "2024" | "2025" | "2026" | "true" | "false" | "null" | "json" | "http" | "https" | "users" | "libo" | "projects")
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
    pub anchors: Vec<String>,
    pub upper_identifiers: Vec<String>,
    pub char_bgs: HashSet<(char, char)>,
}

pub fn analyze_query(query: &str) -> QueryAnalysis {
    let cleaned = unwrap_user_text(query);
    let effective = if cleaned.is_empty() { query } else { &cleaned };
    let norm = compact_norm(effective);
    let all = tokens(effective);
    let mut raw_tokens = Vec::new();
    for tok in all {
        if tok.chars().count() == 1 && !tok.chars().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        if ZH_QUERY_STOP.contains(tok.as_str()) {
            continue;
        }
        if !raw_tokens.contains(&tok) {
            raw_tokens.push(tok);
        }
    }
    let non_fn: Vec<String> = raw_tokens
        .iter()
        .filter(|t| !EN_STOP.contains(t.as_str()) && !EURO_STOP.contains(t.as_str()))
        .cloned()
        .collect();
    if !non_fn.is_empty() {
        raw_tokens = non_fn;
    }
    let content_tokens: Vec<String> = raw_tokens
        .iter()
        .filter(|t| {
            if is_cjk_bigram(t) {
                !ZH_QUERY_STOP.contains(t.as_str())
            } else {
                t.chars().count() >= 2
                    && !EN_STOP.contains(t.as_str())
                    && !EURO_STOP.contains(t.as_str())
            }
        })
        .cloned()
        .collect();
    let anchors = extract_anchors(effective);
    let upper_identifiers = literal_upper_identifiers(effective);
    let char_bgs = char_bigrams(&norm);
    QueryAnalysis {
        cleaned: effective.to_string(),
        norm,
        raw_tokens,
        content_tokens,
        anchors,
        upper_identifiers,
        char_bgs,
    }
}

pub fn latin_stem(tok: &str) -> String {
    if tok.len() >= 5 && tok.chars().all(|c| c.is_ascii_alphabetic()) {
        for suf in ["ing", "ers", "ies", "ed", "es", "er", "s"] {
            if let Some(base) = tok.strip_suffix(suf) {
                if base.len() >= 4 {
                    return base.to_string();
                }
            }
        }
    }
    tok.to_string()
}

/// Conservative inflectional variants for ASCII alphabetic words (`backup`/`backups`, `store`/`stored`/`storing`).
pub fn latin_forms(t: &str) -> Vec<String> {
    if t.len() < 3 || !t.chars().all(|c| c.is_ascii_alphabetic()) {
        return Vec::new();
    }
    let mut forms: Vec<String> = Vec::with_capacity(8);
    forms.push(format!("{t}s"));
    forms.push(format!("{t}es"));
    if t.len() >= 5 {
        if let Some(stem) = t.strip_suffix("ies") {
            forms.push(format!("{stem}y"));
        }
    }
    if t.len() >= 4 {
        if let Some(stem) = t.strip_suffix('y') {
            forms.push(format!("{stem}ies"));
        }
        if let Some(stem) = t.strip_suffix("es") {
            forms.push(stem.to_string());
        }
        if let Some(stem) = t.strip_suffix('s') {
            forms.push(stem.to_string());
        }
    }
    if t.len() >= 5 {
        if let Some(stem) = t.strip_suffix("ied") {
            forms.push(format!("{stem}y"));
        }
    }
    if t.len() >= 5 && t.ends_with("ed") {
        let stem = &t[..t.len() - 2];
        forms.push(stem.to_string());
        forms.push(t[..t.len() - 1].to_string()); // stored -> store
        let b = stem.as_bytes();
        if b.len() >= 4 && b[b.len() - 1] == b[b.len() - 2] && !matches!(b[b.len() - 1], b'l' | b's' | b'z') {
            forms.push(stem[..stem.len() - 1].to_string()); // stopped -> stop
        }
    } else if let Some(stem) = t.strip_suffix('e') {
        forms.push(format!("{t}d"));
        forms.push(format!("{stem}ing"));
    } else {
        forms.push(format!("{t}ed"));
        forms.push(format!("{t}ing"));
    }
    if t.len() >= 5 {
        if let Some(stem) = t.strip_suffix("ing") {
            forms.push(stem.to_string());
            forms.push(format!("{stem}e")); // storing -> store
            let b = stem.as_bytes();
            if b.len() >= 4 && b[b.len() - 1] == b[b.len() - 2] && !matches!(b[b.len() - 1], b'l' | b's' | b'z') {
                forms.push(stem[..stem.len() - 1].to_string()); // running -> run
            }
        }
    }
    let mut out = Vec::with_capacity(forms.len());
    for f in forms {
        if f != t && f.len() >= 3 && !EN_STOP.contains(f.as_str()) && !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn force_init_regexes() {
    for re in [
        &*FILE_ANCHOR_RE,
        &*FLAG_ANCHOR_RE,
        &*IDENT_ANCHOR_RE,
        &*DIGIT_ALPHA_GLUE_RE,
        &*UPPER_SNAKE_RE,
    ] {
        let _ = re.as_str();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_latin_and_multilingual_tokens() {
        assert_eq!(fold_latin("Café München Straße Øresund"), "cafe munchen strasse oresund");
        // Hangul and Kana dakuten remain intact
        assert_eq!(fold_latin("データベース・가나다"), "データベース・가나다");

        let ja = tokens("データベース・設計");
        assert!(ja.contains(&"デー".to_string()));
        assert!(!ja.iter().any(|t| t.contains('・')));

        let ko = tokens("데이터베이스");
        assert!(ko.contains(&"데이터베이스".to_string()));
        assert!(ko.contains(&"데이".to_string()));

        let ru = tokens("резервное копирование");
        assert!(ru.contains(&"резервное".to_string()));

        let th = tokens("การสำรองข้อมูล");
        assert!(!th.is_empty());
    }

    #[test]
    fn latin_forms_conservative_inflections() {
        let f_store = latin_forms("stored");
        assert!(f_store.contains(&"store".to_string()));
        let f_stop = latin_forms("stopped");
        assert!(f_stop.contains(&"stop".to_string()));
        let f_call = latin_forms("calling");
        assert!(f_call.contains(&"call".to_string()));
        assert!(!f_call.contains(&"cal".to_string()));
        assert!(!latin_forms("used").contains(&"use".to_string())); // EN_STOP excluded
    }
}
