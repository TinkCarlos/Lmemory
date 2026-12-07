use crate::config::home_dir;
use fastembed::{
    AutoDevicePolicy, EmbeddingModel, RerankInitOptions, RerankerModel, TextEmbedding,
    TextInitOptions, TextRerank,
};
use serde_json::{json, Value};
use std::env;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const DEFAULT_MODEL_ID: &str = "multilingual-e5-small";

enum EngineState {
    Uninit,
    Local(TextEmbedding, String),
    Remote(String, String, String), // url, key, model
    Disabled,
}

enum RerankState {
    Uninit,
    Ready(TextRerank),
    Disabled,
}

static EMBED_ENGINE: OnceLock<Mutex<EngineState>> = OnceLock::new();
static RERANK_ENGINE: OnceLock<Mutex<RerankState>> = OnceLock::new();

pub fn model_cache_dir() -> PathBuf {
    if let Ok(d) = env::var("LMEMORY_MODEL_DIR") {
        let t = d.trim();
        if !t.is_empty() {
            return crate::config::expand_tilde(t);
        }
    }
    home_dir().join(".cache/lmemory/models")
}

pub fn embed_enabled() -> bool {
    match env::var("LMEMORY_EMBED").ok().as_deref() {
        Some("0" | "false" | "off" | "no") => false,
        Some("1" | "true" | "on" | "yes") => true,
        // Keep unit tests fast and offline unless explicitly opted in.
        _ => !cfg!(test),
    }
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
    configured_model_name()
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

fn init_local_embedder(model_name: &str) -> Option<TextEmbedding> {
    let cache = model_cache_dir();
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

fn with_engine<T, F: FnOnce(&mut EngineState) -> Option<T>>(f: F) -> Option<T> {
    if !embed_enabled() {
        return None;
    }
    let lock = EMBED_ENGINE.get_or_init(|| Mutex::new(EngineState::Uninit));
    let mut guard = lock.lock().ok()?;
    if matches!(*guard, EngineState::Uninit) {
        let model_name = configured_model_name();
        if let (Ok(url), Ok(key)) = (env::var("LMEMORY_EMBED_URL"), env::var("LMEMORY_EMBED_KEY")) {
            if !url.trim().is_empty() && !key.trim().is_empty() {
                *guard = EngineState::Remote(url.trim().to_string(), key.trim().to_string(), model_name);
                return f(&mut guard);
            }
        }
        *guard = match init_local_embedder(&model_name) {
            Some(eng) => EngineState::Local(eng, model_name),
            None => EngineState::Disabled,
        };
    }
    f(&mut guard)
}

fn call_remote_embeddings(url: &str, key: &str, model: &str, inputs: &[String]) -> Option<Vec<Vec<f32>>> {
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
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let vec = item
            .get("embedding")?
            .as_array()?
            .iter()
            .filter_map(|x| x.as_f64().map(|f| f as f32))
            .collect::<Vec<f32>>();
        out.push(vec);
    }
    (out.len() == inputs.len()).then_some(out)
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
    let mut dot = 0.0f32;
    for (q, &b) in q_unit.iter().zip(stored.iter()) {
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
            let vecs = eng.embed(vec![input], None).ok()?;
            vecs.into_iter().next().map(|v| normalize_unit(&v))
        }
        EngineState::Remote(url, key, name) => {
            let vecs = call_remote_embeddings(url, key, name, &[clean.to_string()])?;
            vecs.into_iter().next().map(|v| normalize_unit(&v))
        }
        _ => None,
    })
}

pub fn embed_passages(texts: &[String]) -> Option<Vec<Vec<u8>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }
    let clipped: Vec<String> = texts.iter().map(|t| t.chars().take(480).collect()).collect();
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
                        if use_prefix {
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
        EngineState::Remote(url, key, name) => {
            let mut out = vec![Vec::new(); clipped.len()];
            for chunk in order.chunks(16) {
                let batch: Vec<String> = chunk.iter().map(|&idx| clipped[idx].clone()).collect();
                let vecs = call_remote_embeddings(url, key, name, &batch)?;
                for (&idx, v) in chunk.iter().zip(vecs) {
                    out[idx] = quantize_i8(&v);
                }
            }
            Some(out)
        }
        _ => None,
    })
}

/// Optional local cross-encoder reranking when `LMEMORY_RERANK=1` is set.
pub fn rerank_passages(query: &str, docs: &[String]) -> Option<Vec<(usize, f32)>> {
    if !rerank_enabled() || docs.is_empty() {
        return None;
    }
    let lock = RERANK_ENGINE.get_or_init(|| Mutex::new(RerankState::Uninit));
    let mut guard = lock.lock().ok()?;
    if matches!(*guard, RerankState::Uninit) {
        let cache = model_cache_dir();
        let _ = std::fs::create_dir_all(&cache);
        let opts = build_rerank_init_options(cache);
        *guard = match TextRerank::try_new(opts) {
            Ok(rr) => RerankState::Ready(rr),
            Err(_) => RerankState::Disabled,
        };
    }
    let RerankState::Ready(rr) = &mut *guard else {
        return None;
    };
    let doc_refs: Vec<&str> = docs.iter().map(String::as_str).collect();
    let res = rr.rerank(query, doc_refs, false, None).ok()?;
    Some(res.into_iter().map(|r| (r.index, r.score)).collect())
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
