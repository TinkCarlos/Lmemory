# Host daily evolution (the writer)

This is the **product**, not a side plugin. It is the writer socket of **Lmemory** (same tree as `extras/dsh`). Self-evolution: seal yesterday’s log, distill, **write `provisional` the same day when the five gates pass**.

`install.sh` installs the timer (`LMEMORY_NO_TIMER=1` skips it); the one-line install asks the host first (`lamp: running` once installed). **API key first:** lock that provider's flagship model, then distill and promote. **No key:** the user's Claudian-class CLI subscription does the same work. `lamp: unused` = you turned the timer off.

The job auto-detects the CLI each run. Keys come from the vault page, `~/.dsh-lmemory-keys.env` (what `install.sh` writes), or the job environment — the vault page wins. Do not commit a live key.

| File | Role |
|---|---|
| `check.sh` | Proves writer files exist and reads `lamp:`. Default `running`. Does not fire the job. |
| `run.sh` | OS job entry. `--dry-run` dispatches only the native daily preview (directly or via `run.py`). It gives local estimates without writes, key migration, or model probes. |
| `run.py` | Same as `run.sh` for Windows (no `/bin/sh`). `scripts/install_windows_task.ps1` registers it as a daily task. |
| `resolve.py` | The one probe engine: collects keys (process env, `~/.dsh-lmemory-keys.env`, vault page — page wins), detects a logged-in CLI, otherwise runs the bundled API writer. Never prints secrets. |
| `api_writer.py` | Distill with only an `*_API_KEY`. No grok / Codex / claude required. |
| `wire_keys.py` | Installer front end over `resolve.py`: detect a logged-in CLI (`--detect`), probe keys, keep the live ones in `~/.dsh-lmemory-keys.env`. Never copies `auth.json`, never writes the vault. |
| `patch_health.py` | Updates health fields (`present` / `missing` / `dead` / `unknown`). Never the secret. |
| `PROMPT.md` | Shared seal and distillation contract. Each writer supplies its own runtime context. |
| `launchd.example.plist` | macOS example. `OBSIDIAN_VAULT`, `LMEMORY_ROUTER`, `HOME`, `PATH` (includes `~/.grok/bin`). No key slot. |
| `cron.example` | cron example. Same. `install.sh` writes one marked crontab line on Linux without systemd. |
| `systemd/` | systemd user service + timer that `install.sh` installs on Linux. |

`dsh plugin add` is a mount, not this writer. It does not replace the timer.

## Prove it on the template

```bash
export OBSIDIAN_VAULT=/path/to/Lmemory/template
./extras/host-daily-evolution/check.sh
```

`./scripts/first_run.sh` runs that check. Pass means the writer files exist, the key page ships placeholders only, and the lamp is `running` (default) or `unused` (you turned it off). CI does not fire the daily job.

## Contract

1. Set `OBSIDIAN_VAULT` to your vault root (copy `template/` there first).
2. **API key first.** Keys live in `~/.dsh-lmemory-keys.env`; a key pasted on `90 系统文件/自动化/自进化钥匙.md` moves there on the next run. The writer locks the flagship model. **No key:** already-logged-in Claudian-class CLI (`grok` / official Codex / `claude` / …). Distill and two-step promotion both run. Do not use a PATH-level `agent`.
3. Once installed, the timer runs nightly (the one-line install asks before installing it). Cloud chat automations are not this writer.
4. Write L1 logs and L2 distillation. When the five gates pass, write `provisional` the same day (no ask). Do not auto-promote to `active`.
5. Do not edit the alias table (`90 系统文件/canonical_sources.psv`). The API writer refuses that path; the host ticks rows in `别名候选.md`.
6. Fix the target date at the start of the run and verify the seal for that date on disk. A pending note, an empty body, a different day's file, or a successful writer exit alone cannot satisfy the seal. On failure or deferral leave a pending note and preserve any existing one.
7. Uninstalling a Cursor / Codex / Claude Code / DSH mount does not stop this job. `scripts/uninstall.sh` removes the schedule (launchd / systemd / crontab line); on Windows `install_windows_task.ps1 -Uninstall`.

Paste a live `*_API_KEY` on the vault page, **or** log in a coding CLI. Either lane distills **and** promotes. API lane auto-locks the flagship. Subscription lane is the Claudian channel (spawn the logged-in harness).

### Run outcomes

The health page records `daily_seal_status` (`sealed`, `failed`, or `deferred`), `daily_seal_target`, and `daily_seal_at`. Upkeep reports its current run in `nightly` and `nightly_at` and updates `nightly_last_ok_at` after a complete maintenance run succeeds. `status` exposes both phases without changing the MCP tool arguments. The existing `daily_seal` field still carries the latest known seal date.

The upkeep report distinguishes a CLI budget deferral, a step skipped for lack of a model, and a model or local failure. An incomplete budget or model-availability run reports `nightly: skipped`. A partial failure reports `degraded` and an outright failure reports `failed`. Both failure outcomes make the timer return nonzero. With no model or no CLI budget, a pending seal is reported as deferred. The timer still runs upkeep after a failed seal and preserves the seal exit code when both phases fail.

The scheduler owns the generated daily health and nightly reports. It serializes health updates across its stages and the installer. The API writer can read the reports and rejects replacement of either file, including paths mapped to another vault layout.

**2026-11-26, CLI seal repair.** After the scheduler verifies the CLI login, the writer receives the selected CLI and fixed target date. It uses the CLI invocation's model settings and the vault's dated evidence. The separate API writer handles provider and model selection for direct API requests.
