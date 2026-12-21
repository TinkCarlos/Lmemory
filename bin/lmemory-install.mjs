#!/usr/bin/env node
/**
 * Zero-dependency interactive npx installer for Lmemory.
 * Supports multi-selecting coding agents (Pi, Codex, Antigravity, Claude Code, Cursor),
 * vault initialization, native Rust binary resolution/download with SHA-256 verification,
 * non-destructive host config wiring with backups, full-history import, and model strategy setup.
 */

import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import readline from "node:readline/promises";
import { fileURLToPath } from "node:url";

const SELF_REAL = fs.realpathSync(fileURLToPath(import.meta.url));
export const PKG_ROOT = path.resolve(path.dirname(SELF_REAL), "..");
const REPO_SLUG = "TinkCarlos/Lmemory";
const HISTORY_ONLY = new Set(["opencode", "gemini-cli"]);
const API_SELECTOR = /^api:[A-Z][A-Z0-9_]*_API_KEY$/;

const KNOWN_KEY_VARS = new Map([
  ["deepseek", "DEEPSEEK_API_KEY"],
  ["openai", "OPENAI_API_KEY"],
  ["anthropic", "ANTHROPIC_API_KEY"],
  ["claude", "ANTHROPIC_API_KEY"],
  ["gemini", "GEMINI_API_KEY"],
  ["google", "GEMINI_API_KEY"],
  ["openrouter", "OPENROUTER_API_KEY"],
  ["xai", "XAI_API_KEY"],
  ["grok", "XAI_API_KEY"],
  ["moonshot", "MOONSHOT_API_KEY"],
  ["kimi", "MOONSHOT_API_KEY"],
  ["qwen", "DASHSCOPE_API_KEY"],
  ["dashscope", "DASHSCOPE_API_KEY"],
  ["zhipu", "ZHIPUAI_API_KEY"],
  ["glm", "ZHIPUAI_API_KEY"],
]);

const I18N = {
  zh: {
    banner: "Lmemory 交互式安装向导",
    selectHostsTitle: "请选择要接入的 Agent 工具（↑/↓ 移动，空格勾选，a 全选，回车确认）",
    selectHostsPipeHint: "请输入序号（逗号分隔，如 1,3，输入 all 全选，直接回车使用默认已检测项）：",
    noHostsSelected: "未选择任何 Agent 工具，已取消操作。",
    vaultAutoNote: "记忆库目录（自动创建）",
    vaultExplicitNote: "记忆库目录（已指定）",
    vaultReusedNote: "记忆库目录（沿用已有）",
    importTitle: "请选择历史对话初始化方式：",
    importChoices: [
      "全量导入所选工具的历史对话，仅在本地处理，关闭模型提炼",
      "全量导入，授权后台分批向模型发送所选渠道的历史和后续对话进行提炼",
      "跳过历史，保留已有授权（首次安装仅从现在起本地采集）",
    ],
    distillMaxPrompt: "后台每批最多提炼多少个会话日（0 表示不限）",
    queueNote: "将后台分批提炼已授权的历史和后续对话，可能消耗模型额度。",
    historyOnly: "仅导入历史，不配置 MCP 或钩子",
    modelTitle: "请选择提炼使用的大模型策略：",
    modelChoices: [
      "优先匹配来源工具，允许回退至其他已配置的 CLI 或 API",
      "指定单一宿主机 CLI 统一提炼",
      "配置独立 API Key（写入 ~/.dsh-lmemory-keys.env，chmod 600）",
    ],
    cliSelectTitle: "请选择要固定使用的宿主机 CLI：",
    apiKeyPrompt: "请输入 API Key（格式如 DEEPSEEK_API_KEY=sk-...，或直接粘贴 key 值）",
    apiProviderPrompt: "无法从前缀自动识别服务商，请输入变量名（如 DEEPSEEK_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY）",
    dryRunNote: "[dry-run] 预演模式：不会修改任何文件。",
    doneTitle: "安装结果",
    stepSkill: "同步本地技能文件",
    stepEngine: "解析运行引擎",
    stepVault: "初始化记忆库与跨端软链",
    stepHosts: "写入宿主 MCP / Hooks 配置",
    stepImport: "导入并处理历史对话",
    stepRebuild: "重建本地检索索引",
    stepDoctor: "运行环境自检",
  },
  en: {
    banner: "Lmemory Interactive Setup",
    selectHostsTitle: "Select agent tools to connect (↑/↓ move, Space toggle, a all, Enter confirm)",
    selectHostsPipeHint: "Enter numbers (comma-separated, e.g. 1,3, 'all', or Enter for detected defaults):",
    noHostsSelected: "No agent tools selected; cancelled.",
    vaultAutoNote: "Memory vault (auto-created)",
    vaultExplicitNote: "Memory vault (specified)",
    vaultReusedNote: "Memory vault (existing, reused)",
    importTitle: "How would you like to initialize conversation history?",
    importChoices: [
      "Import selected tools' full history locally and turn off model distillation",
      "Import full history and allow background model processing of selected tools' past and future sessions",
      "Skip history and keep existing consent (new installs start local capture now)",
    ],
    distillMaxPrompt: "Session days per background batch (0 = unlimited)",
    queueNote: "Background distillation of authorized history and future conversations may consume model quota.",
    historyOnly: "history only, no MCP or hooks",
    modelTitle: "Choose model strategy for distillation:",
    modelChoices: [
      "Prefer the source tool and allow fallback to other configured CLIs or APIs",
      "Pin a single host CLI for all sessions",
      "Configure an API key (saved chmod 600 to ~/.dsh-lmemory-keys.env)",
    ],
    cliSelectTitle: "Choose the host CLI to pin:",
    apiKeyPrompt: "Enter API key (e.g. DEEPSEEK_API_KEY=sk-... or raw key value)",
    apiProviderPrompt: "Could not infer provider from prefix; enter env var name (e.g. DEEPSEEK_API_KEY)",
    dryRunNote: "[dry-run] Preview mode: no files will be modified.",
    doneTitle: "Setup result",
    stepSkill: "Syncing local skill files",
    stepEngine: "Resolving runtime engine",
    stepVault: "Initializing memory vault & links",
    stepHosts: "Writing host MCP / Hooks configs",
    stepImport: "Importing & processing history",
    stepRebuild: "Rebuilding recall index",
    stepDoctor: "Running health check",
  },
};

function readPkgVersion() {
  try {
    return JSON.parse(fs.readFileSync(path.join(PKG_ROOT, "package.json"), "utf8")).version || "2.2.0";
  } catch {
    return "2.2.0";
  }
}

export function expandTilde(raw, env = process.env) {
  const s = String(raw || "").trim();
  if (!s) return "";
  const home = env.HOME || env.USERPROFILE || os.homedir();
  if (s === "~") return home;
  if (s.startsWith("~/") || s.startsWith("~\\")) return path.join(home, s.slice(2));
  return s;
}

function getHome(env = process.env) {
  return env.HOME || env.USERPROFILE || os.homedir();
}

function detectLang(explicitLang, env = process.env) {
  if (explicitLang === "zh" || explicitLang === "en") return explicitLang;
  const raw = (env.LC_ALL || env.LC_MESSAGES || env.LANG || "").trim().toLowerCase();
  return raw.startsWith("zh") ? "zh" : "en";
}

function normalizeHostId(raw) {
  const s = String(raw || "").trim().toLowerCase();
  if (s === "agy" || s === "antigravity") return "antigravity";
  if (s === "claude" || s === "claude-code" || s === "claude_code") return "claude";
  if (s === "gemini" || s === "gemini_cli") return "gemini-cli";
  if (s === "open-code") return "opencode";
  if (s === "codex" || s === "cursor" || s === "pi" || HISTORY_ONLY.has(s)) return s;
  return "";
}

function batchSize(value) {
  if (!/^\d+$/.test(value) || !Number.isSafeInteger(Number(value))) {
    throw new Error("--distill-max requires a nonnegative integer");
  }
  return Number(value);
}

export function parseArgs(argv) {
  const opts = {
    apps: null,
    vault: "",
    importMode: "",
    distillMax: 10,
    modelMode: "",
    cli: "",
    apiKey: "",
    rustBin: "",
    noDownload: false,
    noGlobalRules: false,
    dryRun: false,
    yes: false,
    lang: "auto",
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const eq = argv[i].indexOf("=");
    const a = eq < 0 ? argv[i] : argv[i].slice(0, eq);
    let inline = eq < 0 ? undefined : argv[i].slice(eq + 1);
    const next = () => {
      if (inline !== undefined) {
        const value = inline;
        inline = undefined;
        if (!value) throw new Error(`Missing value for ${a}`);
        return value;
      }
      if (i + 1 >= argv.length || argv[i + 1].startsWith("--")) throw new Error(`Missing value for ${a}`);
      return argv[++i];
    };
    if (a === "-h" || a === "--help") opts.help = true;
    else if (a === "--shared") opts.shared = true;
    else if (a === "-y" || a === "--yes") opts.yes = true;
    else if (a === "--dry-run") opts.dryRun = true;
    else if (a === "--no-download") opts.noDownload = true;
    else if (a === "--no-import") opts.noImport = true;
    else if (a === "--no-global-rules") opts.noGlobalRules = true;
    else if (a === "--apps" || a === "--agents") {
      opts.apps = [...new Set(next().split(",").map(normalizeHostId))];
      if (opts.apps.includes("")) throw new Error("Unknown or empty agent in --apps");
    } else if (a === "--vault") opts.vault = next().trim();
    else if (a === "--import") opts.importMode = next().toLowerCase();
    else if (a === "--import-all") opts.importMode = "all";
    else if (a === "--distill-max") opts.distillMax = batchSize(next());
    else if (a === "--model-mode") opts.modelMode = next().toLowerCase();
    else if (a === "--cli" || a === "--api-key") {
      const value = next().trim();
      if (!value) throw new Error(`Missing value for ${a}`);
      if (a === "--cli") opts.cli = value;
      else opts.apiKey = value;
    } else if (a === "--rust-bin") opts.rustBin = next().trim();
    else if (a === "--lang") opts.lang = next().toLowerCase();
    else if (a !== "--") throw new Error("Unknown installer option. See --help.");
    if (inline !== undefined) throw new Error("Unexpected option value. See --help.");
  }
  return opts;
}

function whichSync(binName, env = process.env) {
  const pathEnv = env.PATH || "";
  const exts = process.platform === "win32" ? [".exe", ".cmd", ".bat", ""] : [""];
  for (const dir of pathEnv.split(path.delimiter)) {
    if (!dir) continue;
    for (const ext of exts) {
      const full = path.join(dir, `${binName}${ext}`);
      try {
        fs.accessSync(full, fs.constants.X_OK);
        if (fs.statSync(full).isFile()) return full;
      } catch {
        // continue
      }
    }
  }
  return null;
}

function readJsonSafe(filePath) {
  try {
    if (!fs.existsSync(filePath)) return {};
    const txt = fs.readFileSync(filePath, "utf8").trim();
    if (!txt) return {};
    const parsed = JSON.parse(txt);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function backupOnce(filePath, dryRun) {
  if (dryRun || !fs.existsSync(filePath)) return;
  const bak = `${filePath}.lmemory-bak`;
  if (!fs.existsSync(bak)) {
    fs.copyFileSync(filePath, bak);
  }
}

let pendingConfig;

function writeAtomic(filePath, content) {
  if (pendingConfig) {
    const original = fs.existsSync(filePath) ? fs.readFileSync(filePath) : null;
    pendingConfig.set(filePath, { original, content });
    return;
  }
  const existingMode = (() => {
    try {
      return fs.statSync(filePath).mode & 0o777;
    } catch {
      return 0o600;
    }
  })();
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  const tmp = path.join(path.dirname(filePath), `.${path.basename(filePath)}.tmp-${process.pid}`);
  fs.writeFileSync(tmp, content, {encoding: "utf8", mode: existingMode, flag: "wx"});
  try {
    if (process.platform !== "win32") fs.chmodSync(tmp, existingMode);
    fs.renameSync(tmp, filePath);
  } finally {
    fs.rmSync(tmp, {force: true});
  }
}

// Plan all client writes synchronously before publishing the new vault pointer.
function configureHosts(plan) {
  const changes = new Map();
  const applied = [];
  let result;
  pendingConfig = changes;
  try {
    result = plan();
  } finally {
    pendingConfig = undefined;
  }
  try {
    for (const [file, {original, content}] of changes) {
      if (original === null ? fs.existsSync(file) : !original.equals(fs.readFileSync(file))) {
        throw new Error(`Configuration changed during setup: ${file}`);
      }
      writeAtomic(file, content);
      applied.push(file);
    }
  } catch (error) {
    for (const file of applied.reverse()) {
      const {original, content} = changes.get(file);
      try {
        if (fs.readFileSync(file, "utf8") !== content) throw new Error("concurrent change");
        if (original === null) fs.unlinkSync(file);
        else writeAtomic(file, original);
      } catch (rollback) {
        console.error(`Could not recover ${file}: ${rollback.message}`);
      }
    }
    throw error;
  }
  return result;
}

function isOursMcpEntry(entry, env) {
  if (!entry || typeof entry !== "object") return false;
  const base = path.posix.basename(String(entry.command || "").replace(/\\/g, "/")).toLowerCase();
  const args = entry.args;
  if (!Array.isArray(args)) return false;
  if (/^python(?:[23](?:\.\d+)?)?(?:\.exe)?$/.test(base)) {
    const roots = [hostPaths(getHome(env), env).skillHome, path.join(getHome(env), ".agents/skills/lmemory-obsidian"),
      path.join(PKG_ROOT, "skill/lmemory")];
    return roots.some((root) => args[0] === path.join(root, "scripts/mcp_server.py")) &&
      (args.length === 1 || (args.length === 3 && args[1] === "--vault"));
  }
  const home = getHome(env);
  const exe = process.platform === "win32" ? "lmemory.exe" : "lmemory";
  const managed = [path.join(home, ".local/share/lmemory/bin", exe), path.join(home, ".local/bin", exe),
    path.join(PKG_ROOT, "target/release", exe)];
  return managed.includes(entry.command) &&
    ((args.length === 1 && args[0] === "mcp") ||
      (args.length === 3 && ((args[0] === "--vault" && args[2] === "mcp") || (args[0] === "mcp" && args[1] === "--vault"))));
}

function hostConfig(data, env, context) {
  const py = process.platform === "win32" ? "python" : "python3";
  const result = spawnSync(py, ["-B", path.join(PKG_ROOT, "scripts/host_config.py")], {
    env: {...env, PYTHONUTF8: "1"}, encoding: "utf8", timeout: 15000, input: JSON.stringify(data),
  });
  if (result.status !== 0) {
    const reason = result.stderr?.trim().split("\n").pop() || result.error?.message || "Python unavailable";
    throw new Error(`${context}: could not verify host settings (${reason})`);
  }
  return result.stdout;
}

function ownedHooks(groups, agent, engine, vault) {
  const hooks = Object.values(groups).filter(Array.isArray).flat()
    .flatMap((item) => agent === "codex" && Array.isArray(item?.hooks) ? item.hooks : [item])
    .map((hook) => hook?.command).filter((cmd) => typeof cmd === "string" && cmd.includes("lmemory"));
  const data = {hooks, agent, vault, state: engine.stateDir, previous: engine.previous};
  return new Set(hooks.length ? JSON.parse(hostConfig(data, engine.env, agent)) : []);
}

function hostPaths(home, env = process.env) {
  const piDir = expandTilde(env.PI_CODING_AGENT_DIR || path.join(home, ".pi", "agent"), env);
  const codexDir = expandTilde(env.CODEX_HOME || path.join(home, ".codex"), env);
  const agyRootDir = path.join(home, ".gemini");
  const agyDir = path.join(agyRootDir, "config");
  const t3Dir = expandTilde(env.T3_DATA_DIR || path.join(home, ".t3"), env);
  const cursorDir = path.join(home, ".cursor");
  const claudeDir = path.join(home, ".claude");
  const claudeJson = path.join(home, ".claude.json");
  const skillHome = expandTilde(env.LMEMORY_SKILL_HOME || path.join(home, ".agents", "skills", "lmemory"), env);
  const stateDir = expandTilde(env.LMEMORY_STATE_DIR || path.join(home, ".local", "state", "lmemory"), env);
  const xdgCfg = expandTilde(env.XDG_CONFIG_HOME || path.join(home, ".config"), env);
  const vaultFile = expandTilde(env.LMEMORY_VAULT_FILE || path.join(xdgCfg, "lmemory", "vault"), env);
  const keysEnv = expandTilde(
    env.LMEMORY_KEYS_ENV ||
      (fs.existsSync(path.join(home, ".lmemory-keys.env"))
        ? path.join(home, ".lmemory-keys.env")
        : path.join(home, ".dsh-lmemory-keys.env")),
    env
  );
  return {
    piDir,
    codexDir,
    agyRootDir,
    agyDir,
    t3Dir,
    cursorDir,
    claudeDir,
    claudeJson,
    skillHome,
    stateDir,
    vaultFile,
    keysEnv,
  };
}

function codexDirLooksUsed(codexDir) {
  try {
    if (!fs.statSync(codexDir).isDirectory()) return false;
    const entries = fs.readdirSync(codexDir).filter((n) => n !== ".DS_Store");
    return entries.length > 0 && !(entries.length === 1 && entries[0] === "tmp");
  } catch {
    return false;
  }
}

export function detectHosts(env = process.env) {
  const home = getHome(env);
  const p = hostPaths(home, env);
  const opencodeDb = expandTilde(env.LMEMORY_OPENCODE_DB ??
    path.join(env.XDG_DATA_HOME || path.join(home, ".local/share"), "opencode/opencode.db"), env);
  const geminiRoots = env.LMEMORY_GEMINI_TMP !== undefined ? [expandTilde(env.LMEMORY_GEMINI_TMP, env)].filter(Boolean)
    : [path.join(home, ".gemini/tmp"), path.join(home, ".cache/.gemini/tmp")];
  const hasGemini = (geminiRoots.length > 0 && Boolean(whichSync("gemini", env))) || geminiRoots.some((root) => {
    try {
      return fs.readdirSync(root, {withFileTypes: true}).some((entry) =>
        entry.isDirectory() && fs.existsSync(path.join(root, entry.name, "chats")));
    } catch (error) {
      if (error.code === "ENOENT") return false;
      throw error;
    }
  });
  const hasAgy =
    fs.existsSync(p.agyDir) ||
    fs.existsSync(path.join(home, ".gemini", "antigravity")) ||
    Boolean(whichSync("agy", env));
  const hasPi = fs.existsSync(p.piDir) || Boolean(whichSync("pi", env));
  const hasCodex = codexDirLooksUsed(p.codexDir) || Boolean(whichSync("codex", env));
  const hasClaude =
    fs.existsSync(p.claudeDir) || fs.existsSync(p.claudeJson) || Boolean(whichSync("claude", env));
  const hasCursor =
    fs.existsSync(p.cursorDir) ||
    fs.existsSync(path.join(home, "Library", "Application Support", "Cursor")) ||
    Boolean(whichSync("cursor-agent", env));

  return [
    {
      id: "pi",
      label: "Pi",
      detected: hasPi,
      wired: Boolean(readJsonSafe(path.join(p.piDir, "mcp.json"))?.mcpServers?.lmemory),
    },
    {
      id: "codex",
      label: "Codex",
      detected: hasCodex,
      wired: (() => {
        try {
          return fs.readFileSync(path.join(p.codexDir, "config.toml"), "utf8").includes("[mcp_servers.lmemory]");
        } catch {
          return false;
        }
      })(),
    },
    {
      id: "antigravity",
      label: "Antigravity",
      detected: hasAgy,
      wired: Boolean(readJsonSafe(path.join(p.agyDir, "mcp_config.json"))?.mcpServers?.lmemory),
    },
    {
      id: "claude",
      label: "Claude Code",
      detected: hasClaude,
      wired: Boolean(readJsonSafe(p.claudeJson)?.mcpServers?.lmemory),
    },
    {
      id: "cursor",
      label: "Cursor",
      detected: hasCursor,
      wired: Boolean(readJsonSafe(path.join(p.cursorDir, "mcp.json"))?.mcpServers?.lmemory),
    },
    { id: "opencode", label: "OpenCode", wired: false,
      detected: Boolean(opencodeDb) && (fs.existsSync(opencodeDb) || Boolean(whichSync("opencode", env))) },
    { id: "gemini-cli", label: "Gemini CLI", wired: false, detected: hasGemini },
  ];
}

export function detectModelLanes(env = process.env) {
  const cliChecks = [
    { id: "pi", label: "pi", bin: whichSync("pi", env) },
    { id: "agy", label: "agy (Antigravity)", bin: whichSync("agy", env) },
    { id: "codex", label: "codex", bin: whichSync("codex", env) },
    { id: "claude", label: "claude", bin: whichSync("claude", env) },
  ];
  return cliChecks.filter((c) => Boolean(c.bin));
}

export function hostVaultPath(hostId, env = process.env) {
  const home = getHome(env);
  const p = hostPaths(home, env);
  const rootMap = {
    pi: p.piDir,
    opencode: p.piDir,
    "gemini-cli": p.piDir,
    codex: p.codexDir,
    antigravity: p.agyRootDir,
    claude: p.claudeDir,
    cursor: p.cursorDir,
  };
  const root = rootMap[normalizeHostId(hostId)];
  return root ? path.resolve(root, "lmemory") : path.resolve(home, ".lmemory");
}

// Resolve the existing prefix too, so dry-runs see directory aliases before new folders exist.
function physicalPath(dir) {
  try {
    return fs.realpathSync(dir);
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
    if (fs.lstatSync(dir, { throwIfNoEntry: false })?.isSymbolicLink()) {
      throw new Error(`Cannot access the target of the vault symlink: ${dir}`, { cause: error });
    }
    const parent = path.dirname(dir);
    if (parent === dir) throw error;
    return path.join(physicalPath(parent), path.basename(dir));
  }
}

/** The vault this machine already uses (recorded in the vault file), or "" when absent or stale. */
function existingVaultPath(env = process.env) {
  const p = hostPaths(getHome(env), env);
  try {
    if (!fs.existsSync(p.vaultFile)) return "";
    const first = fs.readFileSync(p.vaultFile, "utf8").split(/\r?\n/)[0]?.trim();
    if (!first) return "";
    const dir = path.resolve(expandTilde(first, env));
    return fs.statSync(dir).isDirectory() && fs.readdirSync(dir).some((n) => n !== ".DS_Store") ? fs.realpathSync(dir) : "";
  } catch {
    return "";
  }
}

/**
 * Determine the primary vault path and any secondary host-root symlinks.
 * Priority: --vault > LMEMORY_VAULT > the vault this machine already uses (reinstall/upgrade keeps
 * it, no new empty vault) > a fresh install, which puts the real vault in the first selected tool's
 * root and shares it with the remaining selected tools via symlinks.
 */
export function resolveVaultPlan(selectedHosts, opts = {}, env = process.env) {
  const hosts = [...new Set((selectedHosts || []).map(normalizeHostId).filter((id) => id && !HISTORY_ONLY.has(id)))];
  const explicitRaw = String(opts.vault || "").trim() || String(env.LMEMORY_VAULT || "").trim();
  if (explicitRaw) {
    return {
      vaultDir: physicalPath(path.resolve(expandTilde(explicitRaw, env))),
      explicit: true,
      reused: false,
      primaryHost: hosts[0] || "",
      linkTargets: [],
    };
  }
  const existing = existingVaultPath(env);
  if (existing) {
    return { vaultDir: existing, explicit: false, reused: true, primaryHost: hosts[0] || "", linkTargets: [] };
  }
  const primaryHost = hosts[0] || "pi";
  const vaultDir = physicalPath(hostVaultPath(primaryHost, env));
  const seenPaths = new Set([vaultDir]);
  const linkTargets = [];
  for (const host of hosts.slice(1)) {
    const linkPath = hostVaultPath(host, env);
    if (!seenPaths.has(linkPath)) {
      seenPaths.add(linkPath);
      linkTargets.push({ host, path: linkPath });
    }
  }
  return { vaultDir, explicit: false, reused: false, primaryHost, linkTargets };
}

/**
 * Create a cross-host directory symlink from linkPath -> targetVault without
 * ever deleting non-empty user directories or creating symlink cycles.
 */
export function ensureVaultLink(targetVault, linkPath, dryRun = false) {
  const target = physicalPath(path.resolve(targetVault));
  const link = path.resolve(linkPath);
  const result = (status) => ({ path: link, target, status });
  const type = process.platform === "win32" ? "junction" : "dir";
  try {
    // Resolve the parent, not the last component: the entry itself is what we may replace.
    const entry = path.join(physicalPath(path.dirname(link)), path.basename(link));
    const relative = path.relative(target, entry);
    if (!relative) return result("primary");
    const inside = (rel) => rel !== ".." && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel);
    if (inside(relative) || inside(path.relative(entry, target))) return result("skipped-circular-link");

    const st = fs.lstatSync(link, { throwIfNoEntry: false });
    if (st?.isSymbolicLink()) {
      if (fs.existsSync(link) && fs.realpathSync(link) === target) return result("linked");
      if (dryRun) return result("would-link");

      // Rename commits the replacement in one operation. A failed replacement leaves the old link.
      const tmp = path.join(path.dirname(link), `.lmemory-link-${crypto.randomUUID()}`);
      fs.symlinkSync(target, tmp, type);
      try {
        fs.renameSync(tmp, link);
      } catch (error) {
        fs.unlinkSync(tmp);
        throw error;
      }
      return result("linked");
    }
    if (st && !st.isDirectory()) return result("skipped-existing-file");
    if (dryRun) return result(st && fs.readdirSync(link).length ? "skipped-existing-dir" : "would-link");
    if (st) {
      // Let the filesystem check emptiness at removal, including files arriving during installation.
      try {
        fs.rmdirSync(link);
      } catch (error) {
        if (error.code === "ENOTEMPTY" || error.code === "EEXIST") return result("skipped-existing-dir");
        throw error;
      }
    }
    fs.mkdirSync(path.dirname(link), { recursive: true });
    fs.symlinkSync(target, link, type);
    return result("linked");
  } catch {
    return result("fallback-shared-path");
  }
}

function copyDirMissingOnly(src, dst) {
  const added = [];
  fs.mkdirSync(dst, { recursive: true });
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    if (entry.name === ".obsidian" || entry.name === ".DS_Store") continue;
    const s = path.join(src, entry.name);
    const d = path.join(dst, entry.name);
    if (entry.isDirectory()) {
      added.push(...copyDirMissingOnly(s, d));
    } else if (!fs.existsSync(d)) {
      fs.mkdirSync(path.dirname(d), { recursive: true });
      fs.copyFileSync(s, d);
      added.push(d);
    }
  }
  return added;
}

function copyDirOverwriteKeepingAliases(src, dst) {
  const kept = new Map();
  const keepNames = ["canonical_sources.psv", "canonical_alias_ledger.jsonl"];
  const scriptsDst = path.join(dst, "scripts");
  if (fs.existsSync(scriptsDst)) {
    for (const f of fs.readdirSync(scriptsDst)) {
      if (keepNames.includes(f) || /^canonical_sources\..+\.json$/.test(f)) {
        const fp = path.join(scriptsDst, f);
        try {
          if (fs.lstatSync(fp).isFile()) kept.set(f, fs.readFileSync(fp));
        } catch {
          // ignore
        }
      }
    }
  }
  fs.rmSync(dst, { recursive: true, force: true });
  const copyRec = (from, to) => {
    fs.mkdirSync(to, { recursive: true });
    for (const ent of fs.readdirSync(from, { withFileTypes: true })) {
      if (ent.name === "__pycache__" || ent.name === ".DS_Store") continue;
      const a = path.join(from, ent.name);
      const b = path.join(to, ent.name);
      if (ent.isDirectory()) copyRec(a, b);
      else {
        fs.copyFileSync(a, b);
        if (ent.name.endsWith(".sh") || ent.name.endsWith(".py")) {
          try {
            fs.chmodSync(b, 0o755);
          } catch {
            // ignore on Windows
          }
        }
      }
    }
  };
  copyRec(src, dst);
  for (const [name, buf] of kept.entries()) {
    fs.writeFileSync(path.join(dst, "scripts", name), buf);
  }
}

export function initVault(vaultDir, lang, env = process.env, dryRun = false, seedTemplate = true, record = true) {
  const home = getHome(env);
  const p = hostPaths(home, env);
  const tmpl = path.join(PKG_ROOT, lang === "zh" ? "template-zh" : "template");
  const added = [];
  if (!dryRun) {
    const srcTmpl = fs.existsSync(tmpl) ? tmpl : path.join(PKG_ROOT, "template");
    if (!seedTemplate) {
      // An existing vault already has its own pages; never seed template files into it.
      fs.mkdirSync(vaultDir, { recursive: true });
    } else if (fs.existsSync(srcTmpl)) {
      added.push(...copyDirMissingOnly(srcTmpl, vaultDir));
    } else {
      fs.mkdirSync(vaultDir, { recursive: true });
    }
    const zonesCfg = path.join(vaultDir, "lmemory-zones.psv");
    if (seedTemplate && !fs.existsSync(zonesCfg) && lang === "en") {
      const enZones = path.join(PKG_ROOT, "skill", "lmemory", "scripts", "zones_en.psv");
      if (fs.existsSync(enZones)) fs.copyFileSync(enZones, zonesCfg);
    }
    if (record) recordVault(p.vaultFile, vaultDir);
  }
  return { vaultDir, addedCount: added.length, vaultFile: p.vaultFile };
}

function recordVault(file, vaultDir) {
  const current = fs.existsSync(file) ? fs.readFileSync(file, "utf8").split(/\r?\n/)[0]?.trim() : "";
  if (current !== vaultDir) {
    backupOnce(file, false);
    writeAtomic(file, vaultDir + "\n");
  }
}

function releaseAssetName() {
  const target = `${process.platform}-${process.arch}`;
  return ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "win32-x64"].includes(target)
    ? `lmemory-v${readPkgVersion()}-${target}.tar.gz` : "";
}

function safeReleaseUrl(value) {
  const url = new URL(value);
  return url.protocol === "https:" || (url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname));
}

function nativeVersion(bin, env) {
  const probe = spawnSync(bin, ["--version"], { encoding: "utf8", env, timeout: 15_000 });
  return probe.status === 0 ? probe.stdout?.trim() : "";
}

async function tryDownloadRustBinary(destBin, env, onStatus) {
  const asset = releaseAssetName();
  if (!asset) return { bin: null, reason: "unsupported-platform" };
  const ver = readPkgVersion();
  const base = (env.LMEMORY_RELEASE_BASE || `https://github.com/${REPO_SLUG}/releases/download/v${ver}`).replace(/\/+$/, "");
  if (!safeReleaseUrl(base)) {
    throw new Error("LMEMORY_RELEASE_BASE must use HTTPS or loopback HTTP");
  }
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "lmemory-dl-"));
  try {
    onStatus?.(`checking ${ver} release checksums...`);
    const sumsRes = await fetch(`${base}/SHA256SUMS`, { signal: AbortSignal.timeout(15_000) });
    if (!safeReleaseUrl(sumsRes.url)) throw new Error("unsafe redirect for release checksums");
    if (!sumsRes.ok) return { bin: null, reason: `SHA256SUMS HTTP ${sumsRes.status}` };
    const sumsText = await sumsRes.text();
    const matches = sumsText.split(/\r?\n/).map((line) => line.trim().split(/\s+/))
      .filter((row) => row.length === 2 && row[1].replace(/^\*/, "") === asset);
    const expectedHash = matches.length === 1 ? matches[0][0].toLowerCase() : "";
    if (!/^[a-f0-9]{64}$/.test(expectedHash)) {
      return { bin: null, reason: `${asset} not in release assets` };
    }

    onStatus?.(`downloading ${asset}...`);
    const binRes = await fetch(`${base}/${asset}`, { signal: AbortSignal.timeout(60_000) });
    if (!safeReleaseUrl(binRes.url)) throw new Error("unsafe redirect for native archive");
    if (!binRes.ok) return { bin: null, reason: `${asset} HTTP ${binRes.status}` };
    const buf = Buffer.from(await binRes.arrayBuffer());
    onStatus?.(`verifying SHA-256 (${buf.length} bytes)...`);
    const actualHash = crypto.createHash("sha256").update(buf).digest("hex").toLowerCase();
    if (actualHash !== expectedHash) {
      throw new Error(`SHA-256 mismatch for ${asset}: expected ${expectedHash}, got ${actualHash}`);
    }

    const tgzPath = path.join(tmpDir, asset);
    fs.writeFileSync(tgzPath, buf);
    const name = path.basename(destBin);
    const untar = spawnSync("tar", ["-xzf", tgzPath, "-C", tmpDir, "--", name], { encoding: "utf8", env });
    const extracted = path.join(tmpDir, name);
    if (untar.status !== 0 || !fs.lstatSync(extracted).isFile()) {
      return { bin: null, reason: "extract failed" };
    }
    fs.chmodSync(extracted, 0o755);
    if (nativeVersion(extracted, env) !== `lmemory ${ver}`) {
      return { bin: null, reason: "downloaded engine did not report the expected version" };
    }
    fs.mkdirSync(path.dirname(destBin), { recursive: true });
    const tmpDest = `${destBin}.tmp-${process.pid}`;
    fs.copyFileSync(extracted, tmpDest);
    fs.chmodSync(tmpDest, 0o755);
    fs.renameSync(tmpDest, destBin);
    if (nativeVersion(destBin, env) !== `lmemory ${ver}`) {
      return { bin: null, reason: "installed engine cannot start at its final path" };
    }
    return { bin: destBin, reason: "downloaded" };
  } catch (err) {
    const msg = err?.name === "TimeoutError" ? "download timed out" : err?.message || "download error";
    return { bin: null, reason: msg };
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

export async function ensureBinary(opts, env = process.env, onStatus = null) {
  const home = getHome(env);
  const exeName = process.platform === "win32" ? "lmemory.exe" : "lmemory";
  const localBin = path.join(home, ".local", "share", "lmemory", "bin", exeName);
  const expected = `lmemory ${readPkgVersion()}`;
  const pinned = expandTilde(opts.rustBin || env.LMEMORY_RUST_BIN, env);
  const directCandidates = pinned ? [path.resolve(pinned)] : [
    path.join(PKG_ROOT, "target", "release", exeName),
    localBin,
    process.platform === "win32" ? "" : path.join(home, ".local", "bin", exeName),
  ].filter(Boolean);

  for (const cand of directCandidates) {
    try {
      if (fs.statSync(cand).isFile()) {
        fs.accessSync(cand, fs.constants.X_OK);
        // A pipx/uv CLI wrapper must not be mistaken for the native engine.
        const fd = fs.openSync(cand, "r");
        const magic = Buffer.alloc(2);
        try { fs.readSync(fd, magic); } finally { fs.closeSync(fd); }
        if (magic.toString() === "#!" || nativeVersion(cand, env) !== expected) continue;
        if (cand !== localBin && !opts.dryRun) {
          fs.mkdirSync(path.dirname(localBin), { recursive: true });
          const tmp = `${localBin}.tmp-${process.pid}`;
          fs.copyFileSync(cand, tmp);
          fs.chmodSync(tmp, 0o755);
          fs.renameSync(tmp, localBin);
          if (nativeVersion(localBin, env) !== expected) throw new Error("Installed engine version mismatch");
          return { mode: "rust", bin: localBin, source: cand };
        }
        return { mode: "rust", bin: cand, source: cand };
      }
    } catch (err) {
      if (err.code !== "ENOENT") throw err;
    }
  }

  if (pinned) throw new Error(`Expected ${expected} at ${pinned}`);
  if (opts.dryRun) return { mode: "rust", bin: localBin, source: "not installed (dry-run)" };
  const dl = opts.noDownload ? { reason: "downloads disabled" } : await tryDownloadRustBinary(localBin, env, onStatus);
  if (dl.bin) return { mode: "rust", bin: dl.bin, source: "github-release" };
  throw new Error(`Cannot install the native Lmemory engine (${dl.reason}); use --rust-bin with a built binary.`);
}

function sharedRequested(home, env) {
  return env.LMEMORY_SHARED === "1" || fs.existsSync(path.join(home, ".local/share/lmemory-shared/shared.py")) ||
    fs.existsSync(path.join(home, "Library/LaunchAgents/local.lmemory.shared.plist"));
}

function mcpLaunch(home, vaultDir, engine, stateDir, env) {
  const client = path.join(home, ".local/share/lmemory-shared/shared.py");
  const native = { command: engine.bin, args: ["--vault", vaultDir, "mcp"] };
  const useShared = sharedRequested(home, env);
  if (useShared && (process.platform !== "darwin" || stateDir !== path.join(home, ".local/state/lmemory") ||
      physicalPath(vaultDir) !== physicalPath(path.join(home, ".pi/agent/lmemory")))) {
    throw new Error("Shared MCP requires macOS, the Pi vault and the default state directory");
  }
  return { client, native, useShared, env, previous: engine.previous };
}

function prepareBridge(launch) {
  if (!launch.useShared) return;
  const { env, native } = launch;
  const action = env.LMEMORY_SHARED === "1" ? "install" : "check";
  const result = spawnSync("python3", [path.join(PKG_ROOT, "extras/shared-mcp/install.py"), action,
    "--vault", native.args[1], "--engine", native.command], { env, stdio: "inherit", timeout: action === "install" ? 420000 : 90000 });
  if (result.status !== 0) throw new Error("Shared MCP unavailable. Use --shared to repair it. No direct server was registered.");
}

export function upsertJsonMcp(cfgPath, launch, stateDir, dryRun) {
  const parsed = readJsonSafe(cfgPath);
  if (parsed === null) {
    return { status: "skipped-invalid-json", file: cfgPath };
  }
  const servers = parsed.mcpServers;
  if (servers !== undefined && (typeof servers !== "object" || Array.isArray(servers))) {
    return { status: "skipped-invalid-schema", file: cfgPath };
  }
  const nextServers = { ...(servers || {}) };
  const old = nextServers.lmemory;
  const ours = old?.command === launch.client && (old.args === undefined || (Array.isArray(old.args) && !old.args.length));
  if (old !== undefined && !ours && !isOursMcpEntry(old, launch.env)) {
    return { status: "skipped-foreign-entry", file: cfgPath };
  }
  const flag = old?.args?.indexOf("--vault") ?? -1;
  if (flag >= 0) {
    const value = old.args[flag + 1];
    const target = typeof value === "string" ? expandTilde(value, launch.env) : "";
    if (!path.isAbsolute(target) || ![launch.native.args[1], launch.previous].includes(physicalPath(target))) {
      throw new Error(`${cfgPath}: separate --vault target preserved`);
    }
  }
  const existingEnv = old?.env ?? {};
  if (typeof existingEnv !== "object" || Array.isArray(existingEnv)) return { status: "skipped-invalid-schema", file: cfgPath };
  const targets = {LMEMORY_STATE_DIR: stateDir, LMEMORY_VAULT: launch.native.args[1], OBSIDIAN_VAULT: launch.native.args[1]};
  for (const [k, v] of Object.entries(existingEnv)) {
    if (Object.hasOwn(targets, k)) {
      if (typeof v !== "string" || physicalPath(path.resolve(expandTilde(v, launch.env))) !== physicalPath(targets[k])) {
        throw new Error(`${cfgPath}: existing ${k} differs from the requested target`);
      }
    } else if (launch.useShared && !(k === "LMEMORY_AUTO_SKILL_SYNC" && (v === "0" || v === "1"))) {
      throw new Error(`${cfgPath}: the shared worker cannot inherit custom environment variables`);
    }
  }
  if (ours && !launch.useShared) throw new Error(`${cfgPath}: service missing. Repair with --shared`);
  if (ours) return {status: "ok", file: cfgPath};
  const mcpEntry = {
    ...old,
    ...(launch.useShared ? {command: launch.client, args: []} : launch.native),
    env: { LMEMORY_STATE_DIR: stateDir, ...existingEnv },
  };

  if (!dryRun) {
    backupOnce(cfgPath, dryRun);
    nextServers.lmemory = mcpEntry;
    parsed.mcpServers = nextServers;
    writeAtomic(cfgPath, `${JSON.stringify(parsed, null, 2)}\n`);
  }
  return { status: "ok", file: cfgPath };
}

function upsertCodexToml(cfgPath, launch, stateDir, dryRun) {
  let raw = "";
  try {
    if (fs.existsSync(cfgPath)) raw = fs.readFileSync(cfgPath, "utf8");
  } catch {
    return { status: "skipped-read-error", file: cfgPath };
  }
  const command = launch.useShared ? [launch.client] : [launch.native.command, ...launch.native.args];
  let nextRaw;
  if (raw.trim()) {
    nextRaw = hostConfig({raw, command, state: stateDir, shared: launch.useShared, vault: launch.native.args[1],
      previous: launch.previous}, launch.env, cfgPath);
    if (!nextRaw.trim()) throw new Error(`${cfgPath}: empty Codex configuration`);
  } else {
    nextRaw = `${raw.trimEnd()}\n\n[mcp_servers.lmemory]\ncommand = ${JSON.stringify(command[0])}\n` +
      `args = ${JSON.stringify(command.slice(1))}\n\n[mcp_servers.lmemory.env]\nLMEMORY_STATE_DIR = ${JSON.stringify(stateDir)}\n`;
  }
  if (!dryRun) {
    backupOnce(cfgPath, dryRun);
    writeAtomic(cfgPath, nextRaw);
  }
  return { status: "ok", file: cfgPath };
}

function hookCommand(engine, vaultDir, nativeCommand, ...args) {
  const argv = [engine.bin, "--vault", vaultDir, nativeCommand, ...args];
  if (engine.stateDir && process.platform !== "win32") argv.unshift("env", `LMEMORY_STATE_DIR=${engine.stateDir}`);
  return argv.map((arg) => {
    if (/^[A-Za-z0-9_./:-]+$/.test(arg)) return arg;
    if (process.platform === "win32") return `"${arg.replace(/(\\+)$/, "$1$1")}"`;
    return `'${arg.replaceAll("'", "'\\''")}'`;
  }).join(" ");
}

function upsertCodexOrCursorHooks(appId, cfgPath, engine, vaultDir, dryRun) {
  const parsed = readJsonSafe(cfgPath);
  if (parsed === null) return { status: "skipped-invalid-json", file: cfgPath };
  if (parsed.hooks !== undefined && (typeof parsed.hooks !== "object" || Array.isArray(parsed.hooks))) {
    return { status: "skipped-invalid-schema", file: cfgPath };
  }
  if (appId === "codex") {
    const extraKeys = Object.keys(parsed).filter((k) => k !== "hooks" && k !== "description");
    if (extraKeys.length > 0) return { status: "skipped-incompatible-codex-shape", file: cfgPath };
  } else {
    parsed.version = parsed.version || 1;
  }

  const hooks = { ...(parsed.hooks || {}) };
  const owned = ownedHooks(hooks, appId, engine, vaultDir);
  for (const ev of Object.keys(hooks)) {
    const arr = hooks[ev];
    if (!Array.isArray(arr)) continue;
    const filtered = [];
    for (const item of arr) {
      if (appId === "codex" && item && typeof item === "object" && Array.isArray(item.hooks)) {
        const inner = item.hooks.filter((h) => !owned.has(h?.command));
        if (inner.length > 0) filtered.push({ ...item, hooks: inner });
      } else if (!owned.has(item?.command)) {
        filtered.push(item);
      }
    }
    if (filtered.length > 0) hooks[ev] = filtered;
    else delete hooks[ev];
  }

  const events =
    appId === "codex"
      ? [
          ["SessionStart", "start", 10],
          ["UserPromptSubmit", "prompt", 10],
          ["Stop", "turn", 5],
          ["SessionEnd", "end", 3],
        ]
      : [
          ["sessionStart", "start", 10],
          ["beforeSubmitPrompt", "prompt", 10],
          ["stop", "turn", 5],
          ["sessionEnd", "end", 5],
        ];
  for (const [ev, sub, timeout] of events) {
    if (hooks[ev] !== undefined && !Array.isArray(hooks[ev])) {
      return { status: "skipped-invalid-schema", file: cfgPath };
    }
    const cmd = hookCommand(engine, vaultDir, "capture", sub, "--agent", appId);
    const entry = appId === "codex" ? { hooks: [{ type: "command", command: cmd, timeout }] } : { command: cmd, timeout };
    hooks[ev] = [...(Array.isArray(hooks[ev]) ? hooks[ev] : []), entry];
  }

  if (!dryRun) {
    backupOnce(cfgPath, dryRun);
    parsed.hooks = hooks;
    writeAtomic(cfgPath, `${JSON.stringify(parsed, null, 2)}\n`);
  }
  return { status: "ok", file: cfgPath };
}

function upsertAntigravityHooks(cfgPath, engine, vaultDir, dryRun) {
  const parsed = readJsonSafe(cfgPath);
  if (parsed === null) return { status: "skipped-invalid-json", file: cfgPath };
  const owned = ownedHooks(parsed.lmemory || {}, "antigravity", engine, vaultDir);
  if (parsed.lmemory !== undefined && (!parsed.lmemory || typeof parsed.lmemory !== "object" ||
      Object.entries(parsed.lmemory).some(([key, items]) =>
        !["SessionStart", "PreInvocation", "Stop"].includes(key) || !Array.isArray(items) ||
        items.some((hook) => !owned.has(hook?.command))))) {
    return { status: "skipped-foreign-entry", file: cfgPath };
  }
  const mkCmd = (sub) => hookCommand(engine, vaultDir, "agy-hook", sub);
  const entry = {
    SessionStart: [{ type: "command", command: mkCmd("start"), timeout: 10 }],
    PreInvocation: [{ type: "command", command: mkCmd("prompt"), timeout: 10 }],
    Stop: [{ type: "command", command: mkCmd("stop"), timeout: 5 }],
  };
  if (!dryRun) {
    backupOnce(cfgPath, dryRun);
    parsed.lmemory = entry;
    writeAtomic(cfgPath, `${JSON.stringify(parsed, null, 2)}\n`);
  }
  return { status: "ok", file: cfgPath };
}

function syncSymlinkOrCopySkill(srcSkillDir, dstSkillDir, dryRun) {
  const info = fs.lstatSync(dstSkillDir, {throwIfNoEntry: false});
  if (path.join(physicalPath(path.dirname(dstSkillDir)), path.basename(dstSkillDir)) === physicalPath(srcSkillDir)) return;
  if (info?.isSymbolicLink()) {
    if (fs.existsSync(dstSkillDir) && fs.realpathSync(dstSkillDir) === physicalPath(srcSkillDir)) return;
    if (path.resolve(path.dirname(dstSkillDir), fs.readlinkSync(dstSkillDir)) === path.resolve(srcSkillDir)) return;
    throw new Error(`Unmanaged Pi skill link: ${dstSkillDir}`);
  }
  if (info && !fs.existsSync(path.join(dstSkillDir, "scripts", "route_knowledge.sh"))) {
    throw new Error(`Refusing to replace unmanaged Pi skill: ${dstSkillDir}`);
  }
  if (dryRun) return;
  fs.mkdirSync(path.dirname(dstSkillDir), { recursive: true });
  if (info) fs.rmSync(dstSkillDir, {recursive: true});
  try {
    fs.symlinkSync(srcSkillDir, dstSkillDir);
  } catch {
    copyDirOverwriteKeepingAliases(srcSkillDir, dstSkillDir);
  }
}

export function wireHost(hostId, vaultDir, engine, env = process.env, dryRun = false) {
  if (HISTORY_ONLY.has(hostId)) return { host: hostId, status: "history-only" };
  const home = getHome(env);
  const p = hostPaths(home, env);
  const notes = [];
  const launch = mcpLaunch(home, vaultDir, engine, p.stateDir, env);
  engine = {...engine, stateDir: p.stateDir, env};

  if (hostId === "pi") {
    const r = upsertJsonMcp(path.join(p.piDir, "mcp.json"), launch, p.stateDir, dryRun);
    notes.push(r.status);
    syncSymlinkOrCopySkill(p.skillHome, path.join(p.piDir, "skills", "lmemory"), dryRun);
    return { host: hostId, ...r, details: notes };
  }

  if (hostId === "antigravity") {
    const mcpR = upsertJsonMcp(path.join(p.agyDir, "mcp_config.json"), launch, p.stateDir, dryRun);
    const adapterSrc = path.join(PKG_ROOT, "extras", "antigravity", "lmemory-agy.py");
    const adapterDst = path.join(p.skillHome, "scripts", "lmemory-agy.py");
    if (!dryRun && fs.existsSync(adapterSrc)) {
      fs.mkdirSync(path.dirname(adapterDst), { recursive: true });
      fs.copyFileSync(adapterSrc, adapterDst);
      try {
        fs.chmodSync(adapterDst, 0o755);
      } catch {
        // ignore
      }
    }
    const hooksR = upsertAntigravityHooks(path.join(p.agyDir, "hooks.json"), engine, vaultDir, dryRun);
    const skillSrc = path.join(PKG_ROOT, "plugin", "skills", "lmemory", "SKILL.md");
    const skillDst = path.join(p.agyDir, "skills", "lmemory", "SKILL.md");
    if (!dryRun && fs.existsSync(skillSrc)) {
      writeAtomic(skillDst, fs.readFileSync(skillSrc, "utf8"));
    }
    // Also wire T3 Code Antigravity provider dirs if present
    const t3Agy = path.join(p.t3Dir, "userdata", "providers", "antigravity");
    if (fs.existsSync(t3Agy)) {
      for (const ent of fs.readdirSync(t3Agy, { withFileTypes: true })) {
        if (!ent.isDirectory()) continue;
        const cfgDir = path.join(t3Agy, ent.name, "config");
        if (fs.existsSync(cfgDir)) {
          const mcp = upsertJsonMcp(path.join(cfgDir, "mcp_config.json"), launch, p.stateDir, dryRun);
          if (mcp.status !== "ok") return { host: hostId, ...mcp };
          const hooks = upsertAntigravityHooks(path.join(cfgDir, "hooks.json"), engine, vaultDir, dryRun);
          if (hooks.status !== "ok") return { host: hostId, ...hooks };
        }
      }
    }
    return { host: hostId, status: mcpR.status, hooks: hooksR.status, file: mcpR.file };
  }

  if (hostId === "codex") {
    const mcpR = upsertCodexToml(path.join(p.codexDir, "config.toml"), launch, p.stateDir, dryRun);
    if (mcpR.status !== "ok") return { host: hostId, ...mcpR, hooks: "skipped" };
    const hooksR = upsertCodexOrCursorHooks("codex", path.join(p.codexDir, "hooks.json"), engine, vaultDir, dryRun);
    return { host: hostId, status: mcpR.status, hooks: hooksR.status, file: mcpR.file };
  }

  if (hostId === "claude") {
    const mcpR = upsertJsonMcp(p.claudeJson, launch, p.stateDir, dryRun);
    return { host: hostId, ...mcpR };
  }

  if (hostId === "cursor") {
    const mcpR = upsertJsonMcp(path.join(p.cursorDir, "mcp.json"), launch, p.stateDir, dryRun);
    const hooksR = upsertCodexOrCursorHooks("cursor", path.join(p.cursorDir, "hooks.json"), engine, vaultDir, dryRun);
    const ruleSrc = path.join(PKG_ROOT, "extras", "cursor", "lmemory.mdc");
    const askSrc = path.join(PKG_ROOT, "extras", "cursor", "lmemory-ask-product.mdc");
    const ruleDst = expandTilde(env.LMEMORY_CURSOR_RULE || path.join(p.cursorDir, "rules", "lmemory.mdc"), env);
    const askDst = expandTilde(
      env.LMEMORY_ASK_RULE || path.join(p.cursorDir, "rules", "lmemory-ask-product.mdc"),
      env
    );
    if (!dryRun) {
      if (fs.existsSync(ruleSrc)) writeAtomic(ruleDst, fs.readFileSync(ruleSrc, "utf8"));
      if (fs.existsSync(askSrc)) writeAtomic(askDst, fs.readFileSync(askSrc, "utf8"));
    }
    return { host: hostId, status: mcpR.status, hooks: hooksR.status, file: mcpR.file };
  }

  return { host: hostId, status: "unknown" };
}

export const LMEMORY_PROACTIVE_START = "<!-- LMEMORY_PROACTIVE_START -->";
export const LMEMORY_PROACTIVE_END = "<!-- LMEMORY_PROACTIVE_END -->";

export function renderProactiveRuleBlock(lang = "zh") {
  if (lang === "en") {
    return [
      LMEMORY_PROACTIVE_START,
      "## Lmemory Proactive Recall",
      "Before substantive work on every real user request, call `lmemory_ask` (skip only when `ZEROGROK_CHILD_RUN=1` and not explicitly requested). Pass the absolute repo root as `project` inside a project; use `route=\"correction\"` with concise subject/rule keywords for rules, `preference` for preferences, `project` for project context, and `search` for history.",
      "- Receipt handling: `memory: direct` answers & cites the page; `memory: related` requires verifying matching lines or reading `read: lmemory://vault/...` via MCP `resources/read` before stating facts; `memory: none` / `recall: none` means absent (never guess). Current user instructions override older records.",
      "- Lasting rules: distinguish questions, quotes, examples, and one-off tasks from lasting requirements. Record confirmed lasting rules immediately with `lmemory_correct` (not `lmemory_learn` alone): use `scope=\"project\"` (`project`, `new`, `when`, optional de-identified `lesson`) for project rules, or `scope=\"global\"` (`new`, `when`, omit `project`/`lesson`) for cross-project rules. Pass `old` only when replacing an existing rule; verify `readback: verified`.",
      LMEMORY_PROACTIVE_END,
    ].join("\n");
  }
  return [
    LMEMORY_PROACTIVE_START,
    "## Lmemory 主动检索",
    "每次收到真实用户请求，在实质处理前先调用 `lmemory_ask`（仅在 `ZEROGROK_CHILD_RUN=1` 且任务未显式要求时跳过）。项目内传当前项目绝对根路径为 `project`；查规则与纠错用 `route=\"correction\"`（保留项目/模块与约束关键词，不加泛词），查偏好用 `preference`，查项目上下文用 `project`，查历史先例用 `search`。",
    "- 回执核对：`memory: direct` 直接作答并注明出处页；`memory: related` 须核对命中行或通过 MCP `resources/read` 按 `read: lmemory://vault/...` 回读原页确认；`memory: none` / `recall: none` 如实说明无依据，禁止猜测。用户当前明确要求优先于旧记录。",
    "- 长期规则：先区分提问、引用、示例和一次性任务。确认为长期要求且记忆库可写时，当轮调用 `lmemory_correct`（不单独调 `lmemory_learn`）：项目规则传 `scope=\"project\"`（`project`、`new`、`when`，可附去项目细节的通用 `lesson`）；跨项目通用规则传 `scope=\"global\"`（`new`、`when`，不传 `project` 与 `lesson`，禁将项目细节升格为全局）。仅明确替换旧规则时传 `old`，并核对 `readback: verified`。",
    LMEMORY_PROACTIVE_END,
  ].join("\n");
}

const UTF8_STRICT = new TextDecoder("utf-8", { fatal: true });

function readUtf8Strict(filePath) {
  const buf = fs.readFileSync(filePath);
  try {
    return { ok: true, text: UTF8_STRICT.decode(buf) };
  } catch {
    return { ok: false, text: "" };
  }
}

function pathKey(filePath) {
  return process.platform === "darwin" || process.platform === "win32" ? filePath.toLowerCase() : filePath;
}

function safePhysicalPath(filePath) {
  try {
    return physicalPath(path.resolve(filePath));
  } catch {
    return "";
  }
}

function splitLinesPreserveMeta(text) {
  const eol = text.includes("\r\n") ? "\r\n" : "\n";
  const hasTrailingEol = text.endsWith("\r\n") || text.endsWith("\n");
  const raw = text.endsWith("\r\n") ? text.slice(0, -2) : text.endsWith("\n") ? text.slice(0, -1) : text;
  const lines = raw.length ? raw.split(/\r?\n/) : [];
  return { eol, hasTrailingEol, lines };
}

function updateFenceState(rawLine, fence) {
  const m = rawLine.match(/^ {0,3}(`{3,}|~{3,})(.*)$/);
  if (!m) return fence;
  const marker = m[1];
  const rest = m[2] || "";
  if (!fence) {
    if (marker[0] === "`" && rest.includes("`")) return fence;
    return { ch: marker[0], len: marker.length };
  }
  if (marker[0] === fence.ch && marker.length >= fence.len && rest.trim() === "") {
    return null;
  }
  return fence;
}

function scanManagedBlock(text) {
  const meta = splitLinesPreserveMeta(text);
  let fence = null;
  const starts = [];
  const ends = [];
  for (let i = 0; i < meta.lines.length; i += 1) {
    const rawLine = meta.lines[i];
    const nextFence = updateFenceState(rawLine, fence);
    if (nextFence !== fence) {
      fence = nextFence;
      continue;
    }
    if (fence) continue;
    const trimmed = rawLine.trim();
    if (trimmed === LMEMORY_PROACTIVE_START) starts.push(i);
    else if (trimmed === LMEMORY_PROACTIVE_END) ends.push(i);
  }
  if (starts.length === 0 && ends.length === 0) return { state: fence ? "unclosed-fence" : "absent", ...meta };
  if (starts.length === 1 && ends.length === 1 && starts[0] < ends[0]) {
    return { state: "present", startLine: starts[0], endLine: ends[0], ...meta };
  }
  return { state: "malformed", ...meta };
}

export function mergeManagedRuleBlock(existingText, block) {
  const text = String(existingText || "");
  const scan = scanManagedBlock(text);
  const normalizedBlock = String(block || "").replace(/\r?\n/g, scan.eol);
  if (scan.state === "malformed") {
    return { status: "skipped-malformed-markers", content: text, changed: false };
  }
  if (scan.state === "unclosed-fence") {
    return { status: "skipped-unclosed-fence", content: text, changed: false };
  }
  if (scan.state === "present") {
    const blockLines = normalizedBlock.split(scan.eol);
    const nextLines = [...scan.lines.slice(0, scan.startLine), ...blockLines, ...scan.lines.slice(scan.endLine + 1)];
    const next = nextLines.join(scan.eol) + (scan.hasTrailingEol ? scan.eol : "");
    if (next === text) return { status: "unchanged", content: text, changed: false };
    return { status: "updated", content: next, changed: true };
  }
  if (!text.trim()) {
    return { status: text ? "inserted" : "created", content: normalizedBlock + scan.eol, changed: true };
  }
  const sep = /(?:\r?\n){2}$/.test(text) ? "" : /\r?\n$/.test(text) ? scan.eol : scan.eol + scan.eol;
  return { status: "inserted", content: text + sep + normalizedBlock + scan.eol, changed: true };
}

export function stripManagedRuleBlock(existingText) {
  const text = String(existingText || "");
  const scan = scanManagedBlock(text);
  if (scan.state === "malformed") {
    return { status: "skipped-malformed-markers", content: text, changed: false, empty: false };
  }
  if (scan.state === "absent" || scan.state === "unclosed-fence") {
    return { status: "unchanged", content: text, changed: false, empty: !text.trim() };
  }
  const before = scan.lines.slice(0, scan.startLine);
  const after = scan.lines.slice(scan.endLine + 1);
  const hasBefore = before.some((l) => l.trim() !== "");
  const hasAfter = after.some((l) => l.trim() !== "");
  if (!hasBefore && !hasAfter) {
    return { status: "removed", content: "", changed: true, empty: true };
  }
  let nextLines;
  if (!hasBefore) {
    let idx = 0;
    while (idx < after.length && after[idx].trim() === "") idx += 1;
    nextLines = after.slice(idx);
  } else if (!hasAfter) {
    let end = before.length;
    if (end > 0 && before[end - 1].trim() === "") end -= 1;
    nextLines = before.slice(0, end);
  } else {
    const hadGap = before[before.length - 1].trim() === "" || after[0].trim() === "";
    let bEnd = before.length;
    while (bEnd > 0 && before[bEnd - 1].trim() === "") bEnd -= 1;
    let aStart = 0;
    while (aStart < after.length && after[aStart].trim() === "") aStart += 1;
    nextLines = hadGap ? [...before.slice(0, bEnd), "", ...after.slice(aStart)] : [...before.slice(0, bEnd), ...after.slice(aStart)];
  }
  const next = nextLines.join(scan.eol) + scan.eol;
  return { status: "removed", content: next, changed: next !== text, empty: false };
}

function stripInlineCodeAndHtmlComments(rawLine, inHtmlComment) {
  let out = "";
  let i = 0;
  let inComment = inHtmlComment;
  while (i < rawLine.length) {
    if (inComment) {
      const close = rawLine.indexOf("-->", i);
      if (close < 0) return { text: out, inHtmlComment: true };
      inComment = false;
      i = close + 3;
      continue;
    }
    if (rawLine.startsWith("<!--", i)) {
      const close = rawLine.indexOf("-->", i + 4);
      if (close < 0) return { text: out, inHtmlComment: true };
      i = close + 3;
      continue;
    }
    if (rawLine[i] === "`") {
      let ticks = 1;
      while (rawLine[i + ticks] === "`") ticks += 1;
      const delim = "`".repeat(ticks);
      const close = rawLine.indexOf(delim, i + ticks);
      if (close >= 0) {
        out += " ";
        i = close + ticks;
        continue;
      }
    }
    out += rawLine[i];
    i += 1;
  }
  return { text: out, inHtmlComment: inComment };
}

function extractAtImportPaths(text, baseDir, env) {
  const scan = scanManagedBlock(text);
  const targets = [];
  let fence = null;
  let inHtmlComment = false;
  for (let i = 0; i < scan.lines.length; i += 1) {
    const rawLine = scan.lines[i];
    const nextFence = updateFenceState(rawLine, fence);
    if (nextFence !== fence) {
      fence = nextFence;
      continue;
    }
    if (fence) continue;
    if (scan.state === "present" && i >= scan.startLine && i <= scan.endLine) continue;
    const cleaned = stripInlineCodeAndHtmlComments(rawLine, inHtmlComment);
    inHtmlComment = cleaned.inHtmlComment;
    const line = cleaned.text.trim();
    if (!line) continue;
    const re = /(?:^|[\s(>\[,;:：])@(?:"([^"]+)"|'([^']+)'|((?:\\ |[^\s`,;)\]])+))/g;
    let m;
    while ((m = re.exec(line)) !== null) {
      const raw = (m[1] || m[2] || (m[3] || "").replace(/\\ /g, " ")).replace(/[.,;:!?]+$/, "").trim();
      if (!raw) continue;
      const looksLikePath =
        raw.startsWith("/") ||
        raw.startsWith("~/") ||
        raw.startsWith("~\\") ||
        raw.startsWith("./") ||
        raw.startsWith("../") ||
        raw.includes("/") ||
        raw.includes("\\") ||
        /\.(?:md|mdc|txt)$/i.test(raw);
      if (!looksLikePath) continue;
      const resolved = raw.startsWith("~/") || raw.startsWith("~\\") || raw === "~"
        ? expandTilde(raw, env)
        : path.isAbsolute(raw)
          ? raw
          : path.resolve(baseDir, raw);
      targets.push(resolved);
    }
  }
  return targets;
}

function readStagedOrDisk(filePath) {
  const phys = safePhysicalPath(filePath);
  const key = phys ? pathKey(phys) : "";
  if (pendingConfig) {
    if (pendingConfig.has(filePath)) return { state: "file", content: pendingConfig.get(filePath).content };
    if (phys && pendingConfig.has(phys)) return { state: "file", content: pendingConfig.get(phys).content };
    if (key) {
      for (const [k, v] of pendingConfig.entries()) {
        const kp = safePhysicalPath(k);
        if (kp && pathKey(kp) === key) return { state: "file", content: v.content };
      }
    }
  }
  const st = fs.statSync(phys || filePath, { throwIfNoEntry: false });
  if (!st) return { state: "missing", content: null };
  if (!st.isFile()) return { state: "non-file", content: null };
  const dec = readUtf8Strict(phys || filePath);
  if (!dec.ok) return { state: "non-utf8", content: null };
  return { state: "file", content: dec.text };
}

function findImportedProactiveSource(startFile, startContent, plannedPhysicalKeys, env, visited = new Set(), depth = 0) {
  if (depth > 8) return null;
  const startPhys = safePhysicalPath(startFile);
  if (startPhys) visited.add(pathKey(startPhys));
  const baseDir = path.dirname(startPhys || startFile);
  for (const target of extractAtImportPaths(startContent, baseDir, env)) {
    const phys = safePhysicalPath(target);
    if (!phys) continue;
    const key = pathKey(phys);
    if (visited.has(key)) continue;
    if (plannedPhysicalKeys.has(key)) return target;
    const targetRead = readStagedOrDisk(phys);
    if (targetRead.state !== "file") continue;
    if (scanManagedBlock(targetRead.content).state === "present") return target;
    visited.add(key);
    const nested = findImportedProactiveSource(phys, targetRead.content, plannedPhysicalKeys, env, visited, depth + 1);
    if (nested) return nested;
  }
  return null;
}

export function hostGlobalRulePath(hostId, env = process.env) {
  const p = hostPaths(getHome(env), env);
  const id = normalizeHostId(hostId);
  if (id === "antigravity") return path.join(p.agyRootDir, "GEMINI.md");
  if (id === "codex") return path.join(p.codexDir, "AGENTS.md");
  if (id === "claude") return path.join(p.claudeDir, "CLAUDE.md");
  if (id === "pi") return path.join(p.piDir, "AGENTS.md");
  return "";
}

export function syncGlobalRules(selectedHosts, opts = {}) {
  const { lang = "zh", env = process.env, dryRun = false, enabled = true } = opts;
  const hosts = [...new Set((selectedHosts || []).map(normalizeHostId).filter(Boolean))].filter((id) =>
    Boolean(hostGlobalRulePath(id, env))
  );
  if (!enabled) {
    return hosts.map((host) => ({ host, file: hostGlobalRulePath(host, env), status: "skipped-disabled" }));
  }
  const block = renderProactiveRuleBlock(lang);
  const ordered = [...hosts.filter((h) => h !== "claude"), ...hosts.filter((h) => h === "claude")];
  const plannedPhysicalKeys = new Set();
  for (const host of ordered) {
    if (host === "claude") continue;
    const file = hostGlobalRulePath(host, env);
    const phys = safePhysicalPath(file);
    if (!phys) continue;
    const read = readStagedOrDisk(phys);
    if (read.state === "non-file" || read.state === "non-utf8") continue;
    if (read.state === "file" && ["malformed", "unclosed-fence"].includes(scanManagedBlock(read.content).state)) continue;
    plannedPhysicalKeys.add(pathKey(phys));
  }

  const seenPhysical = new Set();
  const byHost = new Map();
  const applyUpsert = (host, file) => {
    const phys = safePhysicalPath(file);
    if (!phys) return { host, file, status: "skipped-invalid-path" };
    const key = pathKey(phys);
    if (seenPhysical.has(key)) return { host, file, status: "skipped-shared-file" };
    const read = readStagedOrDisk(phys);
    if (read.state === "non-file") return { host, file, status: "skipped-non-file" };
    if (read.state === "non-utf8") return { host, file, status: "skipped-non-utf8" };
    const exists = read.state === "file";
    const merged = mergeManagedRuleBlock(read.content || "", block);
    if (merged.status === "skipped-malformed-markers" || merged.status === "skipped-unclosed-fence") {
      return { host, file, status: merged.status };
    }
    seenPhysical.add(key);
    if (!merged.changed) return { host, file, status: "unchanged" };
    const targetWrite = fs.lstatSync(file, { throwIfNoEntry: false })?.isSymbolicLink() ? phys : file;
    if (dryRun) {
      const dryStatus = !exists ? "would-create" : merged.status === "updated" ? "would-update" : "would-insert";
      return { host, file, status: dryStatus };
    }
    if (exists) backupOnce(targetWrite, false);
    writeAtomic(targetWrite, merged.content);
    return { host, file, status: !exists ? "created" : merged.status };
  };

  for (const host of ordered) {
    const file = hostGlobalRulePath(host, env);
    if (host !== "claude") {
      byHost.set(host, applyUpsert(host, file));
      continue;
    }
    const phys = safePhysicalPath(file);
    if (!phys) {
      byHost.set(host, { host, file, status: "skipped-invalid-path" });
      continue;
    }
    const key = pathKey(phys);
    if (seenPhysical.has(key)) {
      byHost.set(host, { host, file, status: "skipped-shared-file" });
      continue;
    }
    const read = readStagedOrDisk(phys);
    if (read.state === "non-file") {
      byHost.set(host, { host, file, status: "skipped-non-file" });
      continue;
    }
    if (read.state === "non-utf8") {
      byHost.set(host, { host, file, status: "skipped-non-utf8" });
      continue;
    }
    const importedFrom = read.state === "file" ? findImportedProactiveSource(file, read.content, plannedPhysicalKeys, env) : null;
    if (importedFrom) {
      const scan = scanManagedBlock(read.content);
      if (scan.state === "malformed") {
        byHost.set(host, { host, file, status: "skipped-malformed-markers", importedFrom });
      } else if (scan.state === "present") {
        const stripped = stripManagedRuleBlock(read.content);
        seenPhysical.add(key);
        if (dryRun) {
          byHost.set(host, { host, file, status: "would-dedupe-remove", importedFrom });
        } else {
          const targetWrite = fs.lstatSync(file, { throwIfNoEntry: false })?.isSymbolicLink() ? phys : file;
          backupOnce(targetWrite, false);
          writeAtomic(targetWrite, stripped.content);
          byHost.set(host, { host, file, status: "deduped-removed", importedFrom });
        }
      } else {
        seenPhysical.add(key);
        byHost.set(host, { host, file, status: "skipped-imported", importedFrom });
      }
      continue;
    }
    byHost.set(host, applyUpsert(host, file));
  }
  return hosts.map((h) => byHost.get(h));
}

export function removeGlobalRuleBlock(filePath, dryRun = false, keepLinkedFile = false) {
  const phys = safePhysicalPath(filePath);
  if (!phys) return { file: filePath, status: "not-found" };
  const st = fs.statSync(phys, { throwIfNoEntry: false });
  if (!st?.isFile()) return { file: filePath, status: "not-found" };
  const dec = readUtf8Strict(phys);
  if (!dec.ok) return { file: filePath, status: "skipped-non-utf8" };
  const stripped = stripManagedRuleBlock(dec.text);
  if (stripped.status === "skipped-malformed-markers") return { file: filePath, status: "skipped-malformed-markers" };
  if (!stripped.changed) return { file: filePath, status: "unchanged" };
  const isSym = Boolean(fs.lstatSync(filePath, { throwIfNoEntry: false })?.isSymbolicLink());
  const canDelete = stripped.empty && !isSym && !keepLinkedFile;
  if (dryRun) return { file: filePath, status: canDelete ? "would-delete" : "would-remove-block" };
  const targetWrite = isSym ? phys : filePath;
  if (canDelete) {
    fs.unlinkSync(targetWrite);
    return { file: filePath, status: "deleted" };
  }
  writeAtomic(targetWrite, stripped.content);
  return { file: filePath, status: "removed-block" };
}

export function removeGlobalRules(hosts = ["antigravity", "codex", "claude", "pi"], env = process.env, dryRun = false) {
  const normalized = [...new Set((hosts || []).map(normalizeHostId).filter(Boolean))];
  const linkedKeys = new Set();
  for (const host of normalized) {
    const file = hostGlobalRulePath(host, env);
    if (!file) continue;
    if (fs.lstatSync(file, { throwIfNoEntry: false })?.isSymbolicLink()) {
      const phys = safePhysicalPath(file);
      if (phys) linkedKeys.add(pathKey(phys));
    }
  }
  const seen = new Set();
  const out = [];
  for (const host of normalized) {
    const file = hostGlobalRulePath(host, env);
    if (!file) continue;
    const phys = safePhysicalPath(file);
    const key = phys ? pathKey(phys) : "";
    if (key && seen.has(key)) {
      out.push({ host, file, status: "skipped-shared-file" });
      continue;
    }
    if (key) seen.add(key);
    out.push({ host, ...removeGlobalRuleBlock(file, dryRun, Boolean(key && linkedKeys.has(key))) });
  }
  return out;
}

export function inferKeyPair(rawInput, providerHint = "") {
  const s = String(rawInput || "").trim();
  if (!s) return null;
  const eq = s.indexOf("=");
  if (eq > 0) {
    const k = s.slice(0, eq).trim().replace(/^export\s+/i, "").toUpperCase();
    const v = s.slice(eq + 1).trim().replace(/^['"]|['"]$/g, "");
    if (/^[A-Z][A-Z0-9_]+$/.test(k) && v) return [k, v];
  }
  if (s.startsWith("sk-ant-")) return ["ANTHROPIC_API_KEY", s];
  if (s.startsWith("sk-or-")) return ["OPENROUTER_API_KEY", s];
  if (s.startsWith("AIza")) return ["GEMINI_API_KEY", s];
  if (s.startsWith("xai-")) return ["XAI_API_KEY", s];
  if (s.startsWith("gsk_")) return ["GROQ_API_KEY", s];
  if (s.startsWith("sk-proj-")) return ["OPENAI_API_KEY", s];
  const hint = KNOWN_KEY_VARS.get(String(providerHint || "").trim().toLowerCase()) || providerHint.trim().toUpperCase();
  if (/^[A-Z][A-Z0-9_]+$/.test(hint)) return [hint, s];
  return null;
}

export function mergeKeysEnv(keysFilePath, updates, dryRun = false) {
  if (!updates || Object.keys(updates).length === 0) return;
  if (dryRun) return;
  let existingLines = [];
  if (fs.existsSync(keysFilePath)) {
    existingLines = fs.readFileSync(keysFilePath, "utf8").split(/\r?\n/);
  }
  const seen = new Set();
  const out = [];
  for (const line of existingLines) {
    const m = line.match(/^\s*(?:export\s+)?([A-Z][A-Z0-9_]+)\s*=/);
    if (m && Object.prototype.hasOwnProperty.call(updates, m[1])) {
      const k = m[1];
      if (!seen.has(k)) {
        out.push(`${k}=${updates[k]}`);
        seen.add(k);
      }
    } else if (line !== "" || out.length > 0) {
      out.push(line);
    }
  }
  for (const [k, v] of Object.entries(updates)) {
    if (!seen.has(k)) out.push(`${k}=${v}`);
  }
  const body = `${out.join("\n").replace(/\n+$/, "")}\n`;
  fs.mkdirSync(path.dirname(keysFilePath), { recursive: true });
  const tmp = path.join(path.dirname(keysFilePath), `.${path.basename(keysFilePath)}.tmp-${process.pid}`);
  fs.writeFileSync(tmp, body, { encoding: "utf8", mode: 0o600 });
  fs.chmodSync(tmp, 0o600);
  fs.renameSync(tmp, keysFilePath);
  fs.chmodSync(keysFilePath, 0o600);
}

function createLineReader(isTty) {
  if (isTty) {
    return {
      async ask(prompt) {
        const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
        try {
          return (await rl.question(prompt)).trim();
        } finally {
          rl.close();
        }
      },
      close() {},
    };
  }
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  const queue = [];
  const waiters = [];
  let closed = false;
  rl.on("line", (line) => {
    if (waiters.length > 0) waiters.shift()(line.trim());
    else queue.push(line.trim());
  });
  rl.on("close", () => {
    closed = true;
    while (waiters.length > 0) waiters.shift()("");
  });
  return {
    ask(prompt) {
      process.stdout.write(prompt);
      if (queue.length > 0) return Promise.resolve(queue.shift());
      if (closed) return Promise.resolve("");
      return new Promise((resolve) => waiters.push(resolve));
    },
    close() {
      rl.close();
    },
  };
}

async function promptMultiSelect(title, pipeHint, items, isTty, reader) {
  if (!isTty) {
    console.log(`\n${title}`);
    items.forEach((it, idx) => {
      const tag = it.detected ? " [detected*]" : "";
      console.log(`  ${idx + 1}. ${it.label}${tag}`);
    });
    const ans = await reader.ask(`${pipeHint} `);
    if (!ans) return items.filter((it) => it.selected).map((it) => it.id);
    if (ans.toLowerCase() === "all") return items.map((it) => it.id);
    const picked = new Set();
    for (const tok of ans.split(/[,\s]+/)) {
      const n = Number.parseInt(tok, 10);
      if (n >= 1 && n <= items.length) picked.add(items[n - 1].id);
      else {
        const norm = normalizeHostId(tok);
        if (norm) picked.add(norm);
      }
    }
    return [...picked];
  }

  return new Promise((resolve) => {
    let cursor = 0;
    const state = items.map((it) => ({ ...it }));
    const render = (first = false) => {
      if (!first) process.stdout.write(`\x1b[${state.length + 1}A`);
      process.stdout.write(`\x1b[2K${title}\n`);
      state.forEach((it, idx) => {
        const ptr = idx === cursor ? ">" : " ";
        const box = it.selected ? "[x]" : "[ ]";
        const tag = it.detected ? " (detected)" : "";
        process.stdout.write(`\x1b[2K${ptr} ${box} ${it.label}${tag}\n`);
      });
    };
    render(true);
    process.stdin.setRawMode(true);
    process.stdin.resume();
    process.stdin.setEncoding("utf8");
    const onData = (key) => {
      if (key === "\u0003") {
        process.stdin.setRawMode(false);
        process.stdin.pause();
        process.stdin.removeListener("data", onData);
        process.exit(130);
      } else if (key === "\r" || key === "\n") {
        process.stdin.setRawMode(false);
        process.stdin.pause();
        process.stdin.removeListener("data", onData);
        resolve(state.filter((it) => it.selected).map((it) => it.id));
      } else if (key === "\x1b[A" || key === "k") {
        cursor = (cursor - 1 + state.length) % state.length;
        render(false);
      } else if (key === "\x1b[B" || key === "j") {
        cursor = (cursor + 1) % state.length;
        render(false);
      } else if (key === " ") {
        state[cursor].selected = !state[cursor].selected;
        render(false);
      } else if (key === "a" || key === "A") {
        const allOn = state.every((it) => it.selected);
        state.forEach((it) => {
          it.selected = !allOn;
        });
        render(false);
      }
    };
    process.stdin.on("data", onData);
  });
}

async function promptSingleSelect(title, choices, defaultIdx = 0, reader) {
  console.log(`\n${title}`);
  choices.forEach((c, idx) => {
    const defMark = idx === defaultIdx ? " *" : "";
    console.log(`  ${idx + 1}. ${c}${defMark}`);
  });
  const ans = await reader.ask(`[1-${choices.length}, default ${defaultIdx + 1}]: `);
  if (!ans) return defaultIdx;
  const n = Number(ans);
  if (!/^\d+$/.test(ans) || n < 1 || n > choices.length) throw new Error("Invalid selection");
  return n - 1;
}

async function promptText(question, defaultVal = "", reader) {
  const suffix = defaultVal ? ` [${defaultVal}]` : "";
  const ans = await reader.ask(`${question}${suffix}: `);
  return ans || defaultVal;
}

export function formatElapsed(ms) {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  if (totalSec < 60) return `${(ms / 1000).toFixed(1)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}m${String(secs).padStart(2, "0")}s`;
}

/**
 * Renders live step progress: a single-line animated spinner when stdout is a TTY,
 * and clean plain text lines with elapsed time when piped/non-TTY.
 */
export function createProgressReporter(isTty = Boolean(process.stdout.isTTY)) {
  const frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
  let timer = null;
  let active = null;
  let frameIdx = 0;
  let lastLoggedSub = "";

  const clearTtyLine = () => {
    if (isTty && active) process.stdout.write("\r\x1b[2K");
  };

  const renderTty = () => {
    if (!isTty || !active) return;
    const f = frames[frameIdx % frames.length];
    frameIdx += 1;
    const sub = active.sub ? ` — ${active.sub}` : "";
    const elapsed = formatElapsed(Date.now() - active.startedAt);
    process.stdout.write(`\r\x1b[2K${f} [${active.idx}/${active.total}] ${active.label}${sub} (${elapsed})`);
  };

  const stopTimer = () => {
    if (timer) {
      clearInterval(timer);
      timer = null;
    }
  };

  return {
    start(idx, total, label) {
      stopTimer();
      clearTtyLine();
      active = { idx, total, label, sub: "", startedAt: Date.now() };
      lastLoggedSub = "";
      if (isTty) {
        renderTty();
        timer = setInterval(renderTty, 250);
        timer.unref?.();
      } else {
        console.log(`[${idx}/${total}] ${label}...`);
      }
    },
    detail(text, persistent = false) {
      const msg = String(text || "").trim();
      if (!msg) return;
      if (active) active.sub = msg;
      if (isTty) {
        if (persistent) {
          clearTtyLine();
          console.log(`    ${msg}`);
        }
        renderTty();
      } else if (persistent || msg !== lastLoggedSub) {
        lastLoggedSub = msg;
        console.log(`    ${msg}`);
      }
    },
    done(idx, total, label, detail = "") {
      const elapsed = formatElapsed(Date.now() - (active?.startedAt || Date.now()));
      stopTimer();
      clearTtyLine();
      active = null;
      console.log(`✓ [${idx}/${total}] ${label}${detail ? ` — ${detail}` : ""} (${elapsed})`);
    },
    warn(idx, total, label, detail = "") {
      const elapsed = formatElapsed(Date.now() - (active?.startedAt || Date.now()));
      stopTimer();
      clearTtyLine();
      active = null;
      console.log(`! [${idx}/${total}] ${label}${detail ? ` — ${detail}` : ""} (${elapsed})`);
    },
    stop() {
      stopTimer();
      clearTtyLine();
      active = null;
    },
  };
}

/**
 * Execute a child CLI asynchronously while streaming `[progress]` lines and raw stderr
 * diagnostics in real time without truncating UTF-8 chunks or leaving orphan processes.
 */
export function runCommandStreaming(cmd, args, opts = {}) {
  const {
    env = process.env,
    timeoutMs = 600_000,
    idleTimeoutMs = 0,
    onProgress = null,
    onStderr = null,
  } = opts;
  return new Promise((resolve) => {
    const child = spawn(cmd, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "";
    const stderrLines = [];
    let stderrBuf = "";
    let timedOut = false;
    let hardTimer = null;
    let idleTimer = null;
    let killTimer = null;

    const terminate = () => {
      if (timedOut) return;
      timedOut = true;
      try {
        child.kill("SIGTERM");
      } catch {
        // ignore
      }
      killTimer = setTimeout(() => {
        try {
          child.kill("SIGKILL");
        } catch {
          // ignore
        }
      }, 2000);
      killTimer.unref?.();
    };

    const bumpIdle = () => {
      if (idleTimer) clearTimeout(idleTimer);
      if (idleTimeoutMs > 0) {
        idleTimer = setTimeout(terminate, idleTimeoutMs);
        idleTimer.unref?.();
      }
    };

    const handleStderrLine = (raw) => {
      const line = raw.trim();
      if (!line) return;
      if (line.startsWith("[progress] ")) {
        onProgress?.(line.slice("[progress] ".length).trim());
      } else {
        stderrLines.push(line);
        onStderr?.(line);
      }
    };

    if (timeoutMs > 0) {
      hardTimer = setTimeout(terminate, timeoutMs);
      hardTimer.unref?.();
    }
    bumpIdle();

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      bumpIdle();
    });

    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      bumpIdle();
      stderrBuf += chunk;
      const parts = stderrBuf.split(/\r?\n/);
      stderrBuf = parts.pop() || "";
      for (const ln of parts) handleStderrLine(ln);
    });

    child.on("error", (err) => {
      if (hardTimer) clearTimeout(hardTimer);
      if (idleTimer) clearTimeout(idleTimer);
      if (killTimer) clearTimeout(killTimer);
      resolve({ status: 1, stdout, stderr: err.message, timedOut: false });
    });

    child.on("close", (code) => {
      if (hardTimer) clearTimeout(hardTimer);
      if (idleTimer) clearTimeout(idleTimer);
      if (killTimer) clearTimeout(killTimer);
      if (stderrBuf) handleStderrLine(stderrBuf);
      resolve({
        status: code ?? (timedOut ? 124 : 1),
        stdout,
        stderr: stderrLines.join("\n"),
        timedOut,
      });
    });
  });
}

function existingConsent(stateDir) {
  const file = path.join(stateDir, "import.json");
  if (!fs.lstatSync(file, {throwIfNoEntry: false})) return undefined;
  const state = JSON.parse(fs.readFileSync(file, "utf8"));
  if (typeof state?.consent !== "boolean" || (state.exclude_roots !== undefined &&
      (!Array.isArray(state.exclude_roots) || !state.exclude_roots.every((root) => typeof root === "string")))) {
    throw new Error("Invalid import.json. Existing capture settings left untouched.");
  }
  return state.consent;
}

function saveConsentOnlyState(stateDir, agents) {
  const prior = existingConsent(stateDir);
  if (prior !== undefined) return { import: prior ? "consent-kept" : "revoked", pages: 0 };
  const file = path.join(stateDir, "import.json");
  const tmp = path.join(stateDir, `.consent-${crypto.randomUUID()}`);
  const content = JSON.stringify({consent: true, distill: false, agents, past_imported: false, overlap: "link", exclude_roots: [],
    at: new Date().toISOString()}, null, 2) + "\n";
  fs.mkdirSync(stateDir, {recursive: true});
  fs.writeFileSync(tmp, content, {flag: "wx", mode: 0o600});
  try {
    fs.linkSync(tmp, file);
  } finally {
    fs.unlinkSync(tmp);
  }
  if (fs.readFileSync(file, "utf8") !== content) throw new Error("Import state verification failed");
  return { import: "consent-only", pages: 0 };
}

function finishImportStep(imp, stepIdx, totalSteps, label, progress) {
  const lastLine = (imp.stdout || "").trim().split(/\r?\n/).pop();
  let result;
  try {
    result = JSON.parse(lastLine);
    if (!result || typeof result !== "object") throw new Error("Missing import result");
  } catch (error) {
    progress.warn(stepIdx, totalSteps, label, imp.timedOut ? "timed out" : "invalid receipt");
    throw new Error("Session import returned no valid receipt. Check the import log.", {cause: error});
  }
  const summary = `pages: ${result.pages ?? 0}, distilled: ${result.distilled ?? 0}, pending: ${result.pending ?? 0}`;
  if (!imp.timedOut && imp.status === 0 && result.import === "off" && result.reason === "revoked") {
    progress.done(stepIdx, totalSteps, label, "revoked");
  } else if (!imp.timedOut && imp.status === 0 && ["done", "queued"].includes(result.import) &&
      !result.failed_sessions && !result.distill_failed && (result.import !== "queued" ||
      (Number.isSafeInteger(result.pending) && result.pending >= 0))) {
    progress.done(stepIdx, totalSteps, label, summary);
  } else {
    progress.warn(stepIdx, totalSteps, label, imp.timedOut ? "timed out" : summary);
    throw new Error("Session import incomplete. Check the import log.");
  }
  return result;
}

async function startWorker(engine, vault, env) {
  const child = spawn(engine, ["--vault", vault, "import", "--worker"], {
    env: {...env, LMEMORY_PROGRESS: "0"}, detached: true, stdio: "ignore", windowsHide: true,
  });
  await new Promise((resolve, reject) => {
    child.once("spawn", resolve);
    child.once("error", reject);
  });
  child.unref();
}

export async function runInstaller(opts, env = process.env) {
  const lang = detectLang(opts.lang, env);
  const t = I18N[lang];
  const home = getHome(env);
  const p = hostPaths(home, env);
  const isTty = Boolean(process.stdin.isTTY && process.stdout.isTTY);
  const reader = opts.yes ? null : createLineReader(isTty);

  try {
    console.log(`\n=== ${t.banner} (v${readPkgVersion()}) ===`);
    if (opts.dryRun) console.log(t.dryRunNote);

    let selectedHosts = opts.apps;
    if (!selectedHosts) {
      const detected = detectHosts(env);
      const anyDetected = detected.some((d) => d.detected);
      const items = detected.map((d) => ({
        ...d,
        label: HISTORY_ONLY.has(d.id) ? `${d.label} (${t.historyOnly})` : d.label,
        selected: anyDetected ? d.detected : ["pi", "codex", "antigravity"].includes(d.id),
      }));
      if (opts.yes) {
        selectedHosts = items.filter((it) => it.selected).map((it) => it.id);
      } else {
        selectedHosts = await promptMultiSelect(t.selectHostsTitle, t.selectHostsPipeHint, items, isTty, reader);
      }
    }
    selectedHosts = [...new Set((selectedHosts || []).map(normalizeHostId).filter(Boolean))];
    const agents = selectedHosts.map((id) => id === "claude" ? "claude-code" : id);
    if (selectedHosts.length === 0) {
      console.log(t.noHostsSelected);
      return { status: "cancelled", hosts: [] };
    }

    if (opts.shared) env = {...env, LMEMORY_SHARED: "1"};
    const shared = sharedRequested(home, env);
    const vaultPlan = resolveVaultPlan(selectedHosts, shared && !opts.vault && !env.LMEMORY_VAULT && !existingVaultPath(env)
      ? {...opts, vault: path.join(home, ".pi/agent/lmemory")} : opts, env);
    const vaultDir = vaultPlan.vaultDir;
    const vaultNote = vaultPlan.explicit ? t.vaultExplicitNote : vaultPlan.reused ? t.vaultReusedNote : t.vaultAutoNote;
    console.log(`\n${vaultNote}: ${vaultDir}`);

    const skipImport = opts.noImport || env.LMEMORY_NO_IMPORT === "1";
    const consent = skipImport ? undefined : existingConsent(p.stateDir);
    let importMode = skipImport ? "disabled" : opts.importMode;
    if (!importMode) {
      if (opts.yes) {
        importMode = consent === undefined ? "all" : "none";
      } else {
        const idx = await promptSingleSelect(t.importTitle, t.importChoices, consent === undefined ? 0 : 2, reader);
        importMode = idx === 0 ? "all" : idx === 1 ? "distill" : "none";
      }
    }
    if (!skipImport && !["all", "distill", "none"].includes(importMode)) {
      throw new Error("--import expects all, distill or none");
    }

    let distillMax = opts.distillMax;
    let modelMode = opts.modelMode || "auto";
    let pinnedCli = "";
    const keyUpdate = {};

    if (importMode === "distill") {
      console.log(t.queueNote);
      if (!opts.yes && !opts.importMode) {
        distillMax = batchSize(await promptText(t.distillMaxPrompt, String(distillMax), reader));
      }
      const lanes = detectModelLanes(env);
      if (opts.apiKey && opts.cli) throw new Error("Choose --api-key or --cli");
      const selectorMode = opts.apiKey || API_SELECTOR.test(opts.cli) ? "api"
        : opts.cli && opts.cli !== "auto" ? "cli" : "auto";
      if (opts.modelMode && (opts.apiKey || opts.cli) && opts.modelMode !== selectorMode) {
        throw new Error("Conflicting model selector and --model-mode");
      }
      if (opts.apiKey || opts.cli) {
        modelMode = selectorMode;
        pinnedCli = opts.cli;
      } else if (!opts.modelMode && !opts.yes) {
        const mIdx = await promptSingleSelect(t.modelTitle, t.modelChoices, 0, reader);
        modelMode = mIdx === 0 ? "auto" : mIdx === 1 ? "cli" : "api";
      }

      if (modelMode === "cli") {
        if (!pinnedCli && lanes.length > 0 && !opts.yes) {
          const cIdx = await promptSingleSelect(
            t.cliSelectTitle,
            lanes.map((l) => l.label),
            0,
            reader
          );
          pinnedCli = lanes[cIdx]?.id || lanes[0].id;
        }
        if (!["pi", "agy", "antigravity", "codex", "claude", "grok"].includes(pinnedCli)) {
          throw new Error("Choose one supported CLI with --cli");
        }
      } else if (modelMode === "api" && !pinnedCli) {
        let rawKey = opts.apiKey;
        if (!rawKey && !opts.yes) {
          rawKey = await promptText(t.apiKeyPrompt, "", reader);
        }
        let pair = inferKeyPair(rawKey);
        if (!pair && rawKey && !opts.yes) {
          const prov = await promptText(t.apiProviderPrompt, "", reader);
          pair = inferKeyPair(rawKey, prov);
        }
        if (!pair || !API_SELECTOR.test(`api:${pair[0]}`) || /[\r\n]/.test(pair[1])) {
          throw new Error("Expected an API key assignment or --cli api:NAME_API_KEY");
        }
        keyUpdate[pair[0]] = pair[1];
        pinnedCli = `api:${pair[0]}`;
      } else if (modelMode !== "auto" && modelMode !== "api") {
        throw new Error("--model-mode expects auto, cli or api");
      }
    }
    reader?.close();

    const outIsTty = Boolean(process.stdout.isTTY);
    const progress = createProgressReporter(outIsTty);
    const totalSteps = opts.dryRun ? 4 : 7;

    try {
      const recorded = fs.existsSync(p.vaultFile) ? fs.readFileSync(p.vaultFile, "utf8").split(/\r?\n/)[0]?.trim() : "";
      const current = recorded ? physicalPath(path.resolve(expandTilde(recorded, env))) : "";
      const switching = current && current !== vaultDir;
      const previous = switching && opts.vault ? current : undefined;
      if (switching) {
        const hosts = selectedHosts.filter((id) => !HISTORY_ONLY.has(id));
        hostConfig({hosts, vault: vaultDir, shared, previous}, env, "Cannot switch vaults");
      }
      const wire = (engine, dryRun) => selectedHosts.map((id) => {
        const result = wireHost(id, vaultDir, {...engine, previous}, env, dryRun);
        if (!["ok", "history-only"].includes(result.status) || (result.hooks && result.hooks !== "ok")) {
          throw new Error(`${id}: ${result.status} / ${result.hooks || "no hooks"} (${result.file})`);
        }
        return result;
      });
      wire({bin: path.join(home, ".local/share/lmemory/bin/lmemory")}, true);
      // [1] Resolve the engine before touching host settings or vault files.
      progress.start(1, totalSteps, t.stepEngine);
      if (!opts.dryRun && shared && env.LMEMORY_SHARED !== "1") {
        const currentEngine = await ensureBinary({...opts, dryRun: true}, env);
        prepareBridge(mcpLaunch(home, vaultDir, currentEngine, p.stateDir, env));
      }
      const engine = await ensureBinary(opts, env, (msg) => progress.detail(msg));
      if (!opts.dryRun && importMode === "distill") {
        // Older engines ignore unknown import flags and could start sending history in the foreground.
        const help = spawnSync(engine.bin, ["--help"], {env, encoding: "utf8", timeout: 10000});
        if (help.status !== 0 || !help.stdout.includes("--queue") || !help.stdout.includes("--worker")) {
          throw new Error("This engine lacks background distillation. Update the native engine first.");
        }
      }
      progress.done(1, totalSteps, t.stepEngine, `${engine.mode} (${engine.source})`);

      // [2] Skill files
      progress.start(2, totalSteps, t.stepSkill);
      if (!opts.dryRun) {
        const skillSrc = path.join(PKG_ROOT, "skill", "lmemory");
        if (fs.existsSync(skillSrc)) {
          copyDirOverwriteKeepingAliases(skillSrc, p.skillHome);
        }
      }
      progress.done(2, totalSteps, t.stepSkill, opts.dryRun ? "dry-run" : p.skillHome);

      // [3] Vault & shared symlinks
      progress.start(3, totalSteps, t.stepVault);
      const vaultRes = initVault(vaultDir, lang, env, opts.dryRun, !vaultPlan.reused, false);
      if (!opts.dryRun && shared) prepareBridge(mcpLaunch(home, vaultDir, engine, p.stateDir, env));
      const vaultLinks = vaultPlan.linkTargets.map((it) => ({
        host: it.host,
        ...ensureVaultLink(vaultDir, it.path, opts.dryRun),
      }));
      progress.done(
        3,
        totalSteps,
        t.stepVault,
        vaultLinks.length > 0 ? `${vaultLinks.length} links` : path.basename(vaultDir)
      );

      // [4] Host configs & keys (never print secret values)
      progress.start(4, totalSteps, t.stepHosts);
      mergeKeysEnv(p.keysEnv, keyUpdate, opts.dryRun);
      const { wired, globalRules } = configureHosts(() => {
        const results = wire(engine, opts.dryRun);
        const rules = syncGlobalRules(selectedHosts, {
          lang,
          env,
          dryRun: opts.dryRun,
          enabled: !opts.noGlobalRules && env.LMEMORY_NO_GLOBAL_RULES !== "1",
        });
        if (!opts.dryRun) recordVault(p.vaultFile, vaultDir);
        return { wired: results, globalRules: rules };
      });
      progress.done(4, totalSteps, t.stepHosts, wired.map((w) => `${w.host}:${w.status}`).join(", "));

      let importResult = { import: opts.dryRun ? "dry-run" : "skipped" };
      let doctorOutput = "";

      if (!opts.dryRun) {
        const childEnv = {
          ...env,
          HOME: home,
          LMEMORY_VAULT: vaultDir,
          OBSIDIAN_VAULT: vaultDir,
          LMEMORY_STATE_DIR: p.stateDir,
          LMEMORY_KEYS_ENV: p.keysEnv,
          LMEMORY_VAULT_FILE: p.vaultFile,
          LMEMORY_SKILL_HOME: p.skillHome,
          LMEMORY_PROGRESS: "1",
          PYTHONUNBUFFERED: "1",
        };
        // [5] Local import only. The worker starts after setup and rechecks stored consent.
        progress.start(5, totalSteps, t.stepImport);
        if (skipImport || importMode === "none") {
          if (!skipImport) importResult = saveConsentOnlyState(p.stateDir, agents);
          progress.done(5, totalSteps, t.stepImport, importResult.import);
        } else {
          const impArgs = ["--vault", vaultDir, "import", "--all", "--agents", agents.join(","), "--consent"];
          if (opts.yes && !opts.importMode) impArgs.push("--if-not-revoked");
          if (importMode === "distill") {
            impArgs.push("--distill", "--queue", "--distill-max", String(distillMax), "--cli", pinnedCli || "auto");
          } else {
            impArgs.push("--local");
          }
          const imp = await runCommandStreaming(engine.bin, impArgs, {
            env: childEnv,
            timeoutMs: 3_600_000,
            idleTimeoutMs: 300_000,
            onProgress: (msg) => progress.detail(msg),
            onStderr: (line) => progress.detail(line, true),
          });
          importResult = finishImportStep(imp, 5, totalSteps, t.stepImport, progress);
        }

        // [6] Index rebuild
        progress.start(6, totalSteps, t.stepRebuild);
        const reb = await runCommandStreaming(engine.bin, ["--vault", vaultDir, "recall", "--rebuild"], {
          env: { ...childEnv, LMEMORY_NO_QUERY_LOG: "1" },
          timeoutMs: 120_000,
          onProgress: (msg) => progress.detail(msg),
          onStderr: (line) => progress.detail(line, true),
        });
        if (reb.status === 0) progress.done(6, totalSteps, t.stepRebuild);
        else progress.warn(6, totalSteps, t.stepRebuild, `exit ${reb.status}`);

        // [7] Doctor health check
        progress.start(7, totalSteps, t.stepDoctor);
        const doc = await runCommandStreaming(engine.bin, ["--vault", vaultDir, "doctor"], {
          env: { ...childEnv, LMEMORY_NO_QUERY_LOG: "1" },
          timeoutMs: 60_000,
          onProgress: (msg) => progress.detail(msg),
        });
        doctorOutput = (doc.stdout || "").trim();
        progress.done(7, totalSteps, t.stepDoctor, doc.status === 0 ? "" : `diagnostic exit ${doc.status}`);
        if (importMode === "distill" && importResult.import === "queued" && importResult.pending > 0) {
          await startWorker(engine.bin, vaultDir, childEnv);
          importResult.worker = "started";
        }
      }

      progress.stop();

      const summary = {
        status: opts.dryRun ? "dry-run" : importResult.import === "queued" ? "queued" : "done",
        engine: { mode: engine.mode, bin: engine.bin },
        vault: vaultDir,
        vaultAdded: vaultRes.addedCount,
        vaultLinks,
        hosts: wired,
        globalRules,
        importMode,
        agents,
        batchSize: importMode === "distill" ? distillMax : undefined,
        modelMode: importMode === "distill" ? modelMode : null,
        pinnedCli: pinnedCli || null,
        importResult,
      };

      console.log(`\n=== ${t.doneTitle} ===`);
      console.log(JSON.stringify(summary, null, 2));
      if (doctorOutput) console.log(`\n${doctorOutput}`);
      return summary;
    } finally {
      progress.stop();
    }
  } finally {
    reader?.close();
  }
}

function printHelp() {
  console.log(`dsh-lmemory v${readPkgVersion()} — Interactive Lmemory installer

USAGE:
  npx dsh-lmemory [OPTIONS]
  npx github:${REPO_SLUG} [OPTIONS]

OPTIONS:
  --apps <list>        pi,codex,antigravity,claude,cursor,opencode,gemini-cli (last two history only)
  --shared             Install or repair the macOS shared MCP service for Pi
  --vault <path>       Override memory vault path (default: keep the existing vault; fresh installs create <first-tool-root>/lmemory)
  --import <mode>      all (local), distill (full history and future model processing), none (skip history)
  --no-import          Skip history and leave capture consent unchanged
  --distill-max <N>    Session days per background batch (0 = unlimited, default: 10)
  --model-mode <mode>  auto | cli | api (default: auto per-host matching + fallback)
  --cli <name>         auto, pi, agy, codex, claude, grok or api:NAME_API_KEY for a configured API
  --api-key <K=V>      API key pair for --model-mode api (saved chmod 600, never echoed)
  --rust-bin <path>    Use a specific native lmemory binary
  --no-download        Skip GitHub Release binary download if local binary missing
  --no-global-rules    Skip writing Lmemory proactive rule blocks to global host rule files
  --lang <zh|en>       Prompt & template language (default: auto)
  --dry-run            Preview actions without writing files
  -y, --yes            Detected hosts, local import on first install, preserve consent on upgrades
  -h, --help           Show this help message`);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }
  await runInstaller(opts, process.env);
}

const isEntrypoint = (() => {
  if (!process.argv[1]) return false;
  try {
    return fs.realpathSync(path.resolve(process.argv[1])) === SELF_REAL;
  } catch {
    return false;
  }
})();

if (isEntrypoint) {
  main().catch((err) => {
    console.error(err?.message || String(err));
    process.exit(1);
  });
}
