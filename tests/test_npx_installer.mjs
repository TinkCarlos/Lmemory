import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  LMEMORY_PROACTIVE_END,
  LMEMORY_PROACTIVE_START,
  PKG_ROOT,
  createProgressReporter,
  detectHosts,
  ensureVaultLink,
  formatElapsed,
  hostGlobalRulePath,
  hostVaultPath,
  inferKeyPair,
  mergeKeysEnv,
  mergeManagedRuleBlock,
  parseArgs,
  removeGlobalRules,
  renderProactiveRuleBlock,
  resolveVaultPlan,
  runCommandStreaming,
  stripManagedRuleBlock,
  syncGlobalRules,
  upsertJsonMcp,
} from "../bin/lmemory-install.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.resolve(HERE, "..", "bin", "lmemory-install.mjs");
const RUST_BIN = process.env.LMEMORY_RUST_BIN || path.resolve(HERE, "..", "target", "release", process.platform === "win32" ? "lmemory.exe" : "lmemory");

function mkRealTemp(prefix) {
  return fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
}

function isolatedEnv(home, extra = {}) {
  const clean = { ...process.env };
  for (const k of [
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "LMEMORY_OPENCODE_DB",
    "LMEMORY_GEMINI_TMP",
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
  const opts = parseArgs(["--apps", "pi,agy,claude-code,pi", "--import", "distill", "--distill-max", "5", "--yes", "--no-global-rules", "--vault", "   "]);
  assert.deepEqual(opts.apps, ["pi", "antigravity", "claude"]);
  assert.equal(opts.vault, "");
  assert.equal(opts.importMode, "distill");
  assert.equal(opts.distillMax, 5);
  assert.equal(opts.yes, true);
  assert.equal(opts.noGlobalRules, true);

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

test("managed global rules: first write, idempotent upgrade, --dry-run, --no-global-rules, fence/malformed safety", () => {
  const home = mkRealTemp("lmemory-npx-rules-");
  try {
    seedHostDirs(home);
    const env = isolatedEnv(home, { LMEMORY_EMBED: "0" });

    const agyFile = hostGlobalRulePath("antigravity", env);
    const codexFile = hostGlobalRulePath("codex", env);
    const claudeFile = hostGlobalRulePath("claude", env);
    const piFile = hostGlobalRulePath("pi", env);

    const agyOrig = [
      "# My Antigravity Rules",
      "",
      "Do not hand-edit LMEMORY_PROACTIVE_START/END markers in prose.",
      "",
      "```markdown",
      LMEMORY_PROACTIVE_START,
      "example inside fence",
      LMEMORY_PROACTIVE_END,
      "```",
      "",
    ].join("\n");
    const codexOrig = "# My Codex Rules\r\n\r\nKeep CRLF intact.\r\n";
    fs.writeFileSync(agyFile, agyOrig, "utf8");
    fs.writeFileSync(codexFile, codexOrig, "utf8");

    // 1. --dry-run must preview without modifying or backing up any global rule file
    const dryRes = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--dry-run", "--apps", "antigravity,codex,claude,pi", "--no-download", "--lang", "zh"],
      { env, encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(dryRes.status, 0, dryRes.stderr || dryRes.stdout);
    assert.ok(dryRes.stdout.includes('"status": "would-insert"'), dryRes.stdout);
    assert.ok(dryRes.stdout.includes('"status": "would-create"'), dryRes.stdout);
    assert.equal(fs.readFileSync(agyFile, "utf8"), agyOrig);
    assert.equal(fs.readFileSync(codexFile, "utf8"), codexOrig);
    assert.equal(fs.existsSync(`${agyFile}.lmemory-bak`), false);
    assert.equal(fs.existsSync(claudeFile), false);
    assert.equal(fs.existsSync(piFile), false);

    // 2. --no-global-rules must wire hosts without touching any global rule file
    const skipRes = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--no-global-rules", "--apps", "antigravity,codex,claude,pi", "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env, encoding: "utf8", timeout: 30_000 }
    );
    assert.equal(skipRes.status, 0, skipRes.stderr || skipRes.stdout);
    assert.ok(skipRes.stdout.includes('"status": "skipped-disabled"'), skipRes.stdout);
    assert.equal(fs.readFileSync(agyFile, "utf8"), agyOrig);
    assert.equal(fs.readFileSync(codexFile, "utf8"), codexOrig);
    assert.equal(fs.existsSync(claudeFile), false);
    assert.equal(fs.existsSync(piFile), false);

    // 3. First write creates missing files & appends to existing files with .lmemory-bak backup
    const first = syncGlobalRules(["antigravity", "codex", "claude", "pi"], { lang: "zh", env });
    assert.deepEqual(
      first.map((r) => [r.host, r.status]),
      [
        ["antigravity", "inserted"],
        ["codex", "inserted"],
        ["claude", "created"],
        ["pi", "created"],
      ]
    );
    assert.equal(fs.readFileSync(`${agyFile}.lmemory-bak`, "utf8"), agyOrig);
    assert.equal(fs.readFileSync(`${codexFile}.lmemory-bak`, "utf8"), codexOrig);
    const agyAfter = fs.readFileSync(agyFile, "utf8");
    assert.ok(agyAfter.startsWith(agyOrig), "must preserve original prose and code fence");
    assert.ok(agyAfter.includes("scope=\"global\"") && agyAfter.includes("scope=\"project\""));
    const codexAfter = fs.readFileSync(codexFile, "utf8");
    assert.ok(codexAfter.includes("\r\n" + LMEMORY_PROACTIVE_START + "\r\n"), "must preserve CRLF");
    assert.ok(fs.readFileSync(piFile, "utf8").startsWith(LMEMORY_PROACTIVE_START));
    assert.ok(fs.readFileSync(claudeFile, "utf8").startsWith(LMEMORY_PROACTIVE_START));

    // 4. Idempotent re-run produces unchanged across all 4 hosts
    const second = syncGlobalRules(["antigravity", "codex", "claude", "pi"], { lang: "zh", env });
    assert.deepEqual(
      second.map((r) => [r.host, r.status]),
      [
        ["antigravity", "unchanged"],
        ["codex", "unchanged"],
        ["claude", "unchanged"],
        ["pi", "unchanged"],
      ]
    );

    // 5. In-place upgrade replaces only the old managed block, preserving surrounding user text
    const midLegacy = `# Header\n\n${LMEMORY_PROACTIVE_START}\nlegacy v1 rule\n${LMEMORY_PROACTIVE_END}\n\n## Footer\nKeep me.\n`;
    fs.writeFileSync(agyFile, midLegacy, "utf8");
    const upgraded = syncGlobalRules(["antigravity"], { lang: "en", env });
    assert.equal(upgraded[0].status, "updated");
    const agyUpgraded = fs.readFileSync(agyFile, "utf8");
    assert.ok(agyUpgraded.startsWith(`# Header\n\n${LMEMORY_PROACTIVE_START}\n`));
    assert.ok(agyUpgraded.includes("Lmemory Proactive Recall"));
    assert.ok(!agyUpgraded.includes("legacy v1 rule"));
    assert.ok(agyUpgraded.endsWith(`${LMEMORY_PROACTIVE_END}\n\n## Footer\nKeep me.\n`));

    // 6. Malformed unpaired marker, unclosed code fence, and non-UTF-8 files are safely skipped without corruption
    const broken = `# Broken\n${LMEMORY_PROACTIVE_START}\nmissing end marker\n`;
    fs.writeFileSync(piFile, broken, "utf8");
    const bad = syncGlobalRules(["pi"], { lang: "zh", env });
    assert.equal(bad[0].status, "skipped-malformed-markers");
    assert.equal(fs.readFileSync(piFile, "utf8"), broken);

    const unclosed = "# Notes\n```bash\necho hi\n";
    fs.writeFileSync(piFile, unclosed, "utf8");
    assert.equal(syncGlobalRules(["pi"], { lang: "zh", env })[0].status, "skipped-unclosed-fence");
    assert.equal(fs.readFileSync(piFile, "utf8"), unclosed);

    const gbkBytes = Buffer.from([0xd6, 0xd0, 0xce, 0xc4, 0x0a]);
    fs.writeFileSync(piFile, gbkBytes);
    assert.equal(syncGlobalRules(["pi"], { lang: "zh", env })[0].status, "skipped-non-utf8");
    assert.deepEqual(fs.readFileSync(piFile), gbkBytes);
    assert.equal(removeGlobalRules(["pi"], env, false)[0].status, "skipped-non-utf8");
    assert.deepEqual(fs.readFileSync(piFile), gbkBytes);

    // Pure helper sanity: CRLF merge + strip round-trip, mixed EOL, inline triple backticks & 4-space indented fence
    const rtMerged = mergeManagedRuleBlock(codexOrig, renderProactiveRuleBlock("zh"));
    assert.equal(rtMerged.status, "inserted");
    const rtStripped = stripManagedRuleBlock(rtMerged.content);
    assert.equal(rtStripped.content, codexOrig);

    const mixedEol = "# A\r\nB\n";
    const mixedMerged = mergeManagedRuleBlock(mixedEol, renderProactiveRuleBlock("zh"));
    assert.ok(!mixedMerged.content.includes("\n\r\n\r\n"), "mixed EOL must not insert double blank lines");

    const trickyFence = "# Rules\n```git status``` is read-only.\n    ```markdown\nindented\n";
    fs.writeFileSync(agyFile, trickyFence, { encoding: "utf8", mode: 0o644 });
    fs.chmodSync(agyFile, 0o644);
    assert.equal(syncGlobalRules(["antigravity"], { lang: "zh", env })[0].status, "inserted");
    assert.equal(syncGlobalRules(["antigravity"], { lang: "zh", env })[0].status, "unchanged");
    if (process.platform !== "win32") {
      assert.equal(fs.statSync(agyFile).mode & 0o777, 0o644, "existing 0o644 file mode must be preserved");
    }
    const strippedTricky = stripManagedRuleBlock(fs.readFileSync(agyFile, "utf8"));
    assert.equal(strippedTricky.content, trickyFence);

    // Non-file rule path (e.g. directory at codex/AGENTS.md) is safely skipped without crashing or suppressing Claude
    const dirHome = mkRealTemp("lmemory-npx-nonfile-");
    try {
      seedHostDirs(dirHome);
      const dirEnv = isolatedEnv(dirHome, { LMEMORY_EMBED: "0" });
      const badCodex = hostGlobalRulePath("codex", dirEnv);
      const dirClaude = hostGlobalRulePath("claude", dirEnv);
      fs.mkdirSync(badCodex, { recursive: true });
      fs.writeFileSync(dirClaude, `# Shared\n@${badCodex}\n`, "utf8");
      const nf = syncGlobalRules(["claude", "codex"], { lang: "zh", env: dirEnv });
      assert.equal(nf.find((r) => r.host === "codex")?.status, "skipped-non-file");
      assert.equal(nf.find((r) => r.host === "claude")?.status, "inserted");
    } finally {
      fs.rmSync(dirHome, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("Claude CLAUDE.md @-import deduplication handles order independence, tilde/transitive/cycle, and stale duplicate cleanup", () => {
  const home = mkRealTemp("lmemory-npx-claude-dedup-");
  try {
    seedHostDirs(home);
    const env = isolatedEnv(home, { LMEMORY_EMBED: "0" });
    const codexFile = hostGlobalRulePath("codex", env);
    const claudeFile = hostGlobalRulePath("claude", env);

    // 1. Same-run order independence: claude listed BEFORE codex, codex/AGENTS.md not created yet
    const claudeAbsImport = `# Shared Rules\n\n@${codexFile}\n`;
    fs.writeFileSync(claudeFile, claudeAbsImport, "utf8");
    const sameRun = syncGlobalRules(["claude", "codex"], { lang: "zh", env });
    assert.equal(sameRun.find((r) => r.host === "codex")?.status, "created");
    assert.equal(sameRun.find((r) => r.host === "claude")?.status, "skipped-imported");
    assert.equal(fs.readFileSync(claudeFile, "utf8"), claudeAbsImport, "must not duplicate block into CLAUDE.md");
    assert.ok(fs.readFileSync(codexFile, "utf8").includes(LMEMORY_PROACTIVE_START));

    // 2. Existing duplicate managed block in CLAUDE.md + tilde import @~/.codex/AGENTS.md -> dry-run preview & real dedupe removal
    const claudeDup = `${renderProactiveRuleBlock("zh")}\n\n# Shared\n\n@~/.codex/AGENTS.md\n`;
    fs.writeFileSync(claudeFile, claudeDup, "utf8");
    const dryDedupe = syncGlobalRules(["claude"], { lang: "zh", env, dryRun: true });
    assert.equal(dryDedupe[0].status, "would-dedupe-remove");
    assert.equal(fs.readFileSync(claudeFile, "utf8"), claudeDup);
    const deduped = syncGlobalRules(["claude"], { lang: "zh", env });
    assert.equal(deduped[0].status, "deduped-removed");
    assert.equal(fs.readFileSync(claudeFile, "utf8"), "# Shared\n\n@~/.codex/AGENTS.md\n");

    // 3. Transitive relative import: CLAUDE.md -> @./bridge.md -> @../.codex/AGENTS.md
    fs.writeFileSync(path.join(home, ".claude", "bridge.md"), "@../.codex/AGENTS.md\n", "utf8");
    fs.writeFileSync(claudeFile, "# Transitive\n\n@./bridge.md\n", "utf8");
    const trans = syncGlobalRules(["claude"], { lang: "zh", env });
    assert.equal(trans[0].status, "skipped-imported");

    // 4. Bullet, inline, escaped-space, and case-insensitive (macOS/Windows) @ imports inside real runInstaller
    fs.writeFileSync(claudeFile, "# Bullet\n- @~/.codex/AGENTS.md\n", "utf8");
    assert.equal(syncGlobalRules(["claude"], { lang: "zh", env })[0].status, "skipped-imported");
    fs.writeFileSync(claudeFile, "# Inline\nSee @~/.codex/AGENTS.md for shared rules.\n", "utf8");
    assert.equal(syncGlobalRules(["claude"], { lang: "zh", env })[0].status, "skipped-imported");
    const spacedDir = path.join(home, "my rules");
    fs.mkdirSync(spacedDir, { recursive: true });
    fs.writeFileSync(path.join(spacedDir, "shared.md"), `${renderProactiveRuleBlock("zh")}\n`, "utf8");
    fs.writeFileSync(claudeFile, "# Escaped\n@~/my\\ rules/shared.md\n", "utf8");
    assert.equal(syncGlobalRules(["claude"], { lang: "zh", env })[0].status, "skipped-imported");

    // 5. Multiline HTML comment containing @import must NOT suppress or delete Claude's managed block
    const commentedClaude = `<!--\n@~/.codex/AGENTS.md\n-->\n\n${renderProactiveRuleBlock("zh")}\n`;
    fs.writeFileSync(claudeFile, commentedClaude, "utf8");
    assert.equal(syncGlobalRules(["claude"], { lang: "zh", env })[0].status, "unchanged");
    assert.ok(fs.readFileSync(claudeFile, "utf8").includes(LMEMORY_PROACTIVE_START));

    // 6. Real runInstaller (configureHosts staging) same-run case-insensitive dedupe on macOS/Windows
    if (process.platform === "darwin" || process.platform === "win32") {
      const ciHome = mkRealTemp("lmemory-npx-ci-");
      try {
        seedHostDirs(ciHome);
        const ciEnv = isolatedEnv(ciHome, { LMEMORY_EMBED: "0" });
        const ciClaude = hostGlobalRulePath("claude", ciEnv);
        const ciCodex = hostGlobalRulePath("codex", ciEnv);
        fs.writeFileSync(ciClaude, "# Lowercase ref\n@~/.codex/agents.md\n", "utf8");
        const ciRes = spawnSync(
          process.execPath,
          [CLI_PATH, "--yes", "--apps", "claude,codex", "--import", "none", "--rust-bin", RUST_BIN, "--lang", "zh"],
          { env: ciEnv, encoding: "utf8", timeout: 30_000 }
        );
        assert.equal(ciRes.status, 0, ciRes.stderr || ciRes.stdout);
        assert.ok(fs.readFileSync(ciCodex, "utf8").includes(LMEMORY_PROACTIVE_START));
        assert.ok(!fs.readFileSync(ciClaude, "utf8").includes(LMEMORY_PROACTIVE_START), "must not duplicate into CLAUDE.md on case-insensitive FS");
      } finally {
        fs.rmSync(ciHome, { recursive: true, force: true });
      }
    }

    // 7. Mutual cycle, self-import, email, fenced @import, and non-proactive @import must NOT suppress writing block
    fs.writeFileSync(path.join(home, ".claude", "a.md"), "@./b.md\n", "utf8");
    fs.writeFileSync(path.join(home, ".claude", "b.md"), "@./a.md\n", "utf8");
    const claudeNoMatch = [
      "# Independent Claude",
      "Contact: dev@example.com",
      "@~/.claude/CLAUDE.md",
      "@./a.md",
      "```",
      `@${codexFile}`,
      "```",
      "",
    ].join("\n");
    fs.writeFileSync(claudeFile, claudeNoMatch, "utf8");
    const written = syncGlobalRules(["claude"], { lang: "zh", env });
    assert.equal(written[0].status, "inserted");
    const claudeFinal = fs.readFileSync(claudeFile, "utf8");
    assert.ok(claudeFinal.startsWith(claudeNoMatch));
    assert.ok(claudeFinal.includes(LMEMORY_PROACTIVE_START));
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("uninstall block removal restores original files, deletes pure managed files, and works via scripts/uninstall.sh", () => {
  const home = mkRealTemp("lmemory-npx-uninstall-");
  try {
    seedHostDirs(home);
    const env = isolatedEnv(home, { LMEMORY_EMBED: "0", LMEMORY_NO_MCP: "1" });
    const agyFile = hostGlobalRulePath("antigravity", env);
    const codexFile = hostGlobalRulePath("codex", env);
    const claudeFile = hostGlobalRulePath("claude", env);
    const piFile = hostGlobalRulePath("pi", env);

    const agyOrig = "# Antigravity Custom\n\nAlways verify before replying.\n";
    const codexBefore = "# Codex Intro\n\n";
    const codexAfter = "\n\n## Section 1\nKeep this section.\n";
    const claudeOrig = `# Claude Custom\n\n@${codexFile}\n`;

    fs.writeFileSync(agyFile, agyOrig, "utf8");
    fs.writeFileSync(codexFile, `${codexBefore}${renderProactiveRuleBlock("zh")}${codexAfter}`, "utf8");
    fs.writeFileSync(claudeFile, claudeOrig, "utf8");

    // Install managed blocks (antigravity appends, pi creates pure managed file, claude skips via @codex)
    const synced = syncGlobalRules(["antigravity", "codex", "claude", "pi"], { lang: "zh", env });
    assert.equal(synced.find((r) => r.host === "antigravity")?.status, "inserted");
    assert.equal(synced.find((r) => r.host === "pi")?.status, "created");
    assert.equal(synced.find((r) => r.host === "claude")?.status, "skipped-imported");

    // JS dry-run removal leaves files untouched
    const jsDry = removeGlobalRules(["antigravity", "codex", "claude", "pi"], env, true);
    assert.deepEqual(
      jsDry.map((r) => [r.host, r.status]),
      [
        ["antigravity", "would-remove-block"],
        ["codex", "would-remove-block"],
        ["claude", "unchanged"],
        ["pi", "would-delete"],
      ]
    );
    assert.ok(fs.readFileSync(agyFile, "utf8").includes(LMEMORY_PROACTIVE_START));
    assert.ok(fs.existsSync(piFile));

    // Real scripts/uninstall.sh --dry-run (even with LMEMORY_NO_MCP=1): only "would:", zero "removed:", zero writes
    if (process.platform !== "win32") {
      const shDry = spawnSync("/bin/sh", [path.join(PKG_ROOT, "scripts", "uninstall.sh"), "--dry-run"], {
        env,
        encoding: "utf8",
        timeout: 30_000,
      });
      assert.equal(shDry.status, 0, shDry.stderr || shDry.stdout);
      const removedLines = shDry.stdout.split(/\r?\n/).filter((l) => l.startsWith("removed:"));
      assert.deepEqual(removedLines, [], shDry.stdout);
      assert.ok(shDry.stdout.includes(`would: remove Lmemory proactive rule block from ${agyFile}`), shDry.stdout);
      assert.ok(shDry.stdout.includes(`would: remove ${piFile}`), shDry.stdout);
      assert.ok(fs.existsSync(piFile));

      // Real scripts/uninstall.sh removes managed blocks & deletes pure-managed file, restoring user content verbatim
      const shReal = spawnSync("/bin/sh", [path.join(PKG_ROOT, "scripts", "uninstall.sh")], {
        env,
        encoding: "utf8",
        timeout: 30_000,
      });
      assert.equal(shReal.status, 0, shReal.stderr || shReal.stdout);
      assert.equal(fs.readFileSync(agyFile, "utf8"), agyOrig);
      assert.equal(fs.readFileSync(codexFile, "utf8"), "# Codex Intro\n\n## Section 1\nKeep this section.\n");
      assert.equal(fs.readFileSync(claudeFile, "utf8"), claudeOrig);
      assert.equal(fs.existsSync(piFile), false);

      // Verify scripts/uninstall.sh preserves CRLF, handles inline triple backticks, respects CODEX_HOME/PI_CODING_AGENT_DIR,
      // and survives a non-UTF-8 file in another host without aborting cleanup
      const customCodex = path.join(home, "custom-codex");
      const customPi = path.join(home, "custom-pi");
      fs.mkdirSync(customCodex, { recursive: true });
      fs.mkdirSync(customPi, { recursive: true });
      const customEnv = isolatedEnv(home, {
        LMEMORY_EMBED: "0",
        LMEMORY_NO_MCP: "1",
        CODEX_HOME: customCodex,
        PI_CODING_AGENT_DIR: customPi,
      });
      const crlfOrig = "# Codex CRLF\r\n```git status``` is ok.\r\nKeep CRLF.\r\n";
      fs.writeFileSync(path.join(customCodex, "AGENTS.md"), crlfOrig, "utf8");
      syncGlobalRules(["codex", "pi"], { lang: "zh", env: customEnv });
      // Write non-UTF-8 (GBK) bytes to GEMINI.md and ensure uninstall.sh still cleans customCodex & customPi
      fs.writeFileSync(agyFile, Buffer.from([0xd6, 0xd0, 0xce, 0xc4, 0x0a]));
      const shEdge = spawnSync("/bin/sh", [path.join(PKG_ROOT, "scripts", "uninstall.sh")], {
        env: customEnv,
        encoding: "utf8",
        timeout: 30_000,
      });
      assert.equal(shEdge.status, 0, shEdge.stderr || shEdge.stdout);
      assert.equal(fs.readFileSync(path.join(customCodex, "AGENTS.md"), "utf8"), crlfOrig);
      assert.equal(fs.existsSync(path.join(customPi, "AGENTS.md")), false);

      // macOS case-insensitive symlink (CLAUDE.md -> ~/.codex/agents.md) must not leave dangling link after uninstall.sh
      if (process.platform === "darwin") {
        const symHome = mkRealTemp("lmemory-npx-casesym-");
        try {
          fs.mkdirSync(path.join(symHome, ".codex"), { recursive: true });
          fs.mkdirSync(path.join(symHome, ".claude"), { recursive: true });
          const targetAgents = path.join(symHome, ".codex", "AGENTS.md");
          const lowerRef = path.join(symHome, ".codex", "agents.md");
          const linkClaude = path.join(symHome, ".claude", "CLAUDE.md");
          fs.writeFileSync(targetAgents, `${renderProactiveRuleBlock("zh")}\n`, "utf8");
          fs.symlinkSync(lowerRef, linkClaude);
          const symEnv = isolatedEnv(symHome, { LMEMORY_EMBED: "0", LMEMORY_NO_MCP: "1" });
          const symRes = spawnSync("/bin/sh", [path.join(PKG_ROOT, "scripts", "uninstall.sh")], {
            env: symEnv,
            encoding: "utf8",
            timeout: 30_000,
          });
          assert.equal(symRes.status, 0, symRes.stderr || symRes.stdout);
          assert.ok(fs.existsSync(targetAgents) && fs.existsSync(linkClaude), "case-mismatched symlink must not dangle");
          assert.equal(fs.readFileSync(targetAgents, "utf8"), "");
        } finally {
          fs.rmSync(symHome, { recursive: true, force: true });
        }
      }
    } else {
      removeGlobalRules(["antigravity", "codex", "claude", "pi"], env, false);
      assert.equal(fs.readFileSync(agyFile, "utf8"), agyOrig);
      assert.equal(fs.existsSync(piFile), false);
    }

    // Verify upgraded cursor rule, plugin SKILL.md, and skill/lmemory/SKILL.md cover both project and global scopes
    const cursorRule = fs.readFileSync(path.join(PKG_ROOT, "extras", "cursor", "lmemory.mdc"), "utf8");
    assert.ok(cursorRule.includes('scope="project"') && cursorRule.includes('scope="global"') && cursorRule.includes("lmemory_ask"));
    const pluginSkill = fs.readFileSync(path.join(PKG_ROOT, "plugin", "skills", "lmemory", "SKILL.md"), "utf8");
    assert.ok(pluginSkill.includes('scope: "project"') && pluginSkill.includes('scope: "global"') && pluginSkill.includes("lmemory_ask"));
    const sharedSkill = fs.readFileSync(path.join(PKG_ROOT, "skill", "lmemory", "SKILL.md"), "utf8");
    assert.ok(sharedSkill.includes('scope: "project"') && sharedSkill.includes('scope: "global"'));

    // Verify shared MCP preserves LMEMORY_AUTO_SKILL_SYNC="0" and "1" while rejecting unrelated custom env vars
    const syncCfg = path.join(home, "claude-sync.json");
    const fakeLaunch = {
      useShared: true,
      client: "/usr/local/share/lmemory-shared/shared.py",
      native: { command: "/usr/local/bin/lmemory", args: ["--vault", path.join(home, "vault"), "mcp"] },
      previous: "",
      env: { HOME: home },
    };
    const fakeState = path.join(home, "state");
    for (const val of ["0", "1"]) {
      fs.writeFileSync(syncCfg, JSON.stringify({
        mcpServers: { lmemory: { command: fakeLaunch.client, args: [], env: { LMEMORY_STATE_DIR: fakeState, LMEMORY_AUTO_SKILL_SYNC: val } } },
      }));
      const r = upsertJsonMcp(syncCfg, fakeLaunch, fakeState, false);
      assert.equal(r.status, "ok");
      assert.equal(JSON.parse(fs.readFileSync(syncCfg, "utf8")).mcpServers.lmemory.env.LMEMORY_AUTO_SKILL_SYNC, val);
    }
    fs.writeFileSync(syncCfg, JSON.stringify({
      mcpServers: { lmemory: { command: fakeLaunch.client, args: [], env: { LMEMORY_STATE_DIR: fakeState, LMEMORY_AUTO_SKILL_SYNC: "custom" } } },
    }));
    assert.throws(() => upsertJsonMcp(syncCfg, fakeLaunch, fakeState, false), /custom environment/);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});
