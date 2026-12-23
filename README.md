# Lmemory

<!-- mcp-name: io.github.tinkcarlos/lmemory -->

**Make a decision in Codex. Pick it up in Antigravity, with the original conversation to back it up.**

Lmemory gives coding agents a shared, local folder of Markdown notes. With capture enabled, it saves completed conversations. When you start a new task, your agent can look up project decisions, corrections you've made, and procedures that worked. You can open the source, see what changed, and edit it in any text editor or Obsidian.

[简体中文](README.zh.md) · [Quick start](#quick-start) · [How it works](#how-it-works) · [Architecture](#architecture) · [Troubleshooting](#troubleshooting) · [npm](https://www.npmjs.com/package/dsh-lmemory) · [Releases](https://github.com/TinkCarlos/Lmemory/releases)

![Lmemory with a highlighted line of evidence in an archive](https://raw.githubusercontent.com/TinkCarlos/Lmemory/6b3ca759ffeed54de661b0b4d7a7d421cd3e098c/docs/img/lmemory-hero.webp)

## One decision, two sessions

In the bundled demo, a team originally shipped on Friday afternoons. Two days later they moved the release to Tuesday morning and marked the Friday note as superseded.

> **You**<br>
> Do we still ship releases on Friday?
>
> **A grounded answer**<br>
> We ship on Tuesday mornings now. The team moved the release because QA runs through Monday.
>
> **Source**<br>
> `02 Methods/Release day, changed.md`, November 4, 2026.

On the English demo vault in 2.5.4, `lmemory_ask` marks this query `related` and ranks the updated note first. The agent should read the cited passage before giving a reason for the change. The earlier note is still there if you want to check the history.

## Quick start

### Try the demo

With [uv](https://docs.astral.sh/uv/) and Git installed, run the following command. The first run downloads the software. The demo uses a temporary vault and leaves your client settings and chat history alone.

```sh
uvx --from git+https://github.com/TinkCarlos/Lmemory@v2.5.4 lmemory demo --lang en
```

Look at the first two results. Even the question about Friday should bring back the Tuesday decision. The demo removes its temporary vault when it finishes.

### Connect your tools

Use Node.js with npm, preferably Node.js 22. Have Python 3 available for client configuration. Start the interactive installer and select your clients.

```sh
npx dsh-lmemory@latest
```

**For a first install, choose “Skip history”** to start with new conversations. To set up just Codex and Antigravity, preview the changes with the first command and apply them with the second.

```sh
npx dsh-lmemory@latest --apps codex,antigravity --import none --lang en --dry-run
npx dsh-lmemory@latest --apps codex,antigravity --import none --lang en
```

| Installer option | Past conversations | Future conversations |
| --- | --- | --- |
| `--import none` | Skip | Start local capture on first install. Keep existing permissions on reinstall. |
| `--import all` | Import selected histories locally | Capture locally with model processing off. |
| `--import distill` | Import and queue batches for review | Authorize sending eligible content to the configured model. Usage may incur charges. |
| `--no-import` | Skip | Leave capture permissions unchanged. Grant none on a fresh install. |

These options control import and consent. Automatic capture also depends on [client support](#works-with).

The installer reuses a registered vault. On a fresh setup it normally creates one under the first connected client's directory, `~/.codex/lmemory` in this example. To use an existing Markdown or Obsidian folder, pass its path with `--vault`. The installer prints the chosen path and records it in `~/.config/lmemory/vault` by default.

### Verify a handoff

1. Restart the clients. In Codex, open `/hooks` and review the Lmemory commands before trusting them. Check `Stop` and `SessionEnd` in particular.
2. Finish a real task in Codex, such as deciding when to ship and why. Wait for the reply to finish.
3. Open **the same project directory** in another connected client or a fresh Codex session. Ask a question that leaves the answer out.

> Use Lmemory to find our current release schedule and the reason for it. Cite the file and the passage that supports the answer. Tell me if you can only find the old schedule.

Look for a citation from the conversation you just finished. If the MCP server is connected but the conversation is missing, [check capture separately](#troubleshooting).

Building your own agent? Call `lmemory_ask` with the user’s question in `query` and the absolute project root in `project`. Use `route="search"` for history and `route="correction"` for rules that apply to this project.

## How it works

| When | What Lmemory does | What you get |
| --- | --- | --- |
| A session starts or you submit a prompt | Supported client hooks can supply relevant project rules. The agent can also query Lmemory over MCP. | A reminder about a migration check you required last time, even if you only asked to prepare a release. |
| A turn finishes | A hook or plugin notifies the local queue. A worker reads completed turns and updates Markdown excerpts and the search index by session and date. | Searchable evidence before any model review finishes. |
| New material merits review | With separate authorization, a model proposes facts, decisions, and reusable steps. Lmemory checks them against the original turns and speakers. | A summary grounded in the conversation. A temporary plan instruction can stay out of long-term memory. |
| You correct the agent | The agent can record the new rule and its scope, and mark an older rule as superseded. | The current constraint comes back on similar tasks. The previous record stays available for review. |

### Make the next session more useful

In a client with write access, ask the agent for the outcome you want. The first three examples request a write.

| Goal | What to say | MCP tool |
| --- | --- | --- |
| Save a decision | “Add the release schedule we just agreed on and the reason to today's notes.” | `lmemory_note` |
| Prevent a repeat mistake | “For this project, always check the migration plan before a release. Save that as a project rule.” | `lmemory_correct` |
| Reuse a procedure | “Save the rollback steps we ran, what went wrong, and how we verified recovery.” | `lmemory_reflect` |
| Verify a claim | “Find the current release rules for this project, quote the source, and flag any gaps.” | `lmemory_ask` |

`lmemory_reflect` requires a writable local MCP connection and verifiable session evidence. A proposed procedure can remain a candidate until the evidence is checked. Later outcomes can inform updates to the procedure. See [how skills are reviewed](docs/SKILL_REFLECTION.md).

## Architecture

```mermaid
flowchart TB
    A["Codex · Antigravity · Other clients"] -->|Hook or plugin event| B["Local queue"]
    B -->|Read completed turns| C["Rust engine · Capture and validation"]
    C -->|Save excerpts first| D["Shared Markdown vault"]
    C -.->|Separate consent| E["Model review"]
    E -->|Candidates| V["Verify turns and speakers"]
    V -->|Supported items only| D
    D -->|Update index| F["SQLite FTS5"]
    A -->|MCP request| G["Rust engine · Retrieval and ranking"]
    F --> G
    G -->|Passages, sources and evidence status| A
```

- **Clients** use the [Model Context Protocol (MCP) server](src/mcp.rs) to call tools. [Hooks](src/capture.rs) and plugins notify the [local queue](src/import/live.rs) when to capture a turn. A client with only MCP configured can still query the vault.
- **Storage** keeps project notes, excerpts, procedures, and rules in Markdown. You can rebuild the [SQLite search index](src/index.rs) from those notes. The local state directory, normally `~/.local/state/lmemory`, stores queues, permissions, and processing receipts separately.
- **Retrieval** [ranks sources](src/recall.rs) by terms, project scope, dates, and whether the record is still in effect. Optional vector search and reranking supplement keyword search. The agent receives passages and source locations and can open more of a note when needed.
- **Process sharing** depends on the client setup. By default, each client can start a separate MCP process over standard input and output. The processes share a vault. On macOS an optional [shared MCP service](docs/AUTO_CAPTURE.md#safe-restart-of-the-macos-shared-service) also lets clients reuse one worker.

[Architecture guide](docs/ARCHITECTURE.md) · [Capture and receipts](docs/AUTO_CAPTURE.md) · [Retrieval contract](PROTOCOL.md) · [Rust source](src/)

## Works with

| Client | npm installer | Automatic capture |
| --- | --- | --- |
| Codex, Antigravity, Cursor | MCP and client hooks | Uses supported events after authorization. |
| Pi, Claude Code | MCP and, for Pi, a skill | See [client-specific setup](docs/INSTALL.md). |
| OpenCode 2.x | History import | [Enable the local plugin separately](docs/AUTO_CAPTURE.md#live-capture-in-the-rust-engine), then restart the OpenCode server. |
| Gemini CLI | History import | This option installs no live hooks. |
| Claude Desktop and other MCP clients | [Desktop extension](https://github.com/TinkCarlos/Lmemory/releases/latest/download/Lmemory.mcpb) or manual configuration | Depends on the client and integration. |

<details>
<summary>Capture new OpenCode 2.x sessions in an existing vault</summary>

If you installed via npm and already authorized local capture, run this from the root of the matching source checkout. These are the default paths on macOS and Linux.

```sh
python3 scripts/enable_opencode_live.py \
  --vault "$(cat "$HOME/.config/lmemory/vault")" \
  --engine "$HOME/.local/share/lmemory/bin/lmemory"
```

When adding OpenCode as a new source, the plugin captures new conversations locally from the opt-in time. Existing permissions stay in effect. Restart the OpenCode server to load the plugin. It leaves MCP settings untouched, so point OpenCode's MCP connection at the same vault for lookups.

</details>

<details>
<summary>Configure an MCP client manually, using Codex as an example</summary>

Check for an existing entry if you used the installer. For a manual connection, add this to Codex's `config.toml` and replace both paths with absolute paths on your machine.

```toml
[mcp_servers.lmemory]
command = "/absolute/path/to/lmemory"
args = ["--vault", "/absolute/path/to/notes", "mcp"]
```

Use `lmemory_status` in the client to check which vault it sees. This registers the MCP server only. Check the capture hooks, client trust, and consent separately.

</details>

You can also download the [macOS and Linux installer](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.sh) or [Windows installer](https://github.com/TinkCarlos/Lmemory/releases/latest/download/bootstrap.ps1). Prebuilt engines cover macOS and Linux on x64 and ARM64, plus Windows x64.

## CLI reference

After an npm install, run these commands from your project root on macOS or Linux. If `lmemory` is on your PATH, you can use it directly. On Windows the executable is `$HOME\.local\share\lmemory\bin\lmemory.exe`.

```sh
LM="$HOME/.local/share/lmemory/bin/lmemory"
"$LM" doctor --json
"$LM" ask "What is our current release schedule?" --project "$PWD"
"$LM" why "What is our current release schedule?" --project "$PWD"
"$LM" capture status
"$LM" import --queue-status
```

`ask` returns evidence. `why` explains the ranking. Preview a local review of previously imported excerpts with `"$LM" import --review-history --dry-run`.

<details>
<summary>Enable proactive context for one project</summary>

Use the shell where you set `LM` above. Run these commands from the project root with local capture authorized, a working index, query logging allowed, and strict mode off. Use suggestions as leads and check the original source.

```sh
"$LM" assist enable --project "$PWD"
"$LM" assist refresh --project "$PWD"
"$LM" assist status --project "$PWD"
```

To turn suggestions off for this project, run `"$LM" assist disable --project "$PWD"`. Capture consent is a separate setting.

</details>

<details>
<summary>Install the CLI from source</summary>

Use Python 3.9 or newer. These commands are for macOS and Linux.

```sh
git clone https://github.com/TinkCarlos/Lmemory.git
cd Lmemory
python3 -m venv .venv
. .venv/bin/activate
python -m pip install .
lmemory demo --lang en
```

If no native engine is available, the launcher downloads and verifies the matching release on first use. For an unreleased checkout, build the engine with `cargo build --release --locked` first.

</details>

## Troubleshooting

| Symptom | Where to look | What to check |
| --- | --- | --- |
| The agent can search but misses the latest chat | `doctor --json` and `capture status` | Verify the vault, hook trust, capture consent, and `last_capture`. This field can be empty before the first capture. |
| An old decision comes back | `why` and the source note | Check the project path, dates, and whether the earlier record is marked `superseded`. |
| A conversation is searchable but has no new summary | `import --queue-status` and the excerpt | Local capture can run on its own. With model review enabled, `empty` means no new items. `digest_turns` shows coverage. |
| A model job remains `received` | The `unpublished` list and directory permissions | The model responded. Check disk space and write access before assuming the result was saved. |
| A model job is `unknown` | The original call log and job receipt | The outcome is uncertain. Verify it before any retry to avoid sending the same content twice. |

Scheduled nightly processing runs separately. If `doctor` reports a missing `nightly_job`, check `host_hooks`, `last_capture`, and the actual excerpt to determine whether live capture works.

**Search has its own evidence states.** `direct` indicates direct support. For `related`, check whether a passage actually answers the question. `none` means there is insufficient evidence.

## What stays local

<a name="what-it-does-not-do"></a>

- The vault contains plain text. Consider access permissions, backups, and folder sync. To exclude a conversation from capture, put `#nocapture` or `#不记` in the first message.
- Local full-text retrieval needs no API key. Your agent sees the passages it receives, which may enter a cloud model's context if you use a hosted agent.
- Model review can use a signed-in CLI or a configured API. It may send content to an external service and consume quota. Check the permission scope before enabling it. Lmemory changes the records an agent can consult. Model weights stay unchanged.

[Security](SECURITY.md) · [Model providers](docs/HOST-LANE.md) · [History import and review](docs/INSTALL.md#bring-in-your-past-sessions)

## Retrieval benchmarks

<a name="measured-not-claimed"></a>
<a name="check-it-yourself"></a>
<a name="warm-recall-and-context-tokens"></a>

On 24 public synthetic questions about 12 fictional runbooks, the expected source ranked first **24/24** times. In three warm runs of 120 stdio MCP queries each on the test Mac, median lookup time ranged from **2.56 to 2.96 ms** and P95 from **3.24 to 4.06 ms**.

The same source notes and paths used 72,864 tokens in full. The MCP receipts used 14,644 tokens, a **79.9% smaller evidence payload**. The [measurement script](bench/scale/context_budget.py) uses `o200k_base` and normalizes temporary paths. It excludes instructions, tool schemas, generated answers, and subsequent reads. [More benchmarks](docs/BENCHMARK.md)

```sh
uv run --no-project --with tiktoken==0.14.0 python bench/scale/context_budget.py
```

## Documentation

[Installation](docs/INSTALL.md) · [Implementation](docs/DETAILS.md) · [Clients and use cases](docs/OVERVIEW.md) · [Frameworks](docs/FRAMEWORKS.md) · [Team setup](docs/TEAM.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md)

Lmemory is maintained by [Tink](https://github.com/TinkCarlos) and adapted from [KRouter](https://github.com/398894496-arch/KRouter). The original copyright notice and [MIT license](LICENSE) are preserved.
