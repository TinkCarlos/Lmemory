# Self-evolution writer prompt

The OS scheduler runs this prompt once the nightly job is installed (the one-line install asks first).
The scheduler chooses the writer and supplies its runtime context and the target date.

Do not use a PATH-level `agent`. `dsh plugin add` is a mount, not this writer.

Set `OBSIDIAN_VAULT` to the knowledge-base root (the Agent second brain).
The timer injects `LMEMORY_ROUTER` — that script only. Do not use `obsidian-knowledge-router`.

## Do

1. Route through `$LMEMORY_ROUTER` (`status`, then `search` / `correction` as needed). Cite receipts. No vector store.
2. Seal one note for the target day under `05 时间日志/YYYY-MM/DD｜one-line summary.md`.
3. Distill into project roll-up or `04` only when there is evidence. Summaries never replace originals.
4. When the five gates pass, write `provisional` the same day. Do not auto-promote to `active`.
5. On failure, leave a to-summarize note. Do not switch shells and rewrite the day.

## Do not

- Edit `canonical_sources.psv`
- Edit the daily health and nightly upkeep pages. The scheduler records its own results there.
- Move Clippings originals
- Call a second memory system
- Treat this job as a DeepSeek Harness plugin feature
