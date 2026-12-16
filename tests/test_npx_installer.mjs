import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  PKG_ROOT,
  createProgressReporter,
  detectHosts,
  ensureVaultLink,
  formatElapsed,
  hostVaultPath,
  inferKeyPair,
  mergeKeysEnv,
  parseArgs,
  resolveVaultPlan,
  runCommandStreaming,
} from "../bin/lmemory-install.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.resolve(HERE, "..", "bin", "lmemory-install.mjs");
const RUST_BIN = path.resolve(HERE, "..", "target", "release", process.platform === "win32" ? "lmemory.exe" : "lmemory");

function mkRealTemp(prefix) {
  return fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
}

function isolatedEnv(home, extra = {}) {
  const clean = { ...process.env };
  for (const k of [
    "XDG_CONFIG_HOME",
    "LMEMORY_VAULT",
    "OBSIDIAN_VAULT",
    "LMEMORY_VAULT_FILE",
    "LMEMORY_STATE_DIR",
    "LMEMORY_CACHE_DIR",
    "LMEMORY_KEYS_ENV",
    "LMEMORY_SKILL_HOME",
    "LMEMORY_CURSOR_RULE",
    "LMEMORY_ASK_RULE",
    "LMEMORY_RUST_BIN",
    "LMEMORY_CLAUDE_PROJECTS",
    "LMEMORY_CODEX_SESSIONS",
    "LMEMORY_CURSOR_PROJECTS",
    "LMEMORY_ANTIGRAVITY_BRAIN",
    "LMEMORY_PI_SESSIONS",
    "CODEX_HOME",
    "PI_CODING_AGENT_DIR",
    "T3_DATA_DIR",
    "DEEPSEEK_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
  ]) {
    delete clean[k];
  }
  return {
    ...clean,
    HOME: home,
    USERPROFILE: home,
    XDG_CONFIG_HOME: path.join(home, ".config"),
    LMEMORY_CACHE_DIR: path.join(home, ".cache", "lmemory"),
    LMEMORY_STATE_DIR: path.join(home, ".local", "state", "lmemory"),
    LMEMORY_NO_QUERY_LOG: "1",
    LMEMORY_NO_CAPTURE: "1",
    LC_ALL: "zh_CN.UTF-8",
    ...extra,
  };
}

function seedHostDirs(home) {
  const piDir = path.join(home, ".pi", "agent");
  const codexDir = path.join(home, ".codex");
  const agyDir = path.join(home, ".gemini", "config");
  const cursorDir = path.join(home, ".cursor");
  const claudeDir = path.join(home, ".claude");
  for (const d of [piDir, codexDir, agyDir, cursorDir, claudeDir]) {
    fs.mkdirSync(d, { recursive: true });
  }
  fs.writeFileSync(
    path.join(piDir, "mcp.json"),
    JSON.stringify({ mcpServers: { other: { command: "echo" } } }, null, 2)
  );
  fs.writeFileSync(
    path.join(codexDir, "config.toml"),
    'model = "gpt-5"\n\n[mcp_servers.other]\ncommand = "echo"\n'
  );
  fs.writeFileSync(
    path.join(agyDir, "mcp_config.json"),
    JSON.stringify({ mcpServers: { codegraph: { command: "codegraph" } } }, null, 2)
  );
  fs.writeFileSync(
    path.join(home, ".claude.json"),
    JSON.stringify({ mcpServers: { other: { command: "echo" } } }, null, 2)
  );
  fs.writeFileSync(
    path.join(cursorDir, "mcp.json"),
    JSON.stringify({ mcpServers: { other: { command: "echo" } } }, null, 2)
  );

  // Seed one real Pi v3 session so import --all --agents pi finds & imports it
  const piSessDir = path.join(piDir, "sessions", "--work-demo--");
  fs.mkdirSync(piSessDir, { recursive: true });
  const rows = [
    { type: "session", version: 3, id: "019fd764-d007-7f55-ab9f-a7c6a21febb8", timestamp: "2026-08-06T14:05:36.135Z", cwd: "/work/demo" },
    { type: "message", id: "u1", parentId: null, timestamp: "2026-08-06T14:06:00.000Z", message: { role: "user", content: [{ type: "text", text: "部署端口选哪个" }] } },
    { type: "message", id: "a1", parentId: "u1", timestamp: "2026-08-06T14:06:05.000Z", message: { role: "assistant", stopReason: "stop", content: [{ type: "text", text: "统一使用 8080 端口" }] } },
  ];
  fs.writeFileSync(path.join(piSessDir, "demo.jsonl"), rows.map((r) => JSON.stringify(r)).join("\n") + "\n");
}

test("parseArgs, hostVaultPath, resolveVaultPlan and inferKeyPair handle flags, overrides and key formats", () => {
  const opts = parseArgs(["--apps", "pi,agy,claude-code,pi", "--import", "distill", "--distill-max", "5", "--yes", "--vault", "   "]);
  assert.deepEqual(opts.apps, ["pi", "antigravity", "claude"]);
  assert.equal(opts.vault, "");
  assert.equal(opts.importMode, "distill");
  assert.equal(opts.distillMax, 5);
  assert.equal(opts.yes, true);

  const home = mkRealTemp("lmemory-npx-plan-");
  try {
    // Seed a stale ~/.config/lmemory/vault record (its directory is missing) and OBSIDIAN_VAULT: both must fall back to automatic host-root creation
    const cfgVaultFile = path.join(home, ".config", "lmemory", "vault");
    fs.mkdirSync(path.dirname(cfgVaultFile), { recursive: true });
    fs.writeFileSync(cfgVaultFile, path.join(home, "Documents", "legacy-brain") + "\n");
    const env = isolatedEnv(home, { OBSIDIAN_VAULT: path.join(home, "obsidian-ignored") });

    assert.equal(hostVaultPath("pi", env), path.join(home, ".pi", "agent", "lmemory"));
    assert.equal(hostVaultPath("codex", env), path.join(home, ".codex", "lmemory"));
    assert.equal(hostVaultPath("antigravity", env), path.join(home, ".gemini", "lmemory"));
    assert.equal(hostVaultPath("claude", env), path.join(home, ".claude", "lmemory"));
    assert.equal(hostVaultPath("cursor", env), path.join(home, ".cursor", "lmemory"));

    const autoPlan = resolveVaultPlan(["pi", "codex", "antigravity"], {}, env);
    assert.equal(autoPlan.explicit, false);
    assert.equal(autoPlan.vaultDir, path.join(home, ".pi", "agent", "lmemory"));
    assert.deepEqual(
      autoPlan.linkTargets.map((x) => [x.host, x.path]),
      [
        ["codex", path.join(home, ".codex", "lmemory")],
        ["antigravity", path.join(home, ".gemini", "lmemory")],
      ]
    );

    const cliOverride = resolveVaultPlan(["pi", "codex"], { vault: path.join(home, "explicit-cli") }, env);
    assert.equal(cliOverride.explicit, true);
    assert.equal(cliOverride.vaultDir, path.join(home, "explicit-cli"));
    assert.deepEqual(cliOverride.linkTargets, []);

    const envOverride = resolveVaultPlan(["pi", "codex"], {}, { ...env, LMEMORY_VAULT: path.join(home, "explicit-env") });
    assert.equal(envOverride.explicit, true);
    assert.equal(envOverride.vaultDir, path.join(home, "explicit-env"));
    assert.deepEqual(envOverride.linkTargets, []);

    // R5: an existing vault (recorded in the vault file, directory present) is reused; a stale record is ignored
    const existingBrain = path.join(home, "Documents", "existing-brain");
    fs.mkdirSync(existingBrain, { recursive: true });
    fs.writeFileSync(path.join(existingBrain, "page.md"), "x\n");
    fs.writeFileSync(cfgVaultFile, `${existingBrain}\n`);
    const reused = resolveVaultPlan(["pi", "codex"], {}, env);
    assert.equal(reused.reused, true);
    assert.equal(reused.explicit, false);
    assert.equal(reused.vaultDir, existingBrain);
    assert.deepEqual(reused.linkTargets, []);
    assert.equal(resolveVaultPlan(["pi"], { vault: path.join(home, "cli-wins") }, env).vaultDir, path.join(home, "cli-wins"));
    assert.equal(resolveVaultPlan(["pi"], {}, { ...env, LMEMORY_VAULT: path.join(home, "env-wins") }).vaultDir, path.join(home, "env-wins"));
    fs.writeFileSync(cfgVaultFile, `${path.join(home, "gone")}\n`);
    assert.equal(resolveVaultPlan(["pi"], {}, env).reused, false);
    fs.writeFileSync(cfgVaultFile, `${path.join(cfgVaultFile)}\n`);
    assert.equal(resolveVaultPlan(["pi"], {}, env).reused, false, "a file is not a vault directory");
    const emptyBrain = path.join(home, "Documents", "empty-brain");
    fs.mkdirSync(emptyBrain, { recursive: true });
    fs.writeFileSync(cfgVaultFile, `${emptyBrain}\n`);
    assert.equal(resolveVaultPlan(["pi"], {}, env).reused, false, "an empty directory is not an existing vault");
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }

  assert.deepEqual(inferKeyPair("DEEPSEEK_API_KEY=sk-abc"), ["DEEPSEEK_API_KEY", "sk-abc"]);
  assert.deepEqual(inferKeyPair("sk-ant-api03-xyz"), ["ANTHROPIC_API_KEY", "sk-ant-api03-xyz"]);
  assert.deepEqual(inferKeyPair("AIzaSyTest123"), ["GEMINI_API_KEY", "AIzaSyTest123"]);
});

test("non-interactive --yes auto-creates primary host vault, symlinks other hosts, backs up configs, and supports --vault override", () => {
  assert.ok(fs.existsSync(RUST_BIN), "target/release/lmemory must exist for E2E test");
  const home = mkRealTemp("lmemory-npx-yes-");
  try {
    seedHostDirs(home);
    // Seed old vault file to verify backup + update
    const vaultFile = path.join(home, ".config", "lmemory", "vault");
    fs.mkdirSync(path.dirname(vaultFile), { recursive: true });
    fs.writeFileSync(vaultFile, path.join(home, "Documents", "old-brain") + "\n");

    const env = isolatedEnv(home);
    const detected = detectHosts(env);
    assert.equal(detected.filter((d) => d.detected).length, 5);

    const res = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi,codex,antigravity,claude,cursor", "--import", "all", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env, encoding: "utf8", timeout: 60_000 }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.ok(res.stdout.includes("[2/7] 同步本地技能文件..."), res.stdout);
    assert.ok(res.stdout.includes("✓ [5/7] 导入并处理历史对话"), res.stdout);
    assert.ok(res.stdout.includes("✓ [7/7] 运行环境自检"), res.stdout);
    assert.ok(res.stdout.includes('"status": "done"'), res.stdout);
    assert.ok(res.stdout.includes('"pages": 1'), res.stdout);
    assert.ok(!res.stdout.includes("\x1b[2K"), "piped non-TTY mode must not emit ANSI clear codes");
    assert.ok(!res.stdout.includes("请输入记忆库目录") && !res.stdout.includes("Memory vault directory"));

    const primaryVault = path.join(home, ".pi", "agent", "lmemory");
    assert.ok(!fs.lstatSync(primaryVault).isSymbolicLink());
    assert.ok(fs.existsSync(path.join(primaryVault, "Agent第二大脑.md")));
    const excerpts = fs.readdirSync(path.join(primaryVault, "05 时间日志", "会话摘录"));
    assert.equal(excerpts.length, 1);
    assert.ok(excerpts[0].startsWith("2026-08-06｜"));

    // Secondary hosts have directory symlinks resolving to primaryVault
    for (const sec of [
      path.join(home, ".codex", "lmemory"),
      path.join(home, ".gemini", "lmemory"),
      path.join(home, ".claude", "lmemory"),
      path.join(home, ".cursor", "lmemory"),
    ]) {
      assert.ok(fs.lstatSync(sec).isSymbolicLink(), `${sec} must be a symlink`);
      assert.equal(fs.realpathSync(sec), fs.realpathSync(primaryVault));
    }

    // Backups created, vaultFile updated, and all 5 hosts point to primaryVault
    assert.equal(fs.readFileSync(vaultFile, "utf8").trim(), primaryVault);
    assert.ok(fs.existsSync(`${vaultFile}.lmemory-bak`));

    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.ok(piMcp.mcpServers.other && piMcp.mcpServers.lmemory);
    assert.deepEqual(piMcp.mcpServers.lmemory.args, ["--vault", primaryVault, "mcp"]);
    assert.ok(fs.existsSync(path.join(home, ".pi", "agent", "mcp.json.lmemory-bak")));

    const codexToml = fs.readFileSync(path.join(home, ".codex", "config.toml"), "utf8");
    assert.ok(codexToml.includes("[mcp_servers.other]") && codexToml.includes("[mcp_servers.lmemory]"));
    assert.ok(codexToml.includes(JSON.stringify(primaryVault)));
    const codexHooks = JSON.parse(fs.readFileSync(path.join(home, ".codex", "hooks.json"), "utf8"));
    assert.ok(codexHooks.hooks?.SessionStart && codexHooks.hooks?.Stop);

    const agyMcp = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "mcp_config.json"), "utf8"));
    assert.ok(agyMcp.mcpServers.codegraph && agyMcp.mcpServers.lmemory);
    assert.deepEqual(agyMcp.mcpServers.lmemory.args, ["--vault", primaryVault, "mcp"]);
    const agyHooks = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "hooks.json"), "utf8"));
    assert.ok(agyHooks.lmemory?.SessionStart && agyHooks.lmemory?.PreInvocation && agyHooks.lmemory?.Stop);
    assert.ok(!JSON.stringify(agyHooks).includes("_npx"));

    const claudeJson = JSON.parse(fs.readFileSync(path.join(home, ".claude.json"), "utf8"));
    assert.ok(claudeJson.mcpServers.other && claudeJson.mcpServers.lmemory);
    assert.deepEqual(claudeJson.mcpServers.lmemory.args, ["--vault", primaryVault, "mcp"]);

    const cursorHooks = JSON.parse(fs.readFileSync(path.join(home, ".cursor", "hooks.json"), "utf8"));
    assert.equal(cursorHooks.version, 1);
    assert.ok(cursorHooks.hooks?.sessionStart && cursorHooks.hooks?.stop);
    assert.ok(fs.existsSync(path.join(home, ".cursor", "rules", "lmemory.mdc")));

    assert.ok(res.stdout.includes("Antigravity") && res.stdout.includes("Pi"), res.stdout);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }

  // Explicit --vault override must not create host-root symlinks
  const ovHome = mkRealTemp("lmemory-npx-ov-");
  try {
    seedHostDirs(ovHome);
    const customVault = path.join(ovHome, "custom-explicit-vault");
    const ovRes = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi,codex", "--vault", customVault, "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env: isolatedEnv(ovHome), encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(ovRes.status, 0, ovRes.stderr || ovRes.stdout);
    assert.ok(fs.existsSync(path.join(customVault, "Agent第二大脑.md")));
    assert.equal(fs.existsSync(path.join(ovHome, ".pi", "agent", "lmemory")), false);
    assert.equal(fs.existsSync(path.join(ovHome, ".codex", "lmemory")), false);
  } finally {
    fs.rmSync(ovHome, { recursive: true, force: true });
  }
});

test("interactive piped-stdin flow skips vault prompt, auto-creates host-root vault, and protects non-empty secondary dirs", () => {
  const home = mkRealTemp("lmemory-npx-pipe-");
  try {
    seedHostDirs(home);
    const env = isolatedEnv(home);
    // Prompts (no vault prompt!): 1) hosts "1,3" (pi, antigravity), 2) import mode "1" (all local)
    const stdinInput = "1,3\n1\n";
    const res = spawnSync(
      process.execPath,
      [CLI_PATH, "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env, input: stdinInput, encoding: "utf8", timeout: 60_000 }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.ok(!res.stdout.includes("请输入记忆库目录"), "must never prompt for vault directory");
    assert.ok(!res.stdout.includes("Memory vault directory"), "must never prompt for vault directory");

    const piVault = path.join(home, ".pi", "agent", "lmemory");
    const agyVaultLink = path.join(home, ".gemini", "lmemory");
    assert.ok(fs.existsSync(path.join(piVault, "Agent第二大脑.md")));
    assert.equal(fs.readdirSync(path.join(piVault, "05 时间日志", "会话摘录")).length, 1);
    assert.ok(fs.lstatSync(agyVaultLink).isSymbolicLink());
    assert.equal(fs.realpathSync(agyVaultLink), fs.realpathSync(piVault));

    // Only pi and antigravity wired; cursor & claude untouched
    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.deepEqual(piMcp.mcpServers.lmemory.args, ["--vault", piVault, "mcp"]);
    const agyMcp = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "mcp_config.json"), "utf8"));
    assert.deepEqual(agyMcp.mcpServers.lmemory.args, ["--vault", piVault, "mcp"]);
    const claudeJson = JSON.parse(fs.readFileSync(path.join(home, ".claude.json"), "utf8"));
    assert.equal(claudeJson.mcpServers.lmemory, undefined);
    const cursorMcp = JSON.parse(fs.readFileSync(path.join(home, ".cursor", "mcp.json"), "utf8"));
    assert.equal(cursorMcp.mcpServers.lmemory, undefined);

    // Pre-existing non-empty secondary dir must be preserved and safely skipped
    const guardHome = mkRealTemp("lmemory-npx-guard-");
    try {
      seedHostDirs(guardHome);
      const keepFile = path.join(guardHome, ".gemini", "lmemory", "keep.md");
      fs.mkdirSync(path.dirname(keepFile), { recursive: true });
      fs.writeFileSync(keepFile, "user data\n");
      const gRes = spawnSync(
        process.execPath,
        [CLI_PATH, "--yes", "--apps", "pi,antigravity", "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
        { env: isolatedEnv(guardHome), encoding: "utf8", timeout: 30_000 }
      );
      assert.equal(gRes.status, 0, gRes.stderr || gRes.stdout);
      assert.equal(fs.readFileSync(keepFile, "utf8"), "user data\n");
      assert.ok(gRes.stdout.includes('"status": "skipped-existing-dir"'), gRes.stdout);
      const gAgyMcp = JSON.parse(fs.readFileSync(path.join(guardHome, ".gemini", "config", "mcp_config.json"), "utf8"));
      assert.deepEqual(gAgyMcp.mcpServers.lmemory.args, ["--vault", path.join(guardHome, ".pi", "agent", "lmemory"), "mcp"]);
      // ensureVaultLink helper guard on dangling symlink at secondary path
      const brokenLink = path.join(guardHome, ".codex", "lmemory");
      fs.symlinkSync("/nonexistent-target-12345", brokenLink);
      const linkOut = ensureVaultLink(path.join(guardHome, ".pi", "agent", "lmemory"), brokenLink, false);
      assert.equal(linkOut.status, "linked");
    } finally {
      fs.rmSync(guardHome, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("bare reinstall reuses the existing vault: no new empty vault, no host-root links, same vault in every config", () => {
  const home = mkRealTemp("lmemory-npx-reuse-");
  try {
    seedHostDirs(home);
    const existing = path.join(home, "Documents", "my-brain");
    fs.mkdirSync(existing, { recursive: true });
    fs.writeFileSync(path.join(existing, "keep.md"), "mine\n");
    const vaultFile = path.join(home, ".config", "lmemory", "vault");
    fs.mkdirSync(path.dirname(vaultFile), { recursive: true });
    fs.writeFileSync(vaultFile, `${existing}\n`);

    const res = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi,codex", "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env: isolatedEnv(home), encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.ok(res.stdout.includes(`记忆库目录（沿用已有）: ${existing}`), res.stdout);
    assert.ok(res.stdout.includes('"vaultAdded": 0'), "must not seed template files into an existing vault");
    assert.deepEqual(fs.readdirSync(existing), ["keep.md"]);
    assert.equal(fs.existsSync(path.join(home, ".pi", "agent", "lmemory")), false);
    assert.equal(fs.existsSync(path.join(home, ".codex", "lmemory")), false);
    assert.equal(fs.readFileSync(path.join(existing, "keep.md"), "utf8"), "mine\n");
    assert.equal(fs.readFileSync(vaultFile, "utf8").trim(), existing);
    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.deepEqual(piMcp.mcpServers.lmemory.args, ["--vault", existing, "mcp"]);
    assert.ok(fs.readFileSync(path.join(home, ".codex", "config.toml"), "utf8").includes(JSON.stringify(existing)));

    // --dry-run on a machine that already has a vault: shows the existing vault and writes nothing
    const dry = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--dry-run", "--apps", "pi,antigravity", "--no-download", "--lang", "zh"],
      { env: isolatedEnv(home), encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(dry.status, 0, dry.stderr || dry.stdout);
    assert.ok(dry.stdout.includes(`记忆库目录（沿用已有）: ${existing}`), dry.stdout);
    assert.equal(fs.existsSync(path.join(home, ".gemini", "lmemory")), false);
    assert.equal(fs.existsSync(path.join(home, ".gemini", "config", "hooks.json")), false);

    // A switch must also include the already registered Codex client and its hooks.
    const other = path.join(home, "other-vault");
    const excluded = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi", "--vault", other, "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env: isolatedEnv(home), encoding: "utf8", timeout: 30_000 }
    );
    assert.notEqual(excluded.status, 0);
    assert.equal(fs.readFileSync(vaultFile, "utf8").trim(), existing);
    assert.equal(fs.existsSync(other), false);
    const ov = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi,codex", "--vault", other, "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env: isolatedEnv(home), encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(ov.status, 0, ov.stderr || ov.stdout);
    assert.ok(fs.readFileSync(path.join(home, ".codex", "config.toml"), "utf8").includes(JSON.stringify(other)));
    const hooks = JSON.parse(fs.readFileSync(path.join(home, ".codex", "hooks.json"), "utf8")).hooks;
    for (const event of ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"]) {
      assert.equal(hooks[event].length, 1);
      assert.ok(hooks[event][0].hooks[0].command.includes(other));
    }
    assert.ok(fs.existsSync(path.join(other, "Agent第二大脑.md")));
    assert.equal(fs.readFileSync(vaultFile, "utf8").trim(), other);
    assert.ok(fs.existsSync(`${vaultFile}.lmemory-bak`));
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("symlink npx invocation, --yes --dry-run preview, and API key 0o600 save work without vault prompt", () => {
  const home = mkRealTemp("lmemory-npx-link-");
  try {
    seedHostDirs(home);
    const binDir = path.join(home, "fake-npx-bin");
    fs.mkdirSync(binDir, { recursive: true });
    const link = path.join(binDir, "dsh-lmemory");
    fs.symlinkSync(CLI_PATH, link);

    const env = isolatedEnv(home);
    const dry = spawnSync(link, ["--yes", "--dry-run", "--apps", "pi,codex", "--no-download"], {
      env,
      encoding: "utf8",
      timeout: 30_000,
    });
    assert.equal(dry.status, 0, dry.stderr || dry.stdout);
    assert.ok(dry.stdout.includes('"status": "dry-run"'), dry.stdout);
    assert.ok(dry.stdout.includes(path.join(home, ".pi", "agent", "lmemory")), dry.stdout);
    assert.ok(dry.stdout.includes('"status": "would-link"'), dry.stdout);
    // Dry-run must not write vault, symlinks, or mcp.json
    assert.equal(fs.existsSync(path.join(home, ".pi", "agent", "lmemory")), false);
    assert.equal(fs.existsSync(path.join(home, ".codex", "lmemory")), false);
    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.equal(piMcp.mcpServers.lmemory, undefined);

    const keysFile = path.join(home, ".dsh-lmemory-keys.env");
    fs.writeFileSync(keysFile, "# existing comment\nLMEMORY_HOST_CLI_MAX=60\n", { mode: 0o600 });
    mergeKeysEnv(keysFile, { DEEPSEEK_API_KEY: "sk-dummy-123", LMEMORY_LEARN_CLI: "pi" }, false);
    const mode = fs.statSync(keysFile).mode & 0o777;
    assert.equal(mode, 0o600);
    const txt = fs.readFileSync(keysFile, "utf8");
    assert.ok(txt.includes("# existing comment"));
    assert.ok(txt.includes("LMEMORY_HOST_CLI_MAX=60"));
    assert.ok(txt.includes("DEEPSEEK_API_KEY=sk-dummy-123"));
    assert.ok(txt.includes("LMEMORY_LEARN_CLI=pi"));
    assert.ok(PKG_ROOT.endsWith("Lmemory"));

    // Interactive piped distill + API key strategy (no vault prompt line!)
    const pipeApiHome = mkRealTemp("lmemory-npx-api-");
    try {
      seedHostDirs(pipeApiHome);
      const apiEnv = isolatedEnv(pipeApiHome);
      // 1) hosts: "1" (pi), 2) import: "2" (distill), 3) max: "0", 4) model: "3" (api), 5) key
      const stdinApi = "1\n2\n0\n3\nDEEPSEEK_API_KEY=sk-secret-never-echo-999\n";
      const apiRes = spawnSync(
        process.execPath,
        [CLI_PATH, "--rust-bin", RUST_BIN, "--lang", "zh"],
        { env: apiEnv, input: stdinApi, encoding: "utf8", timeout: 60_000 }
      );
      assert.equal(apiRes.status, 0, apiRes.stderr || apiRes.stdout);
      assert.ok(!apiRes.stdout.includes("请输入记忆库目录"));
      assert.ok(!apiRes.stdout.includes("sk-secret-never-echo-999"), "API key must never be echoed");
      assert.ok(fs.existsSync(path.join(pipeApiHome, ".pi", "agent", "lmemory", "Agent第二大脑.md")));
      const savedKeys = path.join(pipeApiHome, ".dsh-lmemory-keys.env");
      assert.equal(fs.statSync(savedKeys).mode & 0o777, 0o600);
      assert.ok(fs.readFileSync(savedKeys, "utf8").includes("DEEPSEEK_API_KEY=sk-secret-never-echo-999"));
    } finally {
      fs.rmSync(pipeApiHome, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("streaming runner handles UTF-8 chunks, error passthrough, timeouts, and Python import progress", async () => {
  const home = mkRealTemp("lmemory-npx-stream-");
  try {
    // 1. UTF-8 multi-byte chunk splitting + [progress] vs diagnostic stderr separation
    const progressMsgs = [];
    const rawErrors = [];
    const pyCode = [
      "import sys, time",
      "b = '[progress] 正在提炼会话 1/2 中文\\n'.encode('utf-8')",
      "sys.stderr.buffer.write(b[:20]); sys.stderr.buffer.flush()",
      "time.sleep(0.02)",
      "sys.stderr.buffer.write(b[20:]); sys.stderr.buffer.flush()",
      "sys.stderr.write('distill warning: retry fallback\\n'); sys.stderr.flush()",
      "print('{\"ok\": true}')",
    ].join("; ");
    const streamRes = await runCommandStreaming("python3", ["-c", pyCode], {
      onProgress: (m) => progressMsgs.push(m),
      onStderr: (line) => rawErrors.push(line),
    });
    assert.equal(streamRes.status, 0);
    assert.deepEqual(progressMsgs, ["正在提炼会话 1/2 中文"]);
    assert.deepEqual(rawErrors, ["distill warning: retry fallback"]);
    assert.deepEqual(JSON.parse(streamRes.stdout.trim()), { ok: true });

    // 2. Timeout terminates hung child cleanly via SIGTERM
    const timed = await runCommandStreaming("python3", ["-c", "import time; time.sleep(10)"], {
      timeoutMs: 120,
    });
    assert.equal(timed.timedOut, true);
    assert.notEqual(timed.status, 0);

    // 3. Python import_sessions.py emits [progress] lines on stderr with LMEMORY_PROGRESS=1 while keeping JSON stdout clean
    const vault = path.join(home, "vault");
    fs.mkdirSync(vault, { recursive: true });
    const importPy = path.join(PKG_ROOT, "skill", "lmemory", "scripts", "import_sessions.py");
    const impProg = [];
    const impRes = await runCommandStreaming(
      "python3",
      [importPy, "--vault", vault, "--all", "--local", "--consent", "--dry-run"],
      {
        env: isolatedEnv(home, { LMEMORY_PROGRESS: "1", PYTHONUNBUFFERED: "1" }),
        onProgress: (m) => impProg.push(m),
      }
    );
    assert.equal(impRes.status, 0, impRes.stderr);
    assert.ok(impProg.some((m) => m.includes("scanning transcripts")), `missing scanning progress: ${impProg}`);
    assert.ok(impProg.some((m) => m.includes("importing ")), `missing summary progress: ${impProg}`);
    const parsedImp = JSON.parse(impRes.stdout.trim().split(/\r?\n/).pop());
    assert.equal(parsedImp.import, "dry-run");
    assert.equal(parsedImp.from, "1970-01-01");

    // 4. formatElapsed sanity
    assert.equal(formatElapsed(500), "0.5s");
    assert.equal(formatElapsed(65_000), "1m05s");
    assert.equal(typeof createProgressReporter(false).stop, "function");
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});
