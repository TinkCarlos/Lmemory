use crate::config::home_dir;
use fastembed::{
    AutoDevicePolicy, EmbeddingModel, InitOptionsUserDefined, Pooling, RerankInitOptions,
    RerankerModel, TextEmbedding, TextInitOptions, TextRerank, TokenizerFiles,
    UserDefinedEmbeddingModel, UserDefinedRerankingModel,
};
use serde_json::{json, Value};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const DEFAULT_MODEL_ID: &str = "multilingual-e5-small";

enum EngineState {
    Uninit,
    Local(TextEmbedding, String),
    Remote(String, String, String, Option<usize>), // url, key, model, observed dimension
    Disabled,
}

enum RerankState {
    Uninit,
    Ready(TextRerank),
    Disabled,
}

static EMBED_ENGINE: OnceLock<Mutex<EngineState>> = OnceLock::new();
static RERANK_ENGINE: OnceLock<Mutex<RerankState>> = OnceLock::new();
static QUESTION_ENGINE: OnceLock<Mutex<Option<TextEmbedding>>> = OnceLock::new();
pub(crate) const QUESTION_MODEL: &str = "labse-int8";

pub fn model_cache_dir() -> PathBuf {
    if let Ok(d) = env::var("LMEMORY_MODEL_DIR") {
        let t = d.trim();
        if !t.is_empty() {
            return crate::config::expand_tilde(t);
        }
    }
    home_dir().join(".cache/lmemory/models")
}

// Avoid downloading models or searching the working directory for a dylib on Intel Macs.
fn local_runtime_available() -> bool {
    !cfg!(all(target_os = "macos", target_arch = "x86_64"))
        || env::var("ORT_DYLIB_PATH").is_ok_and(|p| Path::new(&p).is_absolute() && Path::new(&p).is_file())
}

pub fn embed_enabled() -> bool {
    if !local_runtime_available() && !remote_embedding_configured() {
        return false;
    }
    match env::var("LMEMORY_EMBED").ok().as_deref() {
        Some("0" | "false" | "off" | "no") => false,
        Some("1" | "true" | "on" | "yes") => true,
        // Keep unit tests fast and offline unless explicitly opted in.
        _ => !cfg!(test),
    }
}

pub(crate) fn budget_rerank() -> bool {
    env::var("LMEMORY_RERANK").as_deref() == Ok("budget")
}

pub fn adaptive_rerank() -> bool {
    matches!(env::var("LMEMORY_RERANK").as_deref(), Ok("auto" | "budget"))
}

pub fn rerank_enabled() -> bool {
    matches!(
        env::var("LMEMORY_RERANK").ok().as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

fn configured_model_name() -> String {
    env::var("LMEMORY_EMBED_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL_ID.to_string())
}

pub fn model_tag() -> String {
    if !embed_enabled() {
        return String::new();
    }
    let name = configured_model_name();
    if let Some((url,_)) = remote_embedding() {
        return format!("remote-v2:{}:{name}", crate::config::sha256_hex(url.trim_end_matches('/').as_bytes()));
    }
    name
}

fn parse_fastembed_model(name: &str) -> EmbeddingModel {
    match name.to_lowercase().as_str() {
        "multilingual-e5-base" | "e5-base" => EmbeddingModel::MultilingualE5Base,
        "multilingual-e5-large" | "e5-large" => EmbeddingModel::MultilingualE5Large,
        "bge-m3" | "bgem3" => EmbeddingModel::BGEM3,
        _ => EmbeddingModel::MultilingualE5Small,
    }
}

fn is_e5_model(name: &str) -> bool {
    name.to_lowercase().contains("e5")
}

// PreferCPU prevents ort's default MaxEfficiency from registering CoreML on macOS, which leaks ~733MB onnxruntime-* files into $TMPDIR per process.
fn build_text_init_options(model: EmbeddingModel, cache: PathBuf) -> TextInitOptions {
    TextInitOptions::new(model)
        .with_cache_dir(cache)
        .with_auto_device(AutoDevicePolicy::PreferCPU)
}

fn build_rerank_init_options(cache: PathBuf) -> RerankInitOptions {
    RerankInitOptions::new(RerankerModel::JINARerankerV2BaseMultilingual)
        .with_cache_dir(cache)
        .with_auto_device(AutoDevicePolicy::PreferCPU)
}

fn tokenizer_files(dir: &Path) -> std::io::Result<TokenizerFiles> {
    Ok(TokenizerFiles {
        tokenizer_file: std::fs::read(dir.join("tokenizer.json"))?,
        config_file: std::fs::read(dir.join("config.json"))?,
        special_tokens_map_file: std::fs::read(dir.join("special_tokens_map.json"))?,
        tokenizer_config_file: std::fs::read(dir.join("tokenizer_config.json"))?,
    })
}

pub(crate) fn align_questions() -> bool {
    embed_enabled() && !remote_embedding_configured()
        && env::var("LMEMORY_QUESTION_MODEL").as_deref() == Ok(QUESTION_MODEL)
}

// Query-only: never cache batched index inference, vault rows, permissions or ranking results.
fn cached_query(channel: &str, text: &str, infer: impl FnOnce() -> Option<Vec<f32>>) -> Option<Vec<f32>> {
    use std::collections::VecDeque;
    type Cache = VecDeque<(String, Vec<f32>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    let key = format!("{channel}:{}", crate::config::sha256_hex(text.as_bytes()));
    if let Ok(entries) = cache.lock() {
        if let Some((_, vector)) = entries.iter().find(|(k, _)| *k == key) {
            if crate::config::env_flag_on("LMEMORY_PROGRESS", false) {
                eprintln!("[progress] query-vector: hit");
            }
            return Some(vector.clone());
        }
    }
    let vector = infer()?;
    if !vector.is_empty() && vector.iter().all(|v| v.is_finite()) {
        if let Ok(mut entries) = cache.lock() {
            if entries.len() == 256 { entries.pop_front(); }
            entries.push_back((key, vector.clone()));
        }
    }
    Some(vector)
}

pub(crate) fn intent_enabled() -> bool {
    budget_rerank() && align_questions() && crate::config::env_flag_on("LMEMORY_INTENT", false)
}

pub(crate) fn dialogue_enabled() -> bool {
    intent_enabled() && crate::config::env_flag_on("LMEMORY_DIALOGUE", false)
}

// Query-only channel: token windows follow the real encoder limit, not a character guess.
// Keep the first view as an anchor against the existing prefix index.
pub(crate) fn intent_vector(text: &str, head: &[f32]) -> Option<Vec<f32>> {
    cached_query("intent", text, || {
        let mut guard = QUESTION_ENGINE.get()?.lock().ok()?;
        let engine = guard.as_mut()?;
        let input = engine.tokenizer.encode(text, true).ok()?;
        if input.get_overflowing().is_empty() && text.chars().count() <= 192 {
            return Some(head.to_vec());
        }
        let mut windows = Vec::new();
        for chunk in std::iter::once(&input).chain(input.get_overflowing()) {
            let offsets = chunk.get_offsets();
            let start = offsets.iter().find(|(a,b)| b > a)?.0;
            let end = offsets.iter().rev().find(|(a,b)| b > a)?.1;
            windows.push(text.get(start..end)?);
        }
        let n = windows.len();
        let vectors = engine.embed(windows, Some(8)).ok()?;
        if n != vectors.len() { return None; }
        let mut combined = head.to_vec();
        for vector in vectors {
            if vector.len() != combined.len() || vector.iter().any(|x| !x.is_finite()) { return None; }
            for (v, x) in combined.iter_mut().zip(vector) { *v += x / n as f32; }
        }
        if crate::config::env_flag_on("LMEMORY_PROGRESS", false) {
            eprintln!("[progress] intent-windows: {n}");
        }
        Some(normalize_unit(&combined))
    })
}

pub(crate) fn question_query(text: &str) -> Option<Vec<f32>> {
    if !align_questions() { return None; }
    cached_query("question", text, || question_vectors(&[text.to_owned()])?.pop())
}

// Compare questions in the same representation on both sides. No E5 prefixes or answer text.
pub(crate) fn question_vectors(texts: &[String]) -> Option<Vec<Vec<f32>>> {
    if !align_questions() || texts.is_empty() { return None; }
    let engine = QUESTION_ENGINE.get_or_init(|| {
        let model = init_local_embedder(QUESTION_MODEL);
        if model.is_none() { eprintln!("lmemory: question encoder unavailable; using hybrid recall"); }
        Mutex::new(model)
    });
    let input: Vec<String> = texts.iter().map(|s| {
        crate::redact::strip_transport(s).trim().chars().take(192).collect()
    }).collect();
    let result = engine.lock().ok()?.as_mut()?.embed(input, Some(16));
    match result {
        Ok(vectors) if vectors.len() == texts.len() && vectors.iter().all(|v| v.len() == 768 && v.iter().all(|x| x.is_finite())) => Some(vectors),
        _ => { eprintln!("lmemory: question inference failed; using hybrid recall"); None }
    }
}

fn init_local_embedder(model_name: &str) -> Option<TextEmbedding> {
    let cache = model_cache_dir();
    if matches!(model_name, "multilingual-e5-small-int8" | QUESTION_MODEL) {
        let dir = cache.join(model_name);
        let question = model_name == QUESTION_MODEL;
        let model = UserDefinedEmbeddingModel::new(
            std::fs::read(dir.join("onnx/model_quantized.onnx")).ok()?, tokenizer_files(&dir).ok()?
        ).with_pooling(if question { Pooling::Cls } else { Pooling::Mean });
        let opts = InitOptionsUserDefined::new().with_max_length(if question { 96 } else { 512 })
            .with_auto_device(AutoDevicePolicy::PreferCPU).with_intra_threads(4);
        return TextEmbedding::try_new_from_user_defined(model, opts).ok();
    }
    let _ = std::fs::create_dir_all(&cache);
    let model_enum = parse_fastembed_model(model_name);
    let opts = build_text_init_options(model_enum.clone(), cache.clone());
    if let Ok(m) = TextEmbedding::try_new(opts) {
        return Some(m);
    }
    // Fallback to HF mirror when direct HuggingFace access is throttled or blocked.
    if env::var("HF_ENDPOINT").map_or(true, |v| v.trim().is_empty()) {
        env::set_var("HF_ENDPOINT", "https://hf-mirror.com");
        let opts_mirror = build_text_init_options(model_enum, cache);
        if let Ok(m) = TextEmbedding::try_new(opts_mirror) {
            return Some(m);
        }
    }
    None
}

fn remote_embedding() -> Option<(String, String)> {
    let url = env::var("LMEMORY_EMBED_URL").ok()?;
    let key = env::var("LMEMORY_EMBED_KEY").ok()?;
    (!url.trim().is_empty() && !key.trim().is_empty()).then(|| (url.trim().into(), key.trim().into()))
}

pub(crate) fn remote_embedding_configured() -> bool {
    remote_embedding().is_some()
}

fn with_engine<T, F: FnOnce(&mut EngineState) -> Option<T>>(f: F) -> Option<T> {
    if !embed_enabled() {
        return None;
    }
    let lock = EMBED_ENGINE.get_or_init(|| Mutex::new(EngineState::Uninit));
    let mut guard = lock.lock().ok()?;
    if matches!(*guard, EngineState::Uninit) {
        let model_name = configured_model_name();
        if let Some((url, key)) = remote_embedding() {
            *guard = EngineState::Remote(url, key, model_name, None);
            return f(&mut guard);
        }
        *guard = match init_local_embedder(&model_name) {
            Some(eng) => EngineState::Local(eng, model_name),
            None => EngineState::Disabled,
        };
    }
    f(&mut guard)
}

fn call_remote_embeddings(url: &str, key: &str, model: &str, inputs: &[String], dim: &mut Option<usize>) -> Option<Vec<Vec<f32>>> {
    let endpoint = if url.ends_with("/embeddings") {
        url.to_string()
    } else {
        format!("{}/embeddings", url.trim_end_matches('/'))
    };
    let resp = ureq::post(&endpoint)
        .timeout(std::time::Duration::from_secs(20))
        .set("Authorization", &format!("Bearer {key}"))
        .send_json(json!({ "model": model, "input": inputs }))
        .ok()?;
    let val: Value = resp.into_json().ok()?;
    let arr = val.get("data")?.as_array()?;
    if arr.len() != inputs.len() || arr.is_empty() { return None; }
    let mut out = vec![None; inputs.len()];
    let mut expected = *dim;
    for item in arr {
        let idx = usize::try_from(item.get("index")?.as_u64()?).ok()?;
        let slot = out.get_mut(idx)?;
        if slot.is_some() { return None; }
        let values = item.get("embedding")?.as_array()?;
        if values.is_empty() || *expected.get_or_insert(values.len()) != values.len() { return None; }
        let vector = values.iter().map(|x| {
            let f = x.as_f64()? as f32;
            f.is_finite().then_some(f)
        }).collect::<Option<Vec<_>>>()?;
        let norm = vector.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>().sqrt() as f32;
        if !norm.is_finite() || norm <= 1e-12 { return None; }
        *slot = Some(vector);
    }
    *dim = expected;
    out.into_iter().collect()
}

pub fn normalize_unit(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>().sqrt() as f32;
    if norm <= 1e-12 {
        return vec![0.0; v.len()];
    }
    v.iter().map(|x| x / norm).collect()
}

/// Quantize a vector into compact signed-int8 bytes (`1 byte/dim`, L2-normalized first).
pub fn quantize_i8(v: &[f32]) -> Vec<u8> {
    let unit = normalize_unit(v);
    unit.into_iter()
        .map(|x| (x * 127.0).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect()
}

/// Cosine similarity between an L2-normalized f32 query vector and an int8-quantized passage vector.
#[inline]
pub fn cosine_i8(q_unit: &[f32], stored: &[u8]) -> f32 {
    if q_unit.len() != stored.len() || q_unit.is_empty() {
        return 0.0;
    }
    // Independent accumulators let LLVM vectorize the dense int8 scans.
    let mut lanes = [0.0f32; 8];
    let mut q = q_unit.chunks_exact(8);
    let mut bytes = stored.chunks_exact(8);
    for (qs, bs) in q.by_ref().zip(bytes.by_ref()) {
        for i in 0..8 {
            lanes[i] += qs[i] * (bs[i] as i8 as f32);
        }
    }
    let mut dot: f32 = lanes.iter().sum();
    for (q, &b) in q.remainder().iter().zip(bytes.remainder()) {
        dot += q * (b as i8 as f32);
    }
    (dot / 127.0).clamp(-1.0, 1.0)
}

pub fn embed_query(text: &str) -> Option<Vec<f32>> {
    let clean = text.trim();
    if clean.is_empty() {
        return None;
    }
    with_engine(|st| match st {
        EngineState::Local(eng, name) => {
            let input = if is_e5_model(name) {
                format!("query: {clean}")
            } else {
                clean.to_string()
            };
            cached_query(&format!("local:{name}"), &input, || {
                eng.embed(vec![input.clone()], None).ok()?.pop().map(|v| normalize_unit(&v))
            })
        }
        EngineState::Remote(url, key, name, dim) => {
            if crate::config::no_query_log() || crate::import::has_no_capture_marker(clean)
                || crate::redact::is_outbound_secret_page(clean, &crate::markdown::split_frontmatter(clean).0) {
                return None;
            }
            let clean = crate::redact::redact_secrets_always(clean);
            let vecs = call_remote_embeddings(url, key, name, &[clean], dim)?;
            vecs.into_iter().next().map(|v| normalize_unit(&v))
        }
        _ => None,
    })
}

/// Reuse only a query already encoded locally. Never start inference for continuity.
pub(crate) fn cached_local_question(text: &str) -> Option<Vec<f32>> {
    if model_tag() != DEFAULT_MODEL_ID { return None; }
    cached_query(&format!("local:{DEFAULT_MODEL_ID}"), &format!("query: {}", text.trim()), || None)
}

/// Suppress the generic question direction when ranking multilingual E5 candidates.
/// Keep the original unit query for absolute similarity and refusal thresholds.
pub(crate) fn focused_query(query: &[f32]) -> Option<Vec<f32>> {
    static NEUTRAL: OnceLock<Option<Vec<f32>>> = OnceLock::new();
    if remote_embedding_configured() || !is_e5_model(&configured_model_name()) { return None; }
    let neutral = NEUTRAL.get_or_init(|| embed_query("?")).as_ref()?;
    if neutral.len() != query.len() { return None; }
    let projection: f32 = query.iter().zip(neutral).map(|(a,b)| a * b).sum();
    Some(query.iter().zip(neutral).map(|(a,b)| a - projection * b).collect())
}

pub fn embed_passages(texts: &[String]) -> Option<Vec<Vec<u8>>> {
    embed_batch(texts, false)
}

// Symmetric question matching uses the same E5 prefix as embed_query, never the remote client.
pub(crate) fn embed_local_asks(texts: &[String]) -> Option<Vec<Vec<u8>>> {
    embed_batch(texts, true)
}

fn embed_batch(texts: &[String], asks: bool) -> Option<Vec<Vec<u8>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }
    let remote = remote_embedding_configured();
    if asks && remote { return None; }
    let clipped: Vec<String> = texts.iter().map(|t| {
        if remote { crate::redact::redact_secrets_always(t).chars().take(480).collect() }
        else { t.chars().take(480).collect() }
    }).collect();
    let mut order: Vec<usize> = (0..clipped.len()).collect();
    order.sort_by_key(|&i| clipped[i].len());
    with_engine(|st| match st {
        EngineState::Local(eng, name) => {
            let use_prefix = is_e5_model(name);
            let mut out = vec![Vec::new(); clipped.len()];
            for chunk in order.chunks(16) {
                let batch: Vec<String> = chunk
                    .iter()
                    .map(|&idx| {
                        if asks {
                            format!("query: {}", clipped[idx].trim())
                        } else if use_prefix {
                            format!("passage: {}", clipped[idx])
                        } else {
                            clipped[idx].clone()
                        }
                    })
                    .collect();
                let vecs = eng.embed(batch, None).ok()?;
                for (&idx, v) in chunk.iter().zip(vecs) {
                    out[idx] = quantize_i8(&v);
                }
            }
            Some(out)
        }
        EngineState::Remote(url, key, name, dim) => {
            if !remote || asks { return None; }
            let mut out = vec![Vec::new(); clipped.len()];
            for chunk in order.chunks(16) {
                let batch: Vec<String> = chunk.iter().map(|&idx| clipped[idx].clone()).collect();
                let vecs = call_remote_embeddings(url, key, name, &batch, dim)?;
                for (&idx, v) in chunk.iter().zip(vecs) {
                    out[idx] = quantize_i8(&v);
                }
            }
            Some(out)
        }
        _ => None,
    })
}

const PAIR_BATCH: usize = 8;

fn local_reranker() -> Option<TextRerank> {
    let cache = model_cache_dir();
    let dir = cache.join("bge-reranker-v2-m3-int8");
    let model = UserDefinedRerankingModel::new(dir.join("onnx/model_quantized.onnx"), tokenizer_files(&dir).ok()?);
    let opts = build_rerank_init_options(cache).with_max_length(160).with_intra_threads(4);
    TextRerank::try_new_from_user_defined(model, opts.into()).ok()
}

/// Cross-encoder reranking; parallel execution preserves the original int8 batch boundaries.
pub fn rerank_passages(query: &str, docs: &[String]) -> Option<Vec<(usize, f32)>> {
    if (!rerank_enabled() && !adaptive_rerank()) || docs.is_empty() || !local_runtime_available() {
        return None;
    }
    let lock = RERANK_ENGINE.get_or_init(|| Mutex::new(RerankState::Uninit));
    let mut guard = lock.lock().ok()?;
    if matches!(*guard, RerankState::Uninit) {
        let engine = if adaptive_rerank() {
            local_reranker()
        } else {
            TextRerank::try_new(build_rerank_init_options(model_cache_dir())).ok()
        };
        *guard = match engine {
            Some(rr) => RerankState::Ready(rr),
            None => { eprintln!("lmemory: reranker unavailable; using first-stage ranking"); RerankState::Disabled }
        };
    }
    let RerankState::Ready(rr) = &mut *guard else {
        return None;
    };
    let doc_refs: Vec<&str> = docs.iter().map(String::as_str).collect();
    let batch = adaptive_rerank().then_some(PAIR_BATCH);
    if docs.len() > PAIR_BATCH && budget_rerank() && crate::config::env_flag_on("LMEMORY_PARALLEL_RERANK", false) {
        static SECOND: OnceLock<Mutex<Option<TextRerank>>> = OnceLock::new();
        let mut peer = SECOND.get_or_init(|| Mutex::new(local_reranker())).lock().ok();
        if let Some(other) = peer.as_deref_mut().and_then(Option::as_mut) {
            let (left, right) = doc_refs.split_at(PAIR_BATCH);
            let (first, second) = rayon::join(
                || rr.rerank(query, left, false, batch),
                || other.rerank(query, right, false, batch),
            );
            if let (Ok(mut a), Ok(b)) = (first, second) {
                if a.len() == left.len() && b.len() == right.len() && a.iter().chain(&b).all(|x| x.score.is_finite()) {
                    a.extend(b.into_iter().map(|mut r| { r.index += PAIR_BATCH; r }));
                    a.sort_by(|x,y| y.score.partial_cmp(&x.score).unwrap_or(std::cmp::Ordering::Equal));
                    if crate::config::env_flag_on("LMEMORY_PROGRESS", false) {
                        eprintln!("[progress] parallel-rerank: {} pairs", a.len());
                    }
                    return Some(a.into_iter().map(|r| (r.index, r.score)).collect());
                }
            }
        }
        eprintln!("lmemory: parallel reranker unavailable; retrying serially");
    }
    match rr.rerank(query, doc_refs, false, batch) {
        Ok(res) if res.len() == docs.len() && res.iter().all(|r| r.score.is_finite()) =>
            Some(res.into_iter().map(|r| (r.index, r.score)).collect()),
        _ => { eprintln!("lmemory: reranker inference failed; using first-stage ranking"); None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_and_cosine_roundtrip() {
        let a = normalize_unit(&[1.0, 2.0, -0.5, 0.25]);
        let b = normalize_unit(&[0.9, 1.9, -0.4, 0.2]);
        let c = normalize_unit(&[-1.0, -2.0, 0.5, -0.25]);
        let qa = quantize_i8(&a);
        let qb = quantize_i8(&b);
        let qc = quantize_i8(&c);
        assert!(cosine_i8(&a, &qa) > 0.99);
        assert!(cosine_i8(&a, &qb) > 0.98);
        assert!(cosine_i8(&a, &qc) < -0.98);
        for n in [1, 7, 8, 9, 17, 384, 768] {
            let v = normalize_unit(&a.iter().copied().cycle().take(n).collect::<Vec<_>>());
            let bytes = quantize_i8(&v);
            let reference = v.iter().zip(&bytes).map(|(x, b)| x * (*b as i8 as f32)).sum::<f32>() / 127.0;
            assert!((cosine_i8(&v, &bytes) - reference.clamp(-1.0, 1.0)).abs() < 1e-5);
        }
    }

    #[test]
    fn init_options_pin_prefer_cpu() {
        let tmp = PathBuf::from("/tmp/lmemory-test-models");
        let text_opts = build_text_init_options(EmbeddingModel::MultilingualE5Small, tmp.clone());
        assert_eq!(text_opts.auto_device, Some(AutoDevicePolicy::PreferCPU));
        let rerank_opts = build_rerank_init_options(tmp);
        assert_eq!(rerank_opts.auto_device, Some(AutoDevicePolicy::PreferCPU));
    }
}
