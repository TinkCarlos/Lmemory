---
name: lmemory
description: Look up prior user decisions, rules, corrections, and project history in the Markdown vault, or save lasting rules.
---

# Lmemory

Call `lmemory_ask` before substantive work (skip if `ZEROGROK_CHILD_RUN=1` unprompted, or if a hook already injected rules).

- **Query**: `route: "correction"` (+ abs `project` root) = concrete subject + constraint keywords, no filler (`案例库 下拉列表 AppSelect`); `route: "search"` = 1 short sentence (subject + action + evidence). Keep IDs verbatim. When memory misses or looks inaccurate/incomplete, call `route="raw"` / `--route raw` to search raw local agent transcripts (never overriding active rules).
- **Cite & read**: answer from `how` + matching lines with source path. For `lmemory://vault/...`, use MCP `read_resource` (`?view=lines|outline|section`). For line ranges over 200, replace the query after `?` with `next_cursor` and read again while `has_more` is true. `status=superseded` is stale; `05 时间日志/会话摘录/` = clues, not rules. Report `recall: none` plainly; relay `host_action:`.
- **Save rules** (`lmemory_correct`, not `lmemory_learn` alone): `scope: "project"` (`project`, `new`, `when`, optional portable `lesson`) vs `scope: "global"` (cross-project only; omit `project`/`lesson`; host sync requires `LMEMORY_AUTO_SKILL_SYNC=1`, default off). Pass `old` only on explicit replacement; confirm `readback: verified`.
- **Setup**: on user approval, run `lmemory install --apps claude` in terminal (no secrets in chat/vault).
