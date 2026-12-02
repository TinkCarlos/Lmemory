import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { PKG_ROOT, detectHosts, inferKeyPair, mergeKeysEnv, parseArgs } from "../bin/lmemory-install.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.resolve(HERE, "..", "bin", "lmemory-install.mjs");
const RUST_BIN = path.resolve(HERE, "..", "target", "release", process.platform === "win32" ? "lmemory.exe" : "lmemory");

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

test("parseArgs and inferKeyPair handle flags and key formats", () => {
  const opts = parseArgs(["--apps", "pi,agy,claude-code", "--import", "distill", "--distill-max", "5", "--yes"]);
  assert.deepEqual(opts.apps, ["pi", "antigravity", "claude"]);
  assert.equal(opts.importMode, "distill");
  assert.equal(opts.distillMax, 5);
  assert.equal(opts.yes, true);

  assert.deepEqual(inferKeyPair("DEEPSEEK_API_KEY=sk-abc"), ["DEEPSEEK_API_KEY", "sk-abc"]);
  assert.deepEqual(inferKeyPair("sk-ant-api03-xyz"), ["ANTHROPIC_API_KEY", "sk-ant-api03-xyz"]);
  assert.deepEqual(inferKeyPair("AIzaSyTest123"), ["GEMINI_API_KEY", "AIzaSyTest123"]);
});

test("non-interactive --yes installs all 5 hosts, backs up configs, initializes vault, and imports Pi history", () => {
  assert.ok(fs.existsSync(RUST_BIN), "target/release/lmemory must exist for E2E test");
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "lmemory-npx-yes-"));
  try {
    seedHostDirs(home);
    const vault = path.join(home, "vault");
    const env = isolatedEnv(home);
    const detected = detectHosts(env);
    assert.equal(detected.filter((d) => d.detected).length, 5);

    const res = spawnSync(
      process.execPath,
      [CLI_PATH, "--yes", "--apps", "pi,codex,antigravity,claude,cursor", "--vault", vault, "--import", "all", "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env, encoding: "utf8", timeout: 60_000 }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.ok(res.stdout.includes('"status": "done"'), res.stdout);
    assert.ok(res.stdout.includes('"pages": 1'), res.stdout);

    // Backups created & unrelated entries preserved
    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.ok(piMcp.mcpServers.other && piMcp.mcpServers.lmemory);
    assert.ok(fs.existsSync(path.join(home, ".pi", "agent", "mcp.json.lmemory-bak")));

    const codexToml = fs.readFileSync(path.join(home, ".codex", "config.toml"), "utf8");
    assert.ok(codexToml.includes("[mcp_servers.other]") && codexToml.includes("[mcp_servers.lmemory]"));
    const codexHooks = JSON.parse(fs.readFileSync(path.join(home, ".codex", "hooks.json"), "utf8"));
    assert.ok(codexHooks.hooks?.SessionStart && codexHooks.hooks?.Stop);

    const agyMcp = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "mcp_config.json"), "utf8"));
    assert.ok(agyMcp.mcpServers.codegraph && agyMcp.mcpServers.lmemory);
    const agyHooks = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "hooks.json"), "utf8"));
    assert.ok(agyHooks.lmemory?.SessionStart && agyHooks.lmemory?.PreInvocation && agyHooks.lmemory?.Stop);
    assert.ok(!JSON.stringify(agyHooks).includes("_npx"));

    const claudeJson = JSON.parse(fs.readFileSync(path.join(home, ".claude.json"), "utf8"));
    assert.ok(claudeJson.mcpServers.other && claudeJson.mcpServers.lmemory);

    const cursorHooks = JSON.parse(fs.readFileSync(path.join(home, ".cursor", "hooks.json"), "utf8"));
    assert.equal(cursorHooks.version, 1);
    assert.ok(cursorHooks.hooks?.sessionStart && cursorHooks.hooks?.stop);
    assert.ok(fs.existsSync(path.join(home, ".cursor", "rules", "lmemory.mdc")));

    // Vault & Pi excerpt check
    assert.ok(fs.existsSync(path.join(vault, "Agent第二大脑.md")));
    const excerpts = fs.readdirSync(path.join(vault, "05 时间日志", "会话摘录"));
    assert.equal(excerpts.length, 1);
    assert.ok(excerpts[0].startsWith("2026-08-06｜"));

    // Doctor check in output
    assert.ok(res.stdout.includes("Antigravity") && res.stdout.includes("Pi"), res.stdout);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("interactive piped-stdin flow wires only chosen subset and custom vault", () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "lmemory-npx-pipe-"));
  try {
    seedHostDirs(home);
    const customVault = path.join(home, "custom-brain");
    const env = isolatedEnv(home);
    // Prompts: 1) hosts "1,3" (pi, antigravity), 2) vault path, 3) import mode "1" (all local)
    const stdinInput = `1,3\n${customVault}\n1\n`;
    const res = spawnSync(
      process.execPath,
      [CLI_PATH, "--rust-bin", RUST_BIN, "--lang", "zh"],
      { env, input: stdinInput, encoding: "utf8", timeout: 60_000 }
    );
    assert.equal(res.status, 0, res.stderr || res.stdout);
    assert.ok(fs.existsSync(path.join(customVault, "Agent第二大脑.md")));
    assert.equal(fs.readdirSync(path.join(customVault, "05 时间日志", "会话摘录")).length, 1);

    // Only pi and antigravity wired; cursor & claude untouched
    const piMcp = JSON.parse(fs.readFileSync(path.join(home, ".pi", "agent", "mcp.json"), "utf8"));
    assert.ok(piMcp.mcpServers.lmemory);
    const agyMcp = JSON.parse(fs.readFileSync(path.join(home, ".gemini", "config", "mcp_config.json"), "utf8"));
    assert.ok(agyMcp.mcpServers.lmemory);
    const claudeJson = JSON.parse(fs.readFileSync(path.join(home, ".claude.json"), "utf8"));
    assert.equal(claudeJson.mcpServers.lmemory, undefined);
    const cursorMcp = JSON.parse(fs.readFileSync(path.join(home, ".cursor", "mcp.json"), "utf8"));
    assert.equal(cursorMcp.mcpServers.lmemory, undefined);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});

test("symlink npx invocation works and mergeKeysEnv preserves existing keys with 0o600", () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "lmemory-npx-link-"));
  try {
    seedHostDirs(home);
    const binDir = path.join(home, "fake-npx-bin");
    fs.mkdirSync(binDir, { recursive: true });
    const link = path.join(binDir, "dsh-lmemory");
    fs.symlinkSync(CLI_PATH, link);

    const env = isolatedEnv(home);
    const dry = spawnSync(link, ["--yes", "--dry-run", "--apps", "pi", "--no-download"], {
      env,
      encoding: "utf8",
      timeout: 30_000,
    });
    assert.equal(dry.status, 0, dry.stderr || dry.stdout);
    assert.ok(dry.stdout.includes('"status": "dry-run"'), dry.stdout);
    // Dry-run must not write vault or mcp.json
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

    // Interactive piped distill + API key strategy must save 0o600 key without echoing secret
    const pipeApiHome = fs.mkdtempSync(path.join(os.tmpdir(), "lmemory-npx-api-"));
    try {
      seedHostDirs(pipeApiHome);
      const apiVault = path.join(pipeApiHome, "vault");
      const apiEnv = isolatedEnv(pipeApiHome);
      // 1) hosts: "1" (pi), 2) vault: apiVault, 3) import: "2" (distill), 4) max: "0", 5) model: "3" (api), 6) key
      const stdinApi = `1\n${apiVault}\n2\n0\n3\nDEEPSEEK_API_KEY=sk-secret-never-echo-999\n`;
      const apiRes = spawnSync(
        process.execPath,
        [CLI_PATH, "--rust-bin", RUST_BIN, "--lang", "zh"],
        { env: apiEnv, input: stdinApi, encoding: "utf8", timeout: 60_000 }
      );
      assert.equal(apiRes.status, 0, apiRes.stderr || apiRes.stdout);
      assert.ok(!apiRes.stdout.includes("sk-secret-never-echo-999"), "API key must never be echoed");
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
