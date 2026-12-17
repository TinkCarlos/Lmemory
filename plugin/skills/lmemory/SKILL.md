---
name: lmemory
description: Look up what this user already decided, corrected or did before, in their own Markdown vault, before answering from memory. Use when a question depends on the user's past decisions, rules, preferences, corrections, project history or earlier sessions ("how did we decide…", "what did we change…", "last week we…"). Also sets Lmemory up when it is not installed yet.
---

# Lmemory

The user's vault holds their decisions, rules, corrections and excerpts of past agent sessions. Call `lmemory_ask` before
substantive work on every real user request (skip only when `ZEROGROK_CHILD_RUN=1` and not explicitly requested) rather
than answering from your own memory.

## Lasting instructions (project vs global)

For each project request, pass the absolute project root as `project` to `lmemory_ask`. Keep the user's short command intact. Read applicable active rules before using old examples. If the user refers to a missed decision, verify the original turn rather than treating search silence as absence.

Treat corrections and words such as 不对、改进、优化、记住、必须、要求 as signals, not automatic permission. Use the whole turn to distinguish a lasting requirement from a question, example, quotation or one-off request. When a writable vault is available and the user sets a lasting rule, call **lmemory_correct** immediately, not `lmemory_learn` alone:

- **Project rule**: `scope: "project"`, `project`: absolute root, `new`: the confirmed rule, `when`: a likely short request (first), optionally followed by equivalent requests separated by `|`. Optionally include `lesson`: independently generalized portable advice without private details, names, IDs, paths, access grants or invented results (reusable condition first).
- **Cross-project / global rule**: `scope: "global"`, `new`: the confirmed general rule, `when`: a likely short request/trigger (`|`-separated aliases optional); omit `project` and `lesson`. Global rules sync automatically to hosts (`lmemory-auto-global-guardrails`). Do not promote a project-specific rule (with repo names, local paths, or private details) to `global`.
- Pass `old` only when explicitly replacing an existing rule. Check `readback: verified` (and `experience:` when `lesson` was requested, plus any `host_sync:` notice). If a secondary step failed, report that without resubmitting a saved correction. Never claim future recall on a failed check. Without permission or safe generalization, report the limitation. A standalone lesson is advice only; it cannot replace a rule.

## Ask

Call `lmemory_ask` with one question per lookup (`route: "correction"` for past corrections). Query current-project
requirements and cross-project precedents separately, and tailor the query shape to the route:

- **Cross-project precedent / complex workflow** (`route: "search"`): write one short sentence naming the subject,
  action, and evidence to verify.
- **Past corrections (`route: "correction"`) & current-project rules**: keep only concrete subject + rule/change
  keywords (project/module/component/config names). Do NOT pad with generic filler like "之前纠正过哪些要求",
  "有哪些规范", or "当前项目" (which dilutes lexical matching or matches template stubs). Example:
  `案例库 原生下拉列表 AppSelect Logo` rather than `案例库前端页面下拉列表之前纠正过哪些要求？`.
- **Exact identifiers**: preserve verbatim; use the identifier alone for a simple lookup.

Then:

- Answer from the `how` line and the matching lines, and say which page it came from (the path in the receipt).
- If the receipt or memory hint does not close the question and gives `read: lmemory://vault/...` (or `read_resource("lmemory://vault/...")`), fetch that bounded range via MCP `resources/read` (`read_resource`, query forms: `?view=lines&start_line=A&end_line=B`, `?view=outline`, `?view=section&section_id=ID&expected_sha256=SHA`) directly instead of listing directories or reading the whole file.
- A page with `status=superseded` is out of force; prefer the page that replaced it.
- `recall: none` means the vault does not know. Say so plainly; do not guess and do not present your own memory as
  the vault's.
- A receipt line `host_action:` is for the user: tell them that line.
- Pages under `05 时间日志/会话摘录/` are excerpts of past sessions: clues, not rules. Say "in the session on <date>"
  rather than "the rule is".

## Not set up yet

If the tool says no vault is configured, offer to set it up, and on a yes run:

```bash
python3 "${CLAUDE_PLUGIN_ROOT}/scripts/bootstrap.py"
```

It makes a vault (or uses `--vault PATH`), installs the router and records the vault path. It asks before
installing the nightly job and before importing past sessions; run it in a terminal the user can answer in, or pass
`--no-timer` / `--no-import` when they decline. Never paste keys into chat or into the vault.
