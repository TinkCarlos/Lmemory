use super::{
    adapt_enabled, enabled,
    state::{self, Control, Policy, Scope},
    Result,
};
use crate::config::sha256_hex;
use serde_json::{json, Value};
use std::{env, path::Path};

pub(super) fn assignment(scope: &Scope, c: &Control, task: &str) -> Result<(String, String)> {
    if !enabled() || env::var("LMEMORY_ADAPT").as_deref() != Ok("trial") || c.active_version == "base" {
        return Ok(("base".into(), String::new()));
    }
    let p = scope.policy(&c.active_version)?;
    let bucket = sha256_hex(format!("{}/{}/{}", scope.key, p.version, task).as_bytes());
    if bucket.as_bytes()[0] < b'8' {
        Ok((p.version, p.change))
    } else {
        Ok(("base".into(), String::new()))
    }
}

fn report(file: &str) -> Result<(Value, String)> {
    let b = state::bounded(Path::new(file), 16 * 1024 * 1024)?;
    let eval: Value = serde_json::from_slice(&b).map_err(|_| "invalid evaluation")?;
    Ok((eval, sha256_hex(&b)))
}

fn valid_hash(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())
}
fn rate(side: &Value, k: &str) -> Result<f64> {
    let n = side[k]["numerator"].as_u64().ok_or("missing observations")?;
    let d = side[k]["denominator"].as_u64().ok_or("missing sample size")?;
    if d == 0 || n > d {
        return Err("invalid evaluation sample size".into());
    }
    Ok(n as f64 / d as f64)
}
fn requirements(r: &Value) -> Result<()> {
    if r["independent"] != true
        || r["eligible"] != true
        || r["stop"] != false
        || !["critical_errors", "evidence_losses", "budget_violations", "unknown_tasks"]
            .iter()
            .all(|k| r[k] == 0)
        || r["sessions"].as_u64().unwrap_or(0) < r["min_sessions"].as_u64().unwrap_or(u64::MAX).max(2)
    {
        return Err("evaluation not eligible".into());
    }
    let m = &r["metrics"];
    let (a, b) = (&m["baseline"], &m["candidate"]);
    let (old, new) = (rate(a, "repeat")?, rate(b, "repeat")?);
    if new > old * 0.8 + f64::EPSILON
        || rate(b, "accuracy")? < 0.9
        || rate(b, "disturbance")? > 0.02
        || rate(b, "coverage")? <= rate(a, "coverage")?
        || rate(b, "first_pass")? < rate(a, "first_pass")?
        || ["coverage", "first_pass"]
            .iter()
            .any(|k| m["delta"][k]["ci95"][0].as_f64().is_none_or(|n| n < 0.0))
        || (old > 0.0 && m["repeat_reduction"]["ci95"][0].as_f64().is_none_or(|n| n < 0.0))
    {
        return Err("evaluation below target or insufficient evidence".into());
    }
    Ok(())
}

// Reports do not grant privileges. The operator must provide the pinned
// evaluator and protocol digests independently at a local CLI boundary.
pub(super) fn apply(
    scope: &Scope,
    path: &str,
    rev: u64,
    scorer: &str,
    protocol: &str,
    expected: &str,
    approve: bool,
) -> Result<Value> {
    let (r, evaluation) = report(path)?;
    if expected != evaluation {
        return Err("evaluation digest mismatch".into());
    }
    let version = r["candidate_version"]
        .as_str()
        .filter(|v| state::id(v) && *v != "base")
        .ok_or("invalid policy version")?;
    let change = r["change"].as_str().ok_or("missing change")?;
    if !valid_hash(scorer)
        || !valid_hash(protocol)
        || r["schema"] != "lmemory.assist.eval.v1"
        || r["scoring_sha256"] != scorer
        || r["protocol_sha256"] != protocol
        || r["project_key"] != scope.key
        || r["baseline_version"] != "base"
        || !r["input_sha256"].as_str().is_some_and(valid_hash)
        || !matches!(change, "tighten_scope" | "prefer_verified" | "limit_repeats")
    {
        return Err("untrusted evaluation or unsupported policy".into());
    }
    if r["mode"] == "trial" {
        if approve {
            return Err("trial monitoring requires evaluate".into());
        }
        return scope.change("evaluate", rev, |c| {
            let p = scope.policy(version)?;
            if c.active_version != version || p.change != change || p.scorer != scorer {
                return Err("not the active trial".into());
            }
            if r["stop"] == true
                || r["critical_errors"] != 0
                || r["evidence_losses"] != 0
                || r["budget_violations"] != 0
            {
                c.stopped.insert(version.into());
                c.previous_version = version.into();
                c.active_version = "base".into();
            }
            Ok(())
        });
    }
    if !matches!(r["mode"].as_str(), Some("offline" | "shadow")) {
        return Err("invalid evaluation mode".into());
    }
    requirements(&r)?;
    if !approve {
        return Ok(json!({"eligible":true,"trial":false,"evaluation":evaluation}));
    }
    if !enabled() || !adapt_enabled() || env::var("LMEMORY_ADAPT").as_deref() != Ok("trial") {
        return Err("trial disabled".into());
    }
    scope.change("approve", rev, |c| {
        if !super::can_learn(scope) {
            return Err("approval disabled".into());
        }
        if c.stopped.contains(version) || c.active_version != "base" {
            return Err("cannot replace current trial".into());
        }
        let name = format!("policies/{version}.json");
        let p = Policy {
            project_key: scope.key.clone(),
            version: version.into(),
            parent: "base".into(),
            change: change.into(),
            protocol: protocol.into(),
            scorer: scorer.into(),
            evaluation,
        };
        let bytes = serde_json::to_vec(&p).map_err(|_| "policy serialization")?;
        let target = scope.path(&name, true)?;
        if target.exists() {
            if state::bounded(&target, 8192)? != bytes {
                return Err("immutable policy already exists".into());
            }
        } else {
            crate::config::cas_write_file(&target, None, &bytes).map_err(|_| "policy write failed")?;
        }
        c.previous_version = c.active_version.clone();
        c.active_version = version.into();
        Ok(())
    })
}
