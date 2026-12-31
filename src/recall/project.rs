//! Supplement global retrieval with recent matching turns from the exact project root.
use super::*;

type Key = (i64, usize);

// An explicit path can disambiguate checkouts with the same name.
pub(crate) fn outside_request(ctx: &RecallProjectCtx, root: &str, query: &str) -> bool {
    if ctx.project_root.is_empty() || root.is_empty() || ctx.matches_doc("", root) {
        return false;
    }
    fn named(text: &str, value: &str) -> bool {
        let path = Path::new(value).is_absolute();
        // In mixed-script prose require project or comparison context for an
        // embedded name. Mentioning a tool does not select its repository.
        text.match_indices(value).any(|(i, _)| {
            let before = &text[..i];
            let end = &text[i + value.len()..];
            let mixed = !path
                && value.is_ascii()
                && (["项目", "仓库", "工程"].iter().any(|w| end.starts_with(w))
                    || ["对比", "比较", "相比"].iter().any(|w| before.ends_with(w)));
            let continues = |c: char| {
                (c.is_alphanumeric() && !(mixed && crate::tokenize::is_cjk(c)))
                    || matches!(c, '-' | '_' | '.' | '/' | '\\')
            };
            let end = if path {
                end.strip_prefix(std::path::MAIN_SEPARATOR).unwrap_or(end)
            } else {
                end
            };
            !before.chars().next_back().is_some_and(continues)
                && !end.chars().next().is_some_and(continues)
        })
    }
    if named(query, root)
        || (cfg!(windows) && named(&query.to_ascii_lowercase(), &root.to_ascii_lowercase()))
    {
        return false;
    }
    let Some(name) = Path::new(root).file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    ctx.project_name.eq_ignore_ascii_case(name)
        || !named(&query.to_ascii_lowercase(), &name.to_ascii_lowercase())
}

// Describe the visible answer, never infer execution from a request or a page title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Report {
    Passed,
    Failed,
    Intent,
    Design,
    Statement,
}

static CHECK_COUNTS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
            r"(?:本地|隔离|回归|集成|单元|自动化|专项|功能|端到端|全链路){0,2}(?:测试|复测|校验|验收|验证)[：: *]*(\d{1,6})\s*/\s*(\d{1,6})[ *]*(?:全部|均)?通过[* ]*(?:$|[。！；;，,：:\n])"
        ).unwrap()
});

fn complete_count(c: &regex::Captures<'_>) -> bool {
    c[1] == c[2] && c[2].parse::<u32>().is_ok_and(|total| total > 0)
}

impl Report {
    pub(crate) fn from_lead(text: &str) -> Self {
        static INTENT: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
            r"(?i)^(?:我(?:们)?(?:先|会|将|准备|打算|正在)|接下来|下一步|计划|准备|建议先|需要先|待确认|待验证|即将|(?:i|we)(?:'ll| will| plan to)\b|next steps?\b|planning to\b)"
        ).unwrap()
        });
        static QUALIFIER: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
            r"(?i)不|没|未|无|若|待|将|计划|假如|假设|如果|希望|是否|能否|可能|预计|预期|目标|应该|需要|示例|举例|撤回|有误|[?？]|\b(?:not|never|no|if|expect|example|will|might|should|would|could|retracted)\b"
        ).unwrap()
        });
        static RESULT: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
            r"(?i)^(?:(?:本次|当次|本地|线上|生产|端到端|全链路|全流程|集成|回归|自动化|功能|接口|单元|最终|实际|已){0,3}(?:验收|验证|实测|测试|复测|校验|核验|联调)(?:已|全部|均)?(?:通过|成功|失败|未通过)|tests? (?:passed|failed)|verified successfully|verification failed)(?:$|[：:，,。.!！;；]|\s+(?:on|in|for|at)\b)"
        ).unwrap()
        });
        let lead =
            text.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '#' | '-'));
        if INTENT.is_match(lead) {
            return Self::Intent;
        }
        let clause = lead
            .split(['。', '！', '\n', ';', '；'])
            .next()
            .unwrap_or_default();
        // A ratio describes the reported check set, not the entire operation.
        if let Some(counts) = CHECK_COUNTS
            .captures(clause)
            .filter(|c| c.get(0).unwrap().start() == 0)
        {
            let end = counts.get(0).unwrap().end();
            return if complete_count(&counts)
                && !QUALIFIER.is_match(&clause[end..])
                && !Self::contradicted(&lead[end..], false)
            {
                Self::Passed
            } else {
                Self::Statement
            };
        }
        let Some(marker) = RESULT.find(clause) else {
            return Self::Statement;
        };
        let matched = marker.as_str();
        if QUALIFIER.is_match(&clause[marker.end()..]) {
            return Self::Statement;
        }
        let failed = matched.contains("失败")
            || matched.contains("未通过")
            || matched.to_ascii_lowercase().contains("failed");
        if Self::contradicted(&lead[marker.end()..], failed) {
            Self::Statement
        } else if failed {
            Self::Failed
        } else {
            Self::Passed
        }
    }

    fn contradicted(rest: &str, failed: bool) -> bool {
        static RETRACTED: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
            r"(?i)撤回|更正|作废|纠正|结论有误|说错|误报|回滚|不成立|\b(?:retracted|reversed|correction|rolled back|false positive)\b"
        ).unwrap()
        });
        static POSITIVE: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?i)通过|成功|\b(?:passed|succeeded|successful)\b").unwrap());
        static NEGATIVE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
            r"(?i)未通过|不通过|没有通过|未成功|没成功|(?:验证|实测|验收|联调|测试|复测|最终|结果|实际|重试|仍然|但)[\s:：*]*(?:又|仍|已)?失败|\b(?:failed|unsuccessful|did not pass)\b"
        ).unwrap()
        });
        RETRACTED.is_match(rest)
            || if failed {
                POSITIVE.is_match(rest)
            } else {
                NEGATIVE.is_match(rest)
                    || CHECK_COUNTS
                        .captures_iter(rest)
                        .any(|c| !complete_count(&c))
            }
    }

    pub(crate) fn from_answer(ans_raw: &str) -> Self {
        static DESIGN_LEAD: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
                r"(?i)^(?:已完成|已编写|已输出|已整理|已更新|这是|以下是)[^。！？\n]{0,48}(?:(?:详细)?(?:开发|技术|系统|架构|方案)设计(?:初稿|文档|方案|稿)|设计初稿|方案初稿|\b(?:design draft|design document|implementation plan)\b)",
            )
            .unwrap()
        });
        static DESIGN_ONLY_BODY: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
                r"(?i)(?:未修改(?:产品)?代码|不修改(?:产品)?代码|先不改代码|尚未(?:实施|开发|实现产品功能)|仅完成设计|\bno (?:product )?code (?:modified|changed|implemented)\b|\bdesign only\b)",
            )
            .unwrap()
        });
        static CODE_DONE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
                r"(?i)(?:已修复|已解决|已上线|已部署|已改为|已删除|查清了|已查清|已按[^。！？\n]{0,16}修改|已更新(?:代码|配置)|(?:^|[^未没待])(?:验收通过|测试通过|实测通过))",
            )
            .unwrap()
        });
        static TAIL_INTENT: Lazy<Regex> = Lazy::new(|| {
            Regex::new(
                r"(?i)^(?:我(?:们)?(?:接着|先|接下来|准备|将|会|正在)(?:对一下|核对|查看|排查|检查|看下|确认|分析|定位)|接下来我(?:们)?(?:会|先))",
            )
            .unwrap()
        });
        let trimmed = ans_raw.trim();
        let lead = trimmed
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '#' | '-'));
        let first_clause = lead
            .split(['。', '！', '\n', ';', '；'])
            .next()
            .unwrap_or_default()
            .trim();
        let base = Self::from_lead(trimmed);
        if matches!(base, Self::Passed | Self::Failed | Self::Intent) {
            return base;
        }
        let code_done = CODE_DONE.is_match(trimmed);
        if (DESIGN_LEAD.is_match(first_clause) || DESIGN_ONLY_BODY.is_match(trimmed)) && !code_done {
            return Self::Design;
        }
        if trimmed.chars().count() <= 260 && !code_done {
            let tail = trimmed
                .split(['。', '！', '\n', ';', '；'])
                .map(str::trim)
                .rfind(|s| !s.is_empty())
                .unwrap_or_default();
            let tail = tail.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '#' | '-'));
            if TAIL_INTENT.is_match(tail) {
                return Self::Intent;
            }
        }
        base
    }

    pub(crate) fn guidance(self, zh: bool) -> &'static str {
        match (self,zh) {
            (Self::Passed,true) => "原答报告当次验证通过。说明当时的对象、执行条件和结果，不可外推到当前或其他对象。",
            (Self::Failed,true) => "原答报告当次验证失败。请核对是否有后续修复，勿推断当前状态。",
            (Self::Intent,true) => "开头是计划或进展。若没有明确的执行结果，请回答尚未确认，绝不能声称已完成。",
            (Self::Design,true) => "原答仅为设计方案或文档初稿，不代表产品代码或功能已开发实现。回答时必须明确说明仅完成设计/方案、尚未证实代码已落地。",
            (Self::Statement,true) => "只引用与问题相符的事实，区分已做、待做和未验证的部分。",
            (Self::Passed,false) => "The reply reports a past check passed. State the subject, conditions and result, without extending it to other cases.",
            (Self::Failed,false) => "The reply reports a past check failed. Check for later fixes before inferring current status.",
            (Self::Intent,false) => "The reply starts with intent or progress. Never claim completion without an explicit result.",
            (Self::Design,false) => "The reply records a design draft or plan only, not implemented product code. State clearly that only design was completed.",
            (Self::Statement,false) => "Keep performed, planned and unverified work separate.",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Focus {
    rel: String,
    pub line: usize,
    pub report: Report,
    answer_hash: String,
    pub reference: Option<(String, SnippetLine)>,
}

impl Focus {
    pub(crate) fn current(&self, turn: &crate::markdown::ParsedTurn) -> bool {
        !turn.is_refusal
            && !turn.is_digest_bullet
            && turn.ans_line == self.line
            && crate::config::sha256_hex(turn.ans_raw.as_bytes()) == self.answer_hash
    }

    fn has_reversal(turn: &TurnMatch, report: Report) -> bool {
        let first = turn.ans_raw.split_once(['。', '！', '\n', ';', '；', '.']);
        first.is_some_and(|(_, rest)| Report::contradicted(rest, report == Report::Failed))
    }

    pub(super) fn from_answer(
        rel: &str,
        turn: &TurnMatch,
        snippets: &[SnippetLine],
    ) -> Option<Self> {
        if snippets.iter().any(|s| s.text.starts_with("(superseded")) {
            return None;
        }
        let answer = snippets
            .iter()
            .filter(|s| s.line == turn.ans_line)
            .find_map(|s| {
                s.text
                    .strip_prefix("**答**：")
                    .or_else(|| s.text.strip_prefix("**A**: "))
            })?;
        let head = answer.trim_end_matches('…').trim();
        if head.is_empty()
            || !single_line_clean(&turn.ans_raw, head.chars().count() + 2).starts_with(head)
            || crate::markdown::pending_evidence(head)
        {
            return None;
        }
        let mut report = Report::from_answer(&turn.ans_raw);
        if report == Report::Statement {
            report = Report::from_lead(head);
        }
        // A later retraction outside the visible lead can veto a label, never create one.
        if matches!(report, Report::Passed | Report::Failed) && Self::has_reversal(turn, report) {
            report = Report::Statement;
        }
        Some(Self {
            rel: rel.into(),
            line: turn.ans_line,
            answer_hash: crate::config::sha256_hex(turn.ans_raw.as_bytes()),
            report,
            reference: None,
        })
    }
}

impl RecallResult {
    pub(crate) fn project_focus(&self) -> Option<&Focus> {
        let f = self.focus.as_ref()?;
        let top = self.hits.first()?;
        (top.rel == f.rel
            && top.status == "imported"
            && !self.partial
            && !self.stale_index_detected
            && self.conflict.is_none()
            && self.unseen_note.is_none()
            && self.missing_identifiers.is_empty()
            && top.identifier.is_none()
            && top.generated_answer.is_none()
            && top.conflict.is_none()
            && top.snippets.iter().any(|s| {
                s.line == f.line && (s.text.starts_with("**答**") || s.text.starts_with("**A**"))
            }))
        .then_some(f)
    }
}
#[derive(Debug, Clone)]
pub(crate) struct Prior {
    pub digest: String,
    pub vector: Option<Vec<f32>>,
}

pub(crate) fn allow_fuzzy_prior(q: &str) -> bool {
    !q.contains(char::is_numeric)
        && crate::tokenize::extract_anchors(q).is_empty()
        && extract_proper_entities(q).is_empty()
}

#[derive(Default)]
pub(super) struct Matches {
    pub subject: Option<Key>,
    pub outcome: Option<Key>,
    pub continuation: Option<Key>,
}

static HISTORY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)之前|此前|当时|上次|以前|先前|原来|上回|曾经|记得|印象|验证|验收|测试|实测|核实|复查|联调|结果|\b(previously|earlier|last time|before|tested|verified|results?)\b"
).unwrap()
});
static CHECKED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)(?:验证|验收|实测|测试|复测|校验|核验)(?:已|全部|均)?(?:通过|成功|失败)|(?:验收|验证)未通过|\b(?:tests? (?:passed|failed)|verified successfully|verification failed)\b"
).unwrap()
});
static TOOL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)(?:使用|调用|用|通过)\s*lmemory(?:_ask)?\s*(?:查|搜|检索|回忆|回顾)|\b(?:use|using)\s+lmemory\b"
).unwrap()
});
static FRAME: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
    r"(?i)我记得|我印象里|已经|是不是|通过|成功|失败|完成|跑通|查一下|看下|一下|这个|那个|这些|那些|我们|你们|他们|现在|怎么|什么|帮我|是否|情况|怎么样|\b(it|this|that|we|you|they|was|is|did|the|test|pass|work|again)\b"
).unwrap()
});

fn subject(query: &str) -> String {
    // Only the user parts of an explicitly labelled dialogue can carry the subject.
    let users: Vec<_> = query
        .lines()
        .filter_map(|line| {
            let (role, text) = line.split_once([':', '：'])?;
            matches!(role.trim(), "用户" | "User" | "user").then_some(text.trim())
        })
        .collect();
    let body = if users.is_empty() {
        query.to_owned()
    } else {
        users.join(" ")
    };
    TOOL.replace_all(&body, " ").into_owned()
}

pub(crate) fn terms(query: &str) -> Vec<String> {
    let body = subject(query);
    let core = HISTORY.replace_all(&body, " ");
    let core = FRAME.replace_all(&core, " ");
    tokens(&core)
        .into_iter()
        .filter(|w| w.chars().count() >= 2 && !crate::tokenize::is_en_stopword(w))
        .take(96)
        .collect()
}

pub(crate) fn continues(current: &[String], prior: &[String]) -> bool {
    let overlap: HashSet<_> = current.iter().filter(|w| prior.contains(w)).collect();
    current.is_empty() || overlap.len() >= 2
}

fn anchors(text: &str) -> impl Iterator<Item = String> + '_ {
    crate::tokenize::extract_anchors(text)
        .into_iter()
        .filter(|a| {
            a.len() >= 6
                && a.bytes().any(|b| b.is_ascii_lowercase())
                && (a.starts_with(|c: char| c.is_ascii_lowercase())
                    && a.bytes().any(|b| b.is_ascii_uppercase())
                    || text.contains(&format!("`{a}`")))
        })
}

// Compare questions directly so a long answer cannot win by mentioning many unrelated topics.
pub(super) fn paraphrase(
    vault: &Path,
    con: &Connection,
    ctx: &RecallProjectCtx,
    qa: &QueryAnalysis,
    vector: &[f32],
    blocked: &HashSet<i64>,
    today: &str,
) -> rusqlite::Result<(Option<Key>, Option<Key>)> {
    if embed::model_tag() != embed::DEFAULT_MODEL_ID || embed::align_questions() {
        return Ok((None, None));
    }
    // An incomplete backfill can hide a close runner-up. Keep ordinary retrieval until it finishes.
    let mut stmt = con.prepare_cached(
        "SELECT t.rid,t.turn_idx,e.vec FROM docs_meta d CROSS JOIN turns t USING(rid)
         CROSS JOIN embeddings e ON e.unit_kind='ask' AND e.unit_id=t.turn_id AND e.rid=t.rid
         WHERE d.project_root=?1 AND d.doc_type='session-excerpt' AND d.status='imported'
           AND d.tier='log' AND d.kb_kind='' AND t.is_refusal=0 AND t.is_digest=0 AND t.ans_raw<>''
           AND e.model=?2 AND e.dim=?3
           AND EXISTS(SELECT 1 FROM meta WHERE k='vector_profile' AND v=?4)
           AND NOT EXISTS(SELECT 1 FROM meta WHERE k='embed_dirty')",
    )?;
    let mut scores = Vec::new();
    let mut rows = stmt.query(params![
        ctx.project_root,
        embed::DEFAULT_MODEL_ID,
        vector.len(),
        index::ask_profile()
    ])?;
    while let Some(row) = rows.next()? {
        let rid = row.get(0)?;
        if blocked.contains(&rid) {
            continue;
        }
        let bytes = row.get_ref(2)?.as_blob().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Blob, Box::new(e))
        })?;
        let key = (rid, row.get::<_, usize>(1)?);
        if let Some(sim) = question_cosine(vector, bytes) {
            scores.push((sim, key));
        }
    }
    if scores.len() < 4 {
        return Ok((None, None));
    }
    scores.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let (best, first) = scores[0];
    if best < 0.91 || best - scores[scores.len() / 2].0 < 0.035 {
        return Ok((None, None));
    }
    let ties = scores.partition_point(|s| best - s.0 < 0.008);
    let exact = (ties > 1)
        .then(|| adjacent_followup(con, ctx, &scores[..ties]))
        .flatten();
    let by_prior = match (exact, &ctx.adjacent) {
        (Some(link), _) => Some((link.key, true)),
        (None, Some(prior)) => adjacent_question(con, &scores, prior, &qa.cleaned)?,
        _ => None,
    };
    let eligible = |key: Key| -> rusqlite::Result<bool> {
        let (rel, ask): (String, String) = con.query_row(
            "SELECT d.rel,t.ask_raw FROM turns t JOIN docs_meta d USING(rid) WHERE t.rid=?1 AND t.turn_idx=?2",
            params![key.0, key.1], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(same_numbers(&qa.cleaned, &ask)
            && anchors_present(qa, &ask)
            && matches!(
                revalidate_hit_on_disk(
                    vault,
                    con,
                    &rel,
                    &zones::canon(vault, &rel),
                    "session-excerpt",
                    today,
                    Some(ctx),
                    false
                ),
                DiskCheck::Unchanged
            ))
    };
    // When the two signals disagree, retain the standalone match as secondary evidence.
    // Very short standalone questions need more separation than a longer paraphrase.
    let separated = qa.norm.chars().count() >= 8 || (best >= 0.92 && best - scores[1].0 >= 0.012);
    let direct = if ties == 1 && separated && eligible(first)? {
        Some(first)
    } else {
        None
    };
    if let Some((key, shared)) = by_prior.filter(|(k, _)| Some(*k) != direct) {
        if eligible(key)? {
            // An unrelated previous question cannot displace an independent current match.
            if !shared && direct.is_some() {
                return Ok((direct, Some(key).filter(|k| k.0 != first.0)));
            }
            return Ok((Some(key), direct.filter(|k| k.0 != key.0)));
        }
    }
    Ok((direct, None))
}

// Only the previous question of a close current candidate can help resolve the tie.
fn adjacent_question(
    con: &Connection,
    scores: &[(f32, Key)],
    prior: &Prior,
    query: &str,
) -> rusqlite::Result<Option<(Key, bool)>> {
    let floor = (scores[0].0 - 0.03)
        .max(0.90)
        .max(scores[scores.len() / 2].0 + 0.025);
    let n = scores.partition_point(|s| s.0 >= floor);
    if !(2..=32).contains(&n) {
        return Ok(None);
    }
    let mut stmt=con.prepare_cached(
        "SELECT t.ask_raw,e.vec FROM turns t JOIN embeddings e ON e.rid=t.rid AND e.unit_id=t.turn_id
         WHERE t.rid=?1 AND t.turn_idx=?2 AND t.is_refusal=0 AND t.is_digest=0 AND t.ans_raw<>''
           AND e.unit_kind='ask' AND e.model=?3")?;
    let mut pairs = Vec::new();
    for &(_, key) in &scores[..n] {
        let Some(idx) = key.1.checked_sub(1) else {
            continue;
        };
        let row = stmt
            .query_row(params![key.0, idx, embed::DEFAULT_MODEL_ID], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })
            .optional()?;
        let Some((ask, bytes)) = row else { continue };
        let support = if crate::config::sha256_hex(ask.trim().as_bytes()) == prior.digest {
            1.0
        } else if let Some(v) = prior.vector.as_deref().filter(|_| allow_fuzzy_prior(&ask)) {
            let Some(sim) = question_cosine(v, &bytes) else {
                continue;
            };
            sim
        } else {
            continue;
        };
        pairs.push((support, key, ask));
    }
    pairs.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let Some((support, key, ask)) = pairs.first() else {
        return Ok(None);
    };
    if *support < 0.94 || pairs.get(1).is_some_and(|x| support - x.0 < 0.02) {
        return Ok(None);
    }
    let previous = terms(ask);
    let shared = terms(query).iter().any(|w| previous.contains(w));
    Ok(Some((*key, shared)))
}

fn anchors_present(qa: &QueryAnalysis, ask: &str) -> bool {
    let lower = ask.to_ascii_lowercase();
    qa.anchors
        .iter()
        .chain(extract_proper_entities(&qa.cleaned).iter())
        .all(|name| {
            name.bytes().all(|b| b.is_ascii_alphanumeric())
                && identifier_position(&lower, &name.to_ascii_lowercase()).is_some()
        })
}

fn same_numbers(query: &str, ask: &str) -> bool {
    fn numbers(s: &str) -> impl Iterator<Item = String> + '_ {
        static VALUE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"(?:[<>≥≤!=≠]=?\s*)?(?:[+−-]\s*)?\d+(?:[.,]\d+)*(?:\s*[%％])?").unwrap()
        });
        VALUE
            .find_iter(s)
            .map(|m| m.as_str().split_whitespace().collect())
    }
    numbers(query).next().is_none() || numbers(query).eq(numbers(ask))
}

pub(super) fn candidates(
    vault: &Path,
    con: &Connection,
    ctx: &RecallProjectCtx,
    query: &str,
    blocked: &HashSet<i64>,
    today: &str,
) -> rusqlite::Result<Matches> {
    let current = terms(query);
    let words: HashSet<_> = current.iter().chain(&ctx.topic).collect();
    if words.len() < 2 || words.len() > 96 {
        return Ok(Matches::default());
    }
    let history = HISTORY.is_match(&subject(query));
    // Keep the indexed rid lookup inside the project loop even on a large multi-project vault.
    let mut stmt = con.prepare_cached(
        "SELECT t.rid,t.turn_idx,substr(t.ask_raw,-512),substr(t.ans_raw,1,1200),d.rel,substr(t.ask_raw,1,192)
         FROM docs_meta d CROSS JOIN turns t USING(rid)
         WHERE d.project_root=?1 AND d.doc_type='session-excerpt' AND d.status='imported'
           AND d.tier='log' AND d.kb_kind='' AND t.is_refusal=0 AND t.is_digest=0 AND t.ans_raw<>''
         ORDER BY d.date DESC,t.turn_id DESC LIMIT 512",
    )?;
    let mut rows = stmt.query([&ctx.project_root])?;
    let mut direct = Vec::new();
    let mut reports = Vec::new();
    let mut follow = Vec::new();
    let live = |rel: &str| {
        matches!(
            revalidate_hit_on_disk(
                vault,
                con,
                rel,
                &zones::canon(vault, rel),
                "session-excerpt",
                today,
                Some(ctx),
                false
            ),
            DiskCheck::Unchanged
        )
    };
    while let Some(row) = rows.next()? {
        let key: Key = (row.get(0)?, row.get(1)?);
        if blocked.contains(&key.0) {
            continue;
        }
        let ask: String = row.get(2)?;
        let answer: String = row.get(3)?;
        if crate::redact::is_automated_prompt(&row.get::<_, String>(5)?)
            || answer.starts_with("### 优化后的")
        {
            continue;
        }
        let ask = ask
            .rsplit("</fork-context>")
            .next()
            .unwrap_or_default()
            .trim();
        let head = answer.lines().next().unwrap_or_default();
        if history
            && CHECKED.is_match(head)
            && !crate::markdown::pending_evidence(head)
            && !crate::redact::contains_raw_secret(head)
        {
            reports.push((
                key,
                anchors(head).collect::<Vec<_>>(),
                row.get::<_, String>(4)?,
            ));
        }
        let a = ask
            .split("[Attached ")
            .next()
            .unwrap_or_default()
            .to_lowercase();
        let b = answer.to_lowercase();
        let mut weight = 0;
        let mut count = 0;
        for w in &words {
            if a.contains(*w) {
                weight += 2;
            } else if b.contains(*w) {
                weight += 1;
            } else {
                continue;
            }
            count += 1;
        }
        if !ctx.history.is_empty() && current.len() >= 2 {
            let overlap = current.iter().filter(|w| a.contains(*w)).count();
            let similarity = overlap as f32 / current.len() as f32;
            if overlap >= 2 && similarity >= 0.75 {
                follow.push((similarity, key, row.get::<_, String>(4)?));
            }
        }
        if count >= 2 && weight >= 4 {
            direct.push((weight, key, answer, row.get::<_, String>(4)?));
        }
    }
    let mut found = Matches::default();
    if !follow.is_empty() && follow.len() <= 32 {
        let mut near: Vec<_> = follow
            .into_iter()
            .filter(|(_, _, rel)| live(rel))
            .map(|(score, key, _)| (score, key))
            .collect();
        near.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.continuation = adjacent_followup(con, ctx, &near).map(|m| m.key);
    }
    direct.sort_by_key(|e| std::cmp::Reverse(e.0));
    direct.truncate(12);
    direct.retain(|e| live(&e.3));
    let Some(&(best, key, _, _)) = direct.first() else {
        return Ok(found);
    };
    if best >= 6 && best * 2 >= words.len() {
        found.subject = Some(key)
    }
    // Only corroborated names can link a report. Never send them back as a query.
    if history {
        let names: HashSet<_> = direct
            .iter()
            .take_while(|e| e.0 * 2 >= best)
            .flat_map(|e| anchors(&e.2))
            .collect();
        found.outcome = reports
            .into_iter()
            .filter(|(_, tags, _)| tags.iter().any(|a| names.contains(a)))
            .take(5)
            .find(|(_, _, rel)| live(rel))
            .map(|(k, _, _)| k);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_result_needs_an_affirmative_answer() {
        assert_eq!(
            Report::from_lead("**验收通过。** 后续保持观察。"),
            Report::Passed
        );
        assert_eq!(
            Report::from_lead("Tests failed on staging."),
            Report::Failed
        );
        assert_eq!(Report::from_lead("我先查看状态再验收。"), Report::Intent);
        assert_eq!(
            Report::from_lead("集成测试 **12/12 通过**。"),
            Report::Passed
        );
        assert_eq!(
            Report::from_answer("已完成 SwarmBot v1.2 详细开发设计初稿，覆盖全部 12 项需求。"),
            Report::Design
        );
        assert_eq!(
            Report::from_answer("方案整理好了。未修改产品代码，仅完成设计。"),
            Report::Design
        );
        assert_eq!(
            Report::from_answer("已按确认的方案修改渲染模板，测试通过。"),
            Report::Statement
        );
        assert_ne!(
            Report::from_answer("已按确认的方案修改渲染模板，测试通过。"),
            Report::Design
        );
        assert_eq!(
            Report::from_answer("进度已经到 48%，但每页仍标成排队中。我接着对一下状态字段和本机正在跑的服务日志。"),
            Report::Intent
        );
        assert_eq!(
            Report::from_answer("我先用 KRouter 核对之前的写作记录，再查看本地有哪些小说符合范围。"),
            Report::Intent
        );
        assert_eq!(
            Report::from_answer("方案整理好了。未修改产品代码，尚未验收通过。"),
            Report::Design
        );
        assert_eq!(
            Report::from_answer("已更新系统设计文档，并已按方案修改渲染模板，测试通过。"),
            Report::Statement
        );
        assert_eq!(
            Report::from_answer("进度到48%。\n- 我接着对一下日志。"),
            Report::Intent
        );
        for s in [
            "验收 2/3 通过。",
            "复测 0/0 通过。",
            "复测 ０/０ 通过。",
            "测试 5/5 通过。复测 2/3 通过。",
            "测试 5/5 通过。校验 2/3 通过。",
            "测试 5/5 通过。复测 0/3 通过。",
            "测试 2/2 通过后再操作",
            "本地测试 4/4 通过，更正结论。",
            "验收 3/3 通过。复测失败。",
        ] {
            assert_eq!(Report::from_lead(s), Report::Statement, "{s}");
        }
        for mixed in [
            "测试失败，随后复测通过。",
            "验收通过。更正，上条结论撤回。",
            "Tests passed. Retest failed.",
            "复测通过。但最终失败。",
            "验收通过。后续复测：失败。",
            "验收通过。**复测**: **失败**。",
        ] {
            assert_eq!(Report::from_lead(mixed), Report::Statement);
        }
        assert_eq!(
            Report::from_lead("测试通过。另一个对象上一轮失败。"),
            Report::Passed
        );
        for s in [
            "确认验收通过了吗？",
            "如果测试通过就继续",
            "未验证通过",
            "测试通过后再提交",
            "假设验收通过",
            "我会验证通过后再回复",
            "请保证测试通过",
        ] {
            assert_ne!(Report::from_lead(s), Report::Passed, "{s}");
        }
    }

    #[test]
    fn foreign_history_requires_a_distinguishable_request() {
        let ctx = RecallProjectCtx::from_arg("/work/client").unwrap();
        assert!(!outside_request(&ctx, "/work/client", "progress"));
        assert!(outside_request(&ctx, "/other/client", "client progress"));
        assert!(!outside_request(
            &ctx,
            "/other/client",
            "compare /other/client"
        ));
        assert!(outside_request(&ctx, "/work/editor", "progress"));
        assert!(!outside_request(&ctx, "/work/editor", "compare editor"));
        for text in [
            "在Editor项目里",
            "对比Editor和其他工具",
            "compare /work/editor/",
        ] {
            assert!(!outside_request(&ctx, "/work/editor", text));
        }
        assert!(outside_request(&ctx, "/work/editor", "使用Editor查一下"));
        assert!(outside_request(
            &ctx,
            "/work/editor",
            "在当前项目里使用Editor查一下"
        ));
        assert!(outside_request(
            &ctx,
            "/other/client",
            "/other/client/子项目"
        ));
        for query in [
            "compare /work/editor-next",
            "myeditor",
            "editorial",
            "/else/editor",
        ] {
            assert!(outside_request(&ctx, "/work/editor", query));
        }
        assert!(outside_request(&ctx, "/other/client", "/other/client-old"));
    }

    #[test]
    fn an_explicit_name_must_be_present_in_the_question() {
        let names = analyze_query("请问EditorV2已更新吗");
        assert!(anchors_present(&names, "升级editorv2了吗"));
        assert!(!anchors_present(&names, "升级EditorV20了吗"));
        assert!(!anchors_present(&names, "升级编辑器了吗"));
        assert!(!allow_fuzzy_prior("编辑器限制为 2 次"));
        assert!(!allow_fuzzy_prior("请检查EditorV2状态"));
        assert!(allow_fuzzy_prior("系统设置需要更改吗"));
    }

    #[test]
    fn a_semantic_neighbour_cannot_change_an_explicit_number() {
        assert!(same_numbers("设置重试次数", "最多重试 3 次"));
        assert!(same_numbers("重试 3 次", "最多重试3次"));
        assert!(!same_numbers("重试 3 次", "最多重试13次"));
        assert!(!same_numbers("从 2 改到 3", "从 3 改到 2"));
        assert!(!same_numbers("温度 -5", "温度 5"));
        assert!(!same_numbers("值 ≥ 20", "值 ≤ 20"));
        assert!(same_numbers("比例 >= 2.5%", "比例>=2.5 %"));
        assert!(!same_numbers("比例 2.5%", "比例 2.5"));
    }

    #[test]
    fn only_user_words_can_carry_a_subject() {
        assert_eq!(terms("用户：项目设置\n助手：部署成功"), terms("项目设置"));
        assert_eq!(
            terms("User: project settings\nAssistant: deploy\nUser: verify"),
            terms("project settings verify")
        );
        assert_eq!(
            terms("检查项目设置，使用 Lmemory 查一下"),
            terms("检查项目设置")
        );
    }

    #[test]
    fn follow_up_needs_a_shared_subject_or_an_ellipsis() {
        let previous = terms("项目设置");
        assert!(continues(&terms("测试通过"), &previous));
        assert!(!continues(&terms("另一个项目的文档"), &previous));
        assert!(!continues(&terms("项目 项目"), &previous));
    }
}
