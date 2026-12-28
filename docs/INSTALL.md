# Installing Lmemory

Install from the source checkout. Python 3.9+ with SQLite FTS5 is required. The first command below shows the plan, and the second connects the named MCP client.

```sh
git clone https://github.com/TinkCarlos/Lmemory.git
cd Lmemory
python3 scripts/bootstrap.py --dry-run --minimal --apps codex --no-open
python3 scripts/bootstrap.py --minimal --apps codex --no-open
```

On Windows run the same bootstrap with `python .\scripts\bootstrap.py` in PowerShell. The CLI-only path is in the [README](../README.md#quick-start). The options below also apply to the source installer.

The installer verifies a runnable Rust engine before creating the vault or registering MCP. A downloaded engine is stored in `~/.local/share/lmemory/bin`, separate from Python CLI launchers. The prebuilt targets are macOS and Linux (x64/arm64), and Windows x64. On a clean account, the installer downloads the matching tagged engine and verifies its SHA-256; Claude Desktop does this on the first launch if needed. If the matching asset is unavailable or fails verification, installation stops instead of wiring a broken Python fallback. An unreleased checkout can use `cargo build --release --locked` locally.

**Intel Macs** support full-text search and configured remote embeddings out of the box. For local embeddings or reranking, set `ORT_DYLIB_PATH` in the engine environment to the absolute path of a trusted x86_64 ONNX Runtime `libonnxruntime.dylib` (1.24 or newer). Apple Silicon needs no extra setup.

| | Default | `--minimal` |
|---|---|---|
| Lookup with the source page, "not in the memory" instead of a guess | yes | yes |
| Apps connected | every app on [the list below](../README.md#works-with) that it finds | only the ones you name with `--apps claude,codex,cursor,…` (none when you name none) |
| Claude Code plugin (session hooks) | installed when `claude` is found | no |
| Codex and Cursor session hooks | added when the app is found | no |
| Cursor rules (`~/.cursor/rules/`) | yes | only with `--apps cursor` |
| Records sessions | from now on: each turn as it ends, on this machine, redacted, no model call | no |
| Imports past sessions (the last 7 days) | no: one command at the end of the install does it, or `--all` up front | no |
| Nightly job, distilling with your model (the steps that send text out) | no: `--ask` asks, `--timer` turns the job on | no |
| Opens the new memory in Obsidian | only when you run it from a terminal (`--open` always, `--no-open` never); run by an agent, no | same |

`--minimal` only connects the requested lookup tools. It skips credential probes, capture hooks, and background jobs, even when capture is enabled in an earlier Lmemory install. When you explicitly select an existing vault, Lmemory can read its upstream folder map. A new Lmemory folder map takes precedence. When a default vault already exists, minimal mode preserves the recording destination and passes the selected folder directly to the named MCP clients.

`--all` does everything the install can do without a model, as the default used to: it also imports the last 7 days
of sessions and claude-mem's memory, if you have one.

Every file the default install creates or changes (`--dry-run` lists them for your machine first, changing nothing;
the install itself lists each settings file it changed, and keeps a copy of it first):

| Where | What |
|---|---|
| `~/Documents/Lmemory Vault/` (or your folder, `--vault`) | the memory: plain Markdown. An existing folder keeps every file; only missing ones are added |
| `~/.dsh-lmemory/<version>/`, `~/.dsh-lmemory/current` | the downloaded release (installing from a clone uses the clone) |
| `~/.agents/skills/lmemory/` | the router |
| `~/.config/lmemory/vault` | where the memory is, for hooks and the MCP server |
| `~/.claude.json` (`claude mcp add`), `~/.claude/settings.json` (plugin and its marketplace) | Claude Code |
| `~/.codex/config.toml` (`codex mcp add`), `~/.codex/hooks.json` | Codex |
| `~/.cursor/mcp.json`, `~/.cursor/hooks.json`, `~/.cursor/rules/` | Cursor |
| each other app's MCP settings file, [listed below](../README.md#works-with) | only for apps it finds; a copy of each changed file is kept as `*.lmemory-bak` |
| Claude Desktop's `claude_desktop_config.json` | only when the app is closed (with the extension instead: after you press Install the app checks it online for a few seconds with nothing on screen; press once and wait, a second press can remove it again); while it runs, nothing: you get `~/.config/lmemory/Lmemory.mcpb` to double-click, or quit the app and run the `--connect claude-desktop` command the install prints |
| `~/.cache/lmemory/`, `~/.local/state/lmemory/` | the search cache (rebuildable) and what the import has seen |

Tested for 2.0: macOS (the install, the upgrade, the uninstall, inside the apps); Linux in a clean `python:3.12-slim` container (install, upgrade from the pre-2.0 folder, lookup, refusal, `doctor`, uninstall; a container has no scheduler, and `--timer` there now says the job was **not** installed). **Windows was not tested for 2.0**: no Windows machine was reachable; the 2026-10-11 check is in [`docs/VERIFY.md`](VERIFY.md), and only the logic of the folder move is pinned by a test.

Nothing leaves the machine during the install except the download itself. When it is done:

```bash
./scripts/lmemory doctor     # OK, or what is missing and the command that fixes it
./scripts/lmemory search "what did we decide about X?"
```

(From a clone, `./scripts/lmemory`; with the Python package on your PATH, just `lmemory`.) The memory folder is plain
Markdown: open it in any editor, or in Obsidian if you like. Tools find it through `LMEMORY_VAULT`, else
`OBSIDIAN_VAULT` (the older name, still read; `LMEMORY_VAULT` wins when both are set), else the folder the install
recorded in `~/.config/lmemory/vault`.

### Without an API key

Lookup, answers with their source page, refusals, the local session import and noting what
reads like a correction all work, and a change of mind is handled three ways:

1. **The newer page first.** When two imported pages answer the question about as well and the newer one says it
   changed the subject (`switched … to`, `instead of`, `改成`, …), the newer page is listed first and the receipt
   says `recall_conflict: an earlier page says otherwise`. No model; it does not catch a change worded any other way.
2. **The agent, in the same turn.** When you correct it, it calls `lmemory_correct`: the old page is marked
   superseded and the next lookup gives the new answer. This needs the agent to make the call (the MCP instructions
   ask it to).
3. **The nightly job, on an agent you are logged in to.** With the nightly job on and no key, distilling and settling
   correction candidates borrow an AI coding CLI's subscription (`claude --print`, …; Codex only with
   `LMEMORY_ALLOW_CODEX=1`), at most 30 calls a day, each listed in the vault; `LMEMORY_HOST_CLI=0` turns it off.
   Run for real once, with Codex: it distilled the sessions and the old page was marked superseded.

With no key and no logged-in CLI, distilling (each page's "what was decided, what changed"), the rest of the nightly
upkeep and settling correction candidates do not run, so a change the first two miss can leave the older page first.
Checked with no key in a throwaway home (2026-11-10): PostgreSQL on Monday, SQLite on Wednesday, imported, never
distilled: SQLite's page first with the conflict line; after `lmemory_correct`, the old page superseded and the
correction first. The installer and `lmemory doctor` both say which state you are in.

Rather look first? Nothing below changes your machine until the last line:

```bash
git clone https://github.com/TinkCarlos/Lmemory.git && cd Lmemory
./scripts/first_run.sh                      # a receipt on a throwaway copy of the sample memory
python3 scripts/bootstrap.py --dry-run      # every file and app setting the install would change, changed nowhere
python3 scripts/bootstrap.py --minimal --apps claude --vault ~/notes   # lookup only, Claude Code only, your folder
```

**Uninstall:**

```bash
sh ~/.dsh-lmemory/current/scripts/uninstall.sh     # from a clone: sh scripts/uninstall.sh; --dry-run lists first
```

It stops and removes the nightly job, the router, the rules, Lmemory's MCP entries and hooks, the Claude Code plugin
(and its marketplace when it points at a folder on this machine) and the recorded path. It never touches your
memory folder or your keys file. `--purge` also removes the cache, the state and `~/.dsh-lmemory`.


### T3 Code

T3 Code delegates each thread to its selected provider:

- **Claude Code / Codex / Cursor providers** automatically inherit your host Lmemory MCP and hook setup; Lmemory's prompt capture and session importer automatically unwrap T3 Code's `<t3_code_instructions>` / `<user_request>` / `<runtime_info>` wrapper.
- **Antigravity provider** uses an isolated config directory under `~/.t3/userdata/providers/antigravity/<id>/config/`. Connect Lmemory's MCP server, hooks, and skill in one step (preserving other hooks/servers):

```bash
python3 extras/antigravity/install_t3.py --dry-run
python3 extras/antigravity/install_t3.py --vault "/absolute/path/to/your/vault"
```

See [`extras/antigravity/README.md`](../extras/antigravity/README.md) for options (`--uninstall`, `--t3-dir`, `--skip-hooks`).

### Hermes and OpenClaw

**Hermes** (Hermes Agent) takes Lmemory as a stdio MCP server. The installer does not write Hermes's settings; add it once:

```bash
hermes mcp add lmemory --command python3 --args ~/.agents/skills/lmemory/scripts/mcp_server.py
hermes mcp test lmemory      # connects and lists lmemory_ask, lmemory_status, lmemory_note, …
```

This writes an `mcp_servers.lmemory` entry in Hermes's `config.yaml` (`HERMES_HOME` points Hermes at another config
folder). The memory folder comes from `~/.config/lmemory/vault` as for every app, or add `--env LMEMORY_VAULT=<folder>`
before `--args`. Hermes gets the lookup tools only: Lmemory has no session hooks for it, so neither the per-message
layer nor the session-start index. Tried on Hermes Agent 0.18.2 (2026-11-10) in a separate `HERMES_HOME`: the server
connected and its five tools were listed; no question was asked there (no model was logged in to that config).

**OpenClaw** reads skills from `~/.agents/skills` (its "personal agent skills" folder, [OpenClaw docs:
Skills](https://docs.openclaw.ai/tools/skills)), which is where the installer puts Lmemory
(`~/.agents/skills/lmemory/`). Nothing else is needed: the agent reads `SKILL.md` there and asks the memory through
the skill's router script, `sh ~/.agents/skills/lmemory/scripts/route_knowledge.sh search "<question>"` (the
same receipt as `lmemory_ask`). Lmemory 1.2.x has run this way in real use;
2.x has not been run in OpenClaw yet. OpenClaw also takes MCP servers
([OpenClaw docs: MCP](https://docs.openclaw.ai/tools/mcp)); not tried by us:

```bash
openclaw mcp add lmemory --command python3 --arg ~/.agents/skills/lmemory/scripts/mcp_server.py
openclaw mcp probe lmemory
```

## Bring in your past sessions

History import, model use and scheduled maintenance have separate permissions. The npx installer imports selected sources locally by default. The Python installer starts recording from consent time. Use its `--import` or `--all` for seven days, or `--all-history` for all available local history. A default reinstall keeps the previous permissions.

The seven source IDs are `pi`, `codex`, `antigravity`, `claude-code`, `cursor`, `opencode` and `gemini-cli`. OpenCode uses a read-only SQLite connection. Gemini CLI reads project chat files in JSON or JSONL. Override their locations with `LMEMORY_OPENCODE_DB` or `LMEMORY_GEMINI_TMP`. These are history-only sources in npx. Legacy consent without an explicit source list excludes both.

Check that the engine help lists `--queue` and `--worker`. Preview the selection and inspect receipts without saving permissions, writing notes or calling a model.

```sh
lmemory import --dry-run --all --agents pi,codex,antigravity,claude-code,cursor,opencode,gemini-cli --consent --distill --queue
lmemory import --queue-status
```

When Codex compresses a queued transcript in place, the importer can use the adjacent `.jsonl.zst` if the original `.jsonl` is absent. Finding a file still requires the original authorization and revision checks before submission. Import reports count earlier replies awaiting publication under `prior_received`. These replies do not consume new request slots.

Preview existing notes with `lmemory import --review-history --dry-run`. Run `lmemory import --review-history` to review generated excerpts, evidence and project scope locally without calling a model. The vault's state directory holds originals in `review-originals/` and audit records in `rule-review/history/`. Unverified summaries keep their text with `needs_review` and leave active facts and digest retrieval. Confirmed misclassified automatic rules become `retired`.

For per-item diagnostics use `LMEMORY_PROGRESS=1 lmemory import --review-history --dry-run`. Each `[progress]` line on stderr identifies the original page by SHA-256 and the claim by line number. It includes the reason for review and, for a unique match, the starting line of the source message. Diagnostics omit message text. A literal fragment or multiple technical identifiers on one line can help locate evidence but never approve a claim. Exact statements still require consistent speaker, recorded time, turn, coverage, entity, scope and prior value.

To review previously covered turns with a model, add `--reprocess` to the full queue preview above and specify the authorized channels. Removing `--dry-run` saves ongoing permissions and creates a new queue. Review checkpoints are independent of ordinary coverage and preserve prior summaries and unresolved requests. Continue with `--resume` or `--worker`. Per-channel counts distinguish `running`, `complete` (new output), `empty` (no new output) and `covered` (processed elsewhere for an ordinary queue).

Explicitly selecting `--import distill` in npx or `--import-distill` in the Python installer authorizes model use on selected history and future conversations. Local import finishes first. The background worker prioritizes explicit corrections and standing instructions and rotates among sources. Each session splits at local midnight. Installers default to ten session days per batch. Zero removes the batch limit. Long days may require multiple model calls.

- `--cli auto` permits fallback and prefers the source CLI when allowed. A specific CLI or API selector such as `--cli pi` or `--cli api:OPENAI_API_KEY` restricts processing to that provider. Pass the variable name only.
- `channels` reports per-source counts. `sessions` counts session days, `pages` counts excerpt pages, and `empty` counts completed reviews without a retained item. `chars` estimates transcript characters only.
- `queued` means work remains. Enabled scheduled jobs and supported end hooks can resume the queue. On an authorized queue, `lmemory import --resume` processes one batch and `--worker` continues across batches. Both can send data to the model. A one-shot `import --distill` with outstanding work reports `limited`.
- Inspect `partial` results for failures, changed input and unresolved calls. Unresolved requests stay on hold. Only after verifying with the provider that a request never executed, use `lmemory import --confirm-unexecuted JOB REVISION` with the identifiers from the current status. This records the verification without sending data.
- `lmemory import --revoke` stops future capture and queued work. Existing notes and already submitted requests remain. Use `#nocapture` to exclude a conversation.

## From your own code

Python 3.9+, the same lookups, receipts and notes:

```bash
pipx install "git+https://github.com/TinkCarlos/Lmemory"      # or: uvx --from git+https://github.com/TinkCarlos/Lmemory lmemory ask "…"
lmemory ask "how do we ship a release?"
```

```python
import lmemory
a = lmemory.ask("how do we ship a release?")
print(a.page, a.how, a.refused)          # the page it came from, the one-line answer, True when the memory does not know
lmemory.note("Releases are tagged from main only.", kind="decision")
```

JavaScript / TypeScript (Node 18+), local or a team server ([`sdk/js`](../sdk/js); not on npm yet):

```js
import { Lmemory } from "./sdk/js/index.js";
const a = await Lmemory.local().ask("how do we ship a release?");   // or Lmemory.remote(url, { token })
console.log(a.page, a.how, a.refused);
```
