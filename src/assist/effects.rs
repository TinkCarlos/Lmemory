//! Correlate an explicit human result with one version of one skill.
//! A tool request, an assistant claim and a successful project check are
//! different events. Old, unversioned use records remain descriptive only.
use super::{
    learning::{self, View},
    state::Scope,
    Result,
};
use crate::{config::sha256_hex, markdown, ops};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Evidence {
    pub subject: String,
    pub version: usize,
    pub outcome: Outcome,
    pub line: usize,
    pub turn: String,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Shown,
    Chosen,
    Executed,
    Passed,
    Failed,
    Corrected,
}

// The operator must explicitly name an unambiguous, versioned skill. Never
// attribute subsequent generic success to a previous citation or a new version.
static REFERENCE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s〔\[(（])([a-z0-9_-]{1,64})(?:@v?|\s+v)([1-9][0-9]*)(?:$|[\s〕\])），,。.!！])")
        .unwrap()
});
pub(super) fn evidence(turn: &markdown::ParsedTurn) -> Option<Evidence> {
    let text = turn.ask_raw.trim();
    if text.chars().count() > 120
        || text.contains(['\n', '?', '？', '"', '“', '\x60'])
        || learning::contains(
            text,
            &[
                "如果",
                "比如",
                "举例",
                "假设",
                "请",
                "提示词",
                "示例",
                "假如",
                "可能",
                "未执行",
                "没有执行",
                "尚未",
            ],
        )
    {
        return None;
    }
    let mut refs = REFERENCE.captures_iter(text);
    let c = refs.next()?;
    if refs.next().is_some() {
        return None;
    }
    let label = text.replace(c.get(0)?.as_str(), "").to_lowercase();
    let outcome = match label.trim_matches(|c: char| c.is_whitespace() || "，,。.!！".contains(c)) {
        "已看到建议" | "我看到了提示" | "shown" => Outcome::Shown,
        "已采纳" | "我采纳了" | "adopted" => Outcome::Chosen,
        "我已执行" | "已执行" | "executed" => Outcome::Executed,
        "我已执行并验收通过" | "已执行并验证通过" | "executed and verified" => {
            Outcome::Passed
        }
        "我已执行但验收失败" | "已执行但验证失败" | "executed and failed" => Outcome::Failed,
        "不再推荐" | "以后别推荐" | "stop recommending" => Outcome::Corrected,
        _ => return None,
    };
    Some(Evidence {
        subject: c[1].into(),
        version: c[2].parse().ok()?,
        outcome,
        line: turn.ask_line,
        turn: sha256_hex(text.as_bytes()),
    })
}

pub(super) fn stats(scope: &Scope, view: &View) -> Result<Value> {
    let versions = ops::project_skill_versions(scope.vault, scope.root).map_err(|_| "skills unavailable")?;
    let usage = ops::checked_card_usage(scope.vault)?;
    let mut by_task = BTreeMap::new();
    for s in &view.sources {
        if s.effects.is_empty() || !learning::eligible(&s.day) || super::current(scope, s).is_none() {
            continue;
        }
        for report in s.effects.iter().rev() {
            if versions.get(&report.subject) != Some(&report.version) {
                continue;
            }
            let events = by_task.entry((&report.subject, &s.task)).or_insert_with(BTreeSet::new);
            if matches!(report.outcome, Outcome::Passed | Outcome::Failed) {
                if events.contains(&Outcome::Passed) || events.contains(&Outcome::Failed) {
                    continue;
                }
                events.insert(Outcome::Executed);
            }
            events.insert(report.outcome);
        }
    }
    let mut stats = Vec::new();
    for (id, version) in &versions {
        let raw = usage.get(id).cloned().unwrap_or_default();
        let count = |event: Outcome| {
            by_task.iter().filter(|((name, _), e)| *name == id && e.contains(&event)).count()
        };
        let (passed, failed) = (count(Outcome::Passed), count(Outcome::Failed));
        let action = if count(Outcome::Corrected) > 0 {
            "suppress"
        } else if failed > 0 {
            "review"
        } else if passed > 0 {
            "verified"
        } else {
            "unknown"
        };
        stats.push(json!({"skill":id,"version":version,
            "unattributed":{"offered":raw.offered,"fetched":raw.fetched,"mentioned":raw.mentioned,"updated":raw.updated,
                "adopted":raw.adopted,"used":raw.used,"again":raw.again},
            "displayed":count(Outcome::Shown),"adopted":count(Outcome::Chosen),
            "executed":count(Outcome::Executed),"passed":passed,"failed":failed,
            "corrected":count(Outcome::Corrected),"recommendation":action}));
    }
    Ok(json!({"project_key":scope.key,"skills":stats}))
}
