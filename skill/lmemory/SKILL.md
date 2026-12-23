---
name: lmemory
description: Route knowledge-dependent tasks to the smallest current evidence set in the Lmemory Obsidian vault (in-process, no embeddings).
---

# Lmemory Obsidian

Set `OBSIDIAN_VAULT`. Run in-process via `$HOME/.agents/skills/lmemory/scripts/route_knowledge.sh` (Windows: `python3 route_knowledge.py`). No retrieval agent or vector DB.

1. **Status & route**: run `status` first (relay any `host_action:` line; never print secrets), then pick one route (`status|preference|correction|memory|project|search`).
2. **Query shape**: `correction`/project rules = concrete subject + constraint keywords (no filler); `search` = one short sentence (subject + action + evidence); exact IDs verbatim. Query project rules and cross-project precedents separately.
3. **Evaluate receipt**:
   - `canonical_match: true` → cite `canonical_source`. `host_prompt:` → ask user and stop.
   - `memory: direct` → answer from page & cite. `memory: related` → answer only if a quoted sentence answers outright, else say memory lacks it. `memory: none` / `recall: none` → say so plainly (never guess).
   - `knowledge_base:` → cite as external source (not user decision). `05 时间日志/会话摘录/` = clues, not rules. `status=superseded` = out of force.
   - Call MCP `read_resource` on `lmemory://vault/...` (`?view=lines|outline|section`). For line ranges over 200, replace the query after `?` with `next_cursor` and read again while `has_more` is true. Retry at most 1 `suggestions:` alias.
4. **Save lasting rules** (`lmemory_correct`, not `lmemory_learn` alone): `scope: "project"` (`project`, `new`, `when`, optional portable `lesson`) vs `scope: "global"` (cross-project only, omit `project`/`lesson`; host auto-sync defaults off unless `LMEMORY_AUTO_SKILL_SYNC=1`). Pass `old` only on explicit replacement; verify `readback: verified`.
5. **L3, secrets & aliases**: on starting work run `python3 $HOME/.agents/skills/lmemory/scripts/ask_product.py ask --query "<text>"` (max 1 `trigger.ask`; `record` then `promote` only on success). Never quote secret pages (`<redacted>`; keys live in `~/.dsh-lmemory-keys.env`). Aliases: `propose_aliases.py` (`--apply` only after user ticks rows). Script is read-only; semantic writes require explicit assignment.
