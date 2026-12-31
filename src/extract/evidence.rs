//! Model output can locate evidence. It is never itself a user instruction.
use super::*;

pub(super) fn turn_number<'de, D: serde::Deserializer<'de>>(de: D) -> Result<usize, D::Error> {
    let n = usize::deserialize(de)?;
    if n == 0 {
        return Err(serde::de::Error::custom("turn_idx must start at 1"));
    }
    Ok(n)
}

static INDIRECT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?ix)(?:例如|比如|举例|示例|假设|假如|引用|举个例子|原话是|待确认|不要记住|别记住|无需记住|不用记住|取消这条|不再适用|只读.{0,12}(?:审查|审计|review)|你是.{0,16}(?:审查|审计|助手|代理|agent)|\[TIME\s+BUDGET\]|(?:^|\n)\s*(?:>|user:|assistant:|agent:|system:)|\b(?:for\s+example|example|hypothetical|suppose|just\s+this|this\s+time|do\s+not\s+remember|as\s+an?\s+(?:agent|reviewer)|read.only\s+(?:review|audit))\b)"
).unwrap()
});
static LOCAL_CONTEXT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"是否|能否|可否|为什么|暂时|本轮|本次|这次|仅限今天|现在先|完成后(?:仅|只)返回|我?看+下效果|看看效果|先不改|暂不(?:改|发布|提交)").unwrap()
});
// A plan often mixes background facts with work delegated to the assistant.
static PLAN_REQUEST: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?ix)^(?:
        请|帮我|麻烦|先|只需|只要|只读|仅需|务必|不要|需要你|你要|你来|给我|把|按(?:照|你|上|原|这)|根据|
        将.{1,48}(?:改成|改为|发给|发送)|
        (?:please|can\s+you|could\s+you|would\s+you|help\s+me|run|send|commit|push|create|delete|write|check|update|fix)\b
    )").unwrap()
});
static PLAN_ACTION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:提交|推送|执行|检查|修改|修复|整理|生成|创建|删除|运行|安装|发布到|升级到)").unwrap()
});
static STATE_PREDICATE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:[\p{Han}A-Za-z0-9_-]{0,12}\s*(?:是|为)|已|共计|均已|完成了|成功了)").unwrap()
});

fn plan_request(s: &str) -> bool {
    PLAN_REQUEST.is_match(s) || PLAN_ACTION.find(s).is_some_and(|verb| {
        // A leading verb can also name a subject, as in “运行版本为 …”.
        let tail = &s[verb.end()..];
        !STATE_PREDICATE.is_match(tail) || tail.starts_with(['并', '到', '后', '前'])
    })
}
static PROHIBITION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^(?:严禁|禁止|不得|不可|不要直接|never\s+|must\s+not\s+)|[，,：:\s](?:否则\s*)?(?:严禁|禁止|不得|never\s+|must\s+not\s+))").unwrap()
});
static STANDING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?ix)(?:以后|今后|将来|每次|每当|每轮|始终|总是|下次|不要再|别再|一律|统一规定|长期遵守|今後は|必ず|앞으로|절대|\b(?:always|never|from\s+now\s+on|whenever|every\s+time|don'?t\s+ever|immer|niemals|il\s+faut\s+toujours|ne\s+jamais|nunca|siempre|никогда|всегда)\b)"
).unwrap()
});
static REMINDER: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:请|务必)?记住[：:，,\s]*").unwrap());
static RECURRENT_ACTION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:[前后时][，,：:\s]*(?:要|先|需|须|请|应|都|不得|不要|必须)|(?:以后|今后|下次|每次|每轮|始终|总是)(?:请|都|先|要|用|按|做|检查|[^。！？!?\n]{0,48}[，,：:\s]+(?:要|先|需|须|请|应|都|不得|不要|必须))|不要再|别再|今後は必ず|以后统一|\bdon'?t\s+ever\b)").unwrap()
});
static ASSISTANT_ERROR: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?ix)(?:你(?:们)?[^，。！？\n]{0,20}(?:错|不对|改坏|删|没|漏|忘)|^(?:改错了?|改坏了?|删错了?|建议不对|方案不对)[，,！!。:：\s]|\b(?:you\s+(?:got|forgot|didn't|modified|edited|skipped)|your\s+(?:suggestion|advice)|that'?s\s+wrong)\b)").unwrap()
});
static REMEDY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:不应该|应该|改为|改用|而是|先.{2,}再|\binstead\b)").unwrap()
});

pub(super) fn verbatim(text: &str) -> String {
    redact_secrets_always(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn is_correction(category: &str) -> bool {
    matches!(category, "wrong_edit" | "bad_advice" | "missing_test")
}

fn unsupported_prompt(ask: &str) -> bool {
    is_non_guardrail_one_off_prompt(ask)
        || is_scheduled_sop_template_session(&[RawTurnRef { hm: "", ask, answer: "", actions: &[] }])
        || INDIRECT.is_match(&URL_TOKEN_RE.replace_all(ask, "<url>"))
        || SELF_CORR_RE.is_match(ask)
        || ask.starts_with(['“', '「', '『', '"', '‘', '«'])
        || crate::redact::is_machine_noise(ask)
        || crate::import::has_no_capture_marker(ask)
        || crate::redact::contains_raw_secret(ask)
}

fn unsupported_context(ask: &str) -> bool {
    unsupported_prompt(ask)
        || ask.ends_with(['?', '？', '؟', '吗', '么'])
        || LOCAL_CONTEXT.is_match(&URL_TOKEN_RE.replace_all(ask, "<url>"))
        || MID_INTERROGATIVE_RE.is_match(ask)
        || PURE_QUESTION_CUE_RE.is_match(ask)
}

// A reminder can name the remaining scope of a single edit. A correction can
// also be the speaker amending a requirement, with no agent mistake at all.
pub(crate) fn automatic_rule_category(ask: &str) -> Option<String> {
    let ask = ask.trim();
    if ask.chars().count() > 500 || unsupported_context(ask) || compact_norm(ask).chars().count() < 5 {
        return None;
    }
    let direct = detect_correction_cue(ask).map(|(category, _)| category);
    let directive = RECURRENT_ACTION.is_match(ask)
        || DIRECTIVE_CUE_RE.find_iter(ask).any(|m| !matches!(m.as_str(), "总是" | "始终"));
    let correction = direct.as_deref().is_some_and(is_correction)
        && ASSISTANT_ERROR.is_match(ask) && (directive || REMEDY.is_match(ask));
    let explicit_reminder = REMINDER.find(ask).is_some_and(|prefix| {
        let task = ask[prefix.end()..].trim();
        RECURRENT_ACTION.is_match(task)
            || task.starts_with("不要") || PROHIBITION.is_match(task)
            || (task.starts_with('在') && directive)
    });
    let standing = RULE_DECL_HEADER_RE.is_match(ask)
        || PROHIBITION.is_match(ask)
        || explicit_reminder
        || (STANDING.is_match(ask) && direct.is_some() && !ask.contains("记住") && !direct.as_deref().is_some_and(is_correction))
        || (directive && (STANDING.is_match(ask)
            || RULE_NOUN_PHRASE_RE.is_match(ask) || BARE_GLOBAL_SCOPE_RE.is_match(ask)));
    if !standing && !correction {
        return None;
    }
    Some(direct.filter(|cat| correction || !is_correction(cat)).unwrap_or_else(|| "process_rule".into()))
}

pub(crate) fn uncertain_rule(ask: &str) -> bool {
    let ask = ask.trim();
    ask.chars().count() <= 500
        && (detect_correction_cue(ask).is_some() || matches_global_or_durable_rule(ask))
        && !unsupported_context(ask)
        && automatic_rule_category(ask).is_none()
}

// Routing may include long instructions even where automatic activation would be inappropriate.
pub(crate) fn has_durable_evidence(ask: &str) -> bool {
    automatic_rule_category(ask).is_some()
        || (!unsupported_context(ask) && (durable_requirement(ask) || detect_override_cue(ask)))
}

pub(super) fn rule_scope(ask: &str, project: &str) -> String {
    if has_project_specific_leak(ask, project) {
        return "project".into();
    }
    if has_explicit_global_scope(ask) {
        return "global".into();
    }
    // Let the existing scope resolver infer generic engineering constraints from user text only.
    String::new()
}

// Lexical overlap is only a relevance check for already recorded actions and preceding context.
fn shares_subject(statement: &str, source: &str) -> bool {
    let a = compact_norm(statement);
    let b = compact_norm(source);
    if a.chars().count() < 4 || b.chars().count() < 4 {
        return false;
    }
    if b.contains(&a) || a.contains(&b) {
        return true;
    }
    let terms = crate::tokenize::char_bigrams(&a);
    let evidence = crate::tokenize::char_bigrams(&b);
    let n = terms.intersection(&evidence).count();
    n >= 3 && n * 2 >= terms.len().min(evidence.len())
}

pub(super) fn previous_mistake(answer: &str, ask: &str) -> String {
    if answer.chars().count() <= 140 && !answer.contains(['?', '？', '؟']) && shares_subject(answer, ask) {
        verbatim(answer)
    } else {
        String::new()
    }
}

fn quoted_statement(text: &str, quote: &str, anchor: &str) -> bool {
    // Whitespace folding keeps each token intact. Redaction may synthesize
    // a placeholder, so those tokens cannot be used to rule out a match.
    if !text.contains(anchor) {
        return false;
    }
    let sentence = |s: &str| verbatim(s).trim_end_matches(['。', '.', '！', '!']).to_owned();
    !quote.is_empty() && (sentence(text) == quote || text.split(['\n', '。', '！', '!']).any(|s| sentence(s) == quote))
}

fn ground_rule_when(raw_when: &str, prev_ask: &str, cur_ask: &str) -> String {
    let w = verbatim(raw_when);
    if !(4..=100).contains(&w.chars().count())
        || w.contains("<!--")
        || w.contains("-->")
        || crate::redact::contains_raw_secret(raw_when)
        || crate::import::has_no_capture_marker(raw_when)
    {
        return String::new();
    }
    let generic = |t: &str| {
        matches!(
            t,
            "执行" | "运行" | "进行" | "使用" | "检查" | "处理" | "修改" | "操作" | "需要"
                | "可以" | "必须" | "时候" | "场景" | "当前" | "任务" | "相关" | "问题"
                | "修复" | "开发" | "编写" | "调整" | "所有" | "项目" | "任意" | "每个"
                | "run" | "use" | "when" | "do" | "fix" | "edit" | "check" | "update" | "task"
        )
    };
    let ctx_toks: HashSet<String> = crate::tokenize::tokens(&format!("{prev_ask} {cur_ask}"))
        .into_iter()
        .filter(|t| t.chars().count() >= 2)
        .collect();
    let variants: Vec<&str> = w.split(['|', '｜']).map(str::trim).filter(|s| !s.is_empty()).collect();
    if variants.is_empty() {
        return String::new();
    }
    let all_grounded = variants.iter().all(|var| {
        if var.chars().count() < 3 {
            return false;
        }
        let wtoks: HashSet<String> = crate::tokenize::tokens(var)
            .into_iter()
            .filter(|t| t.chars().count() >= 2)
            .collect();
        let specific: HashSet<String> = wtoks.iter().filter(|t| !generic(t)).cloned().collect();
        !specific.is_empty() && ctx_toks.intersection(&specific).count() >= specific.len().min(2)
    });
    if all_grounded { variants.join("|") } else { String::new() }
}

static FENCED_OR_QUOTED_SPAN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)```.*?```|~~~.*?~~~|(?:```|~~~).*$|“[^”]*”|「[^」]*」|『[^』]*』").unwrap()
});
static CLAUSE_NUMBER_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:\d+[.)）、]|（\d+）|\(\d+\)|[①②③④⑤⑥⑦⑧⑨⑩]|[-*•])\s*").unwrap()
});
static CLAUSE_DISCOURSE_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:另外|此外|还有|顺便(?:说一下)?)[，,：:\s]*").unwrap()
});
static CLAUSE_PREVIEW_TAIL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[，,\s]*(?:我?看+下效果|看看效果)\s*$").unwrap()
});

fn has_explicit_standing_cue(s: &str) -> bool {
    STANDING.is_match(s)
        || RULE_DECL_HEADER_RE.is_match(s)
        || RULE_NOUN_PHRASE_RE.is_match(s)
        || BARE_GLOBAL_SCOPE_RE.is_match(s)
        || REMINDER.is_match(s)
        || BETTER_SUGGESTION_CUE_RE.is_match(s)
}

fn unsupported_clause_parent(ask: &str) -> bool {
    is_scheduled_sop_template_session(&[RawTurnRef { hm: "", ask, answer: "", actions: &[] }])
        || INDIRECT.is_match(&URL_TOKEN_RE.replace_all(ask, "<url>"))
        || ask.trim_start().starts_with(['“', '「', '『', '"', '‘', '«'])
        || crate::redact::is_machine_noise(ask)
        || crate::import::has_no_capture_marker(ask)
        || crate::redact::contains_raw_secret(ask)
}

pub(crate) fn match_rule_clause(ask: &str, candidate: &str) -> Option<(String, String)> {
    let norm = |s: &str| verbatim(s).trim_matches(['。', '.', '！', '!', '；', ';', ' ']).to_owned();
    let cand = norm(candidate);
    if cand.is_empty() {
        return None;
    }
    if cand == norm(ask) {
        return automatic_rule_category(ask).map(|cat| (verbatim(ask), cat));
    }
    if unsupported_clause_parent(ask) {
        return None;
    }
    let parent_one_off = is_non_guardrail_one_off_prompt(ask);
    let scrubbed = FENCED_OR_QUOTED_SPAN_RE.replace_all(ask, "\n");
    for raw_sent in scrubbed.split(['\n', '。', '！', '!', '；', ';']) {
        let trimmed = raw_sent.trim();
        if trimmed.is_empty() {
            continue;
        }
        let no_tail = CLAUSE_PREVIEW_TAIL_RE.replace(trimmed, "");
        let unnumbered = if has_explicit_standing_cue(no_tail.trim()) {
            CLAUSE_NUMBER_PREFIX_RE.replace(no_tail.trim(), "")
        } else {
            std::borrow::Cow::Borrowed(no_tail.trim())
        };
        let stripped = CLAUSE_DISCOURSE_PREFIX_RE.replace(unnumbered.trim(), "");
        let no_zai = stripped.trim().strip_prefix('在').unwrap_or(stripped.trim());
        for variant in [trimmed, no_tail.trim(), unnumbered.trim(), stripped.trim(), no_zai.trim()] {
            let v_norm = norm(variant);
            if !v_norm.is_empty() && v_norm == cand {
                if parent_one_off && !has_explicit_standing_cue(variant) {
                    return None;
                }
                if let Some(cat) = automatic_rule_category(variant) {
                    return Some((verbatim(variant), cat));
                }
            }
        }
    }
    None
}

// Bind every accepted item to exactly one in-segment turn. An explicit index never falls back to another turn.
pub(crate) fn bind_item(
    it: &mut MemoryItem,
    turns: &[RawTurnRef<'_>],
    start: usize,
    end: usize,
    project: &str,
    agent: &str,
) -> bool {
    let rule = it.kind == "guardrail";
    if end > turns.len()
        || it.value.trim().is_empty()
        || it.value.contains("<!--")
        || it.value.contains("-->")
        || crate::redact::contains_raw_secret(&it.value)
    {
        return false;
    }
    let quote = verbatim(&it.value);
    let quote = quote.trim_end_matches(['。', '.', '！', '!']);
    let anchor = quote.split_whitespace().filter(|s| !s.contains("<redacted>")).max_by_key(|s| s.len()).unwrap_or("");
    let mut candidates = (start..end).filter_map(|i| {
        if it.turn_idx != 0 && it.turn_idx != i + 1 {
            return None;
        }
        let t = &turns[i];
        let value = it.value.trim();
        if rule {
            let (matched, category) = match_rule_clause(t.ask, value)?;
            return Some((i, "user", category, matched));
        }
        // Antigravity prepends /plan to the whole turn, including unrelated factual
        // statements. Keep the original text for rules, skills and provenance.
        let plan = t.ask.trim_start().strip_prefix("/plan")
            .filter(|s| agent == "antigravity" && s.starts_with(char::is_whitespace));
        let user = if let Some(body) = plan {
            let body = body.trim_start();
            !unsupported_prompt(body) && body.split(['\n', '。', '！', '!']).any(|sentence| {
                let s = sentence.trim();
                quoted_statement(s, quote, anchor) && !plan_request(s) && !s.contains(['?', '？', '؟']) && !unsupported_context(s)
            })
        } else {
            quoted_statement(t.ask, quote, anchor) && !unsupported_context(t.ask)
        };
        let assistant = it.kind == "fact" && quoted_statement(t.answer, quote, anchor);
        if user && assistant && it.source_role.is_empty() {
            return None;
        }
        if user && it.source_role != "assistant" {
            Some((i, "user", String::new(), String::new()))
        } else if assistant {
            Some((i, "assistant", String::new(), String::new()))
        } else {
            None
        }
    });
    let Some((idx, role, category, matched_rule)) = candidates.next() else {
        return false;
    };
    if candidates.next().is_some() || (!it.source_role.is_empty() && it.source_role != role) {
        return false;
    }
    let t = &turns[idx];
    it.turn_idx = idx + 1;
    it.source_role = role.into();
    it.ts = t.hm.into();
    it.aliases = verbatim(&it.aliases);
    it.slot = verbatim(&it.slot);
    it.entity = verbatim(&it.entity);
    it.value = verbatim(&it.value);
    if rule {
        it.value = matched_rule;
        it.scope = rule_scope(&it.value, project);
        it.category = category;
        it.old_value = idx
            .checked_sub(1)
            .filter(|_| is_correction(&it.category))
            .map(|i| previous_mistake(turns[i].answer, &it.value))
            .unwrap_or_default();
        let prev_ask = idx.checked_sub(1).map(|i| i.to_owned()).and_then(|i| turns.get(i)).map(|p| p.ask).unwrap_or("");
        it.when = ground_rule_when(&it.when, prev_ask, &it.value);
        if it.when.is_empty()
            && is_correction(&it.category)
            && !STANDING.is_match(&it.value)
            && !PROHIBITION.is_match(it.value.trim())
            && !RULE_DECL_HEADER_RE.is_match(it.value.trim())
            && !has_explicit_global_scope(&it.value)
        {
            let pa = prev_ask.trim();
            if (4..=80).contains(&pa.chars().count())
                && !unsupported_context(pa)
                && detect_correction_cue(pa).is_none()
            {
                it.when = ground_rule_when(pa, prev_ask, "");
            }
        }
    } else {
        let source = if role == "user" { t.ask } else { t.answer };
        if !it.entity.is_empty() && !source.contains(it.entity.trim()) {
            it.entity.clear();
        }
        if !it.old_value.is_empty()
            && !(role == "user" && detect_override_cue(source) && source.contains(it.old_value.trim()))
        {
            it.old_value.clear();
        }
        if role != "user" || !has_explicit_global_scope(t.ask) || has_project_specific_leak(source, project) {
            it.scope = "project".into();
        }
    }
    true
}

static SUCCESS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)(?:验证通过|验收通过|回读一致|核对一致|校验通过|全部通过|测试通过|执行成功|\b(?:verified|passed|succeeded|validated)\b)"
).unwrap()
});
static FAILED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)(?:失败|未(?:能|做|通过|执行|运行|验|检查|测试)|没有|尚未|不通过|不一致|无法|待确认|未确认|\b(?:not|failed|failure|skipped|pending|blocked|unverified|unable|cannot)\b)"
).unwrap()
});
static REJECT_CHANGE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:不要|不得|禁止|别|无需|不能|暂缓|不允许|不必|不再|取消|不可|\b(?:no|not|never|don'?t|avoid|stop|without)\b)",
    )
    .unwrap()
});

pub(super) fn bind_skill(action: &mut SkillAction, raw: &Value, segment: &[RawTurnRef<'_>], start: usize) -> bool {
    if matches!(action, SkillAction::Noop { .. }) {
        return true;
    }
    let source = match raw.get("turn_idx") {
        Some(v) => match v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| n.checked_sub(start + 1))
            .and_then(|i| segment.get(i))
        {
            Some(t) => Some(t),
            None => return false,
        },
        None if segment.len() == 1 => segment.first(),
        None => None,
    };
    let verified = source.is_some_and(|t| {
        let op = raw["operation"].as_str().unwrap_or("").trim();
        let proof = raw["verification"].as_str().unwrap_or("").trim();
        !op.is_empty()
            && t.actions.iter().any(|a| verbatim(a) == op)
            && SUCCESS.is_match(proof)
            && !FAILED.is_match(t.answer)
            && verbatim(t.answer).contains(proof)
            && matches!(action, SkillAction::Create { steps, verify_cmd, .. } | SkillAction::Update { steps, verify_cmd, .. }
                if steps.iter().any(|s| shares_subject(s, op))
                    && steps.iter().all(|s| t.actions.iter().any(|a| shares_subject(s, a)))
                    && (verify_cmd.is_empty() || t.actions.iter().any(|a| a.contains(verify_cmd.trim()))))
    });
    let approval = |target: &str, verbs: &[&str]| {
        source.is_some_and(|t| {
            !target.is_empty()
                && !unsupported_context(t.ask)
                && !REJECT_CHANGE.is_match(t.ask)
                && t.ask
                    .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                    .any(|word| word.eq_ignore_ascii_case(target))
                && verbs.iter().any(|v| t.ask.to_lowercase().contains(*v))
        })
    };
    match action {
        SkillAction::Create { confidence, .. } => {
            if !verified {
                *confidence = "medium".into();
            }
            true
        }
        SkillAction::Update { skill_id, promote, verify_cmd, steps, pitfalls, rewrite_version, .. } => {
            if source.is_some_and(|t| REJECT_CHANGE.is_match(t.ask)) {
                return false;
            }
            let approved = approval(skill_id, &["转正", "promote", "activate"]);
            if !verified && !approved {
                *promote = false;
            }
            verified
                || (rewrite_version.is_none()
                    && (approved || approval(skill_id, &["修改", "补充", "更新", "update", "rewrite"]))
                    && source.is_some_and(|t| {
                        steps
                            .iter()
                            .chain(pitfalls.iter())
                            .chain([&*verify_cmd])
                            .all(|addition| t.ask.contains(addition.as_str()))
                    }))
        }
        SkillAction::Merge { keep_id, drop_ids, name, use_when, steps, pitfalls, verify_cmd, .. } => {
            // Permission to combine two existing procedures is not permission to add commands.
            name.clear();
            use_when.clear();
            steps.clear();
            pitfalls.clear();
            verify_cmd.clear();
            let verbs = ["合并", "merge"];
            approval(keep_id, &verbs) && !drop_ids.is_empty() && drop_ids.iter().all(|id| approval(id, &verbs))
        }
        SkillAction::Retire { skill_id, .. } => approval(skill_id, &["废弃", "停用", "退役", "retire", "deprecate"]),
        SkillAction::Noop { .. } => true,
    }
}
