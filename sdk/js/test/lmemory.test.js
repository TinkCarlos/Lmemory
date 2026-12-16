// The JS client against Lmemory's real server: over stdio (it starts one) and over Streamable HTTP (a team server).
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { cpSync, mkdtempSync, mkdirSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { Lmemory, Answer } from "../index.js";

const REPO = resolve(import.meta.dirname, "..", "..", "..");
const SERVER = join(REPO, "skill", "lmemory", "scripts", "mcp_server.py");
const PY = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
const TOKEN = "js-test-token-0123456789abcdef";
const QUESTION = "what port does the local api listen on";
const KB_FOLDER = "02 经验与方法/Research";
const REFERENCE = { page: `${KB_FOLDER}/API port kb=kb=reference.md`, kb: "declared", title: "API port",
  source: "https://example.org/api-port" };
let dir, vault, http, url;

before(async () => {
  dir = mkdtempSync(join(tmpdir(), "lmemory-js-"));
  vault = join(dir, "vault");
  cpSync(join(REPO, "template"), vault, { recursive: true });
  writeFileSync(join(vault, "02 经验与方法", "API port.md"),
    "---\ntitle: API port\nstatus: active\nhow: The local API listens on 8080.\n---\n\n# API port\n\nThe local API listens on 8080.\n");
  mkdirSync(join(vault, KB_FOLDER));
  writeFileSync(join(vault, "lmemory-kb.txt"), `${KB_FOLDER}\n`);
  writeFileSync(join(vault, REFERENCE.page),
    `---\ntitle: API port\nstatus: active\nsource: ${REFERENCE.source}\n---\n\n# API port\n\nThe local API listens on 9090.\n`);
  Object.assign(process.env, { LMEMORY_CACHE_DIR: join(dir, "cache"), LMEMORY_STATE_DIR: join(dir, "state"),
    LMEMORY_NO_QUERY_LOG: "1", LMEMORY_STRICT: "0" });
  const tokenFile = join(dir, "token");
  writeFileSync(tokenFile, TOKEN);
  chmodSync(tokenFile, 0o600);
  http = spawn(PY, [SERVER, "--http", "127.0.0.1:0", "--vault", vault, "--token-file", tokenFile],
    { stdio: ["ignore", "ignore", "pipe"] });
  url = await new Promise((ok, fail) => {
    const rl = createInterface({ input: http.stderr });
    rl.on("line", (l) => { if (l.startsWith("{") && l.includes("listening")) ok(JSON.parse(l).listening); });
    http.on("exit", () => fail(new Error("server exited")));
  });
});

after(() => { http?.kill(); });

async function checks(kr) {
  assert.ok((await kr.tools()).includes("lmemory_ask"));
  await assert.rejects(kr.note(""), /text is required|read-only|unknown tool/);
  const a = await kr.ask(QUESTION);
  assert.ok(a instanceof Answer);
  assert.equal(a.refused, false);
  assert.match(a.page, /API port\.md$/);
  assert.match(a.how, /8080/);
  assert.equal(a.state, "related");
  assert.deepEqual(a.references, [REFERENCE]);
  const compact = await kr.ask(QUESTION, { route: "evidence" });
  assert.equal(compact.isError, false);
  assert.equal(compact.page, a.page);
  assert.equal(compact.state, a.state);
  assert.deepEqual(compact.references, a.references);
  const none = await kr.ask("which espresso grinder setting do we use");
  assert.equal(none.refused, true);
  assert.equal(none.page, "");
  assert.equal(none.how, "");
  assert.equal(none.state, "none");
  assert.deepEqual(none.references, []);
}

test("local, over stdio", async () => {
  const kr = Lmemory.local({ vault, python: PY, server: SERVER });
  try { await checks(kr); } finally { await kr.close(); }
});

test("team server, over Streamable HTTP with a token", async () => {
  await checks(Lmemory.remote(url, { token: TOKEN }));
});

test("strict mode refuses related memory without hiding KB references", async () => {
  process.env.LMEMORY_STRICT = "1";
  const kr = Lmemory.local({ vault, python: PY, server: SERVER });
  process.env.LMEMORY_STRICT = "0";
  try {
    const a = await kr.ask(QUESTION);
    assert.match(a.fields.related_pages, /API port\.md/);
    assert.equal(a.refused, true);
    assert.equal(a.page, "");
    assert.equal(a.how, "");
    assert.equal(a.state, "none");
    assert.deepEqual(a.references, [REFERENCE]);
  } finally { await kr.close(); }
});

test("state uses the memory label even after other receipt fields", () => {
  const a = new Answer("route: canonical\nmemory: direct（注明出处）\ncanonical_match: true\nsource: Rules/API.md\nhow: Use 8080.");
  assert.equal(a.state, "direct");
  assert.equal(a.refused, false);
  assert.equal(a.page, "Rules/API.md");
  assert.equal(a.how, "Use 8080.");
});

test("legacy receipts keep their answer without inventing a state or references", () => {
  const a = new Answer("recall_confidence: high\nrecall:\n- Rules/Old.md tier=rule\n  how: Use 8080.");
  assert.equal(a.state, "");
  assert.deepEqual(a.references, []);
  assert.equal(a.refused, false);
  assert.equal(a.page, "Rules/Old.md");
  assert.equal(a.how, "Use 8080.");
});

test("only the KB block supplies references, with absent metadata left empty", () => {
  const a = new Answer([
    "recall: none",
    "knowledge_base:",
    "- Research/First page.md kb=auto score=9",
    "  title: First page",
    "- Research/Second page.md",
    "associated:",
    "- Rules/Unrelated.md tier=rule",
    "  source: Not a KB source",
  ].join("\n"));
  assert.deepEqual(a.references, [
    { page: "Research/First page.md", kb: "auto", title: "First page", source: "" },
    { page: "Research/Second page.md", kb: "", title: "", source: "" },
  ]);
});

test("a wrong token is refused", async () => {
  await assert.rejects(Lmemory.remote(url, { token: "wrong-token-0123456789" }).ask("x"), /HTTP 401/);
});
