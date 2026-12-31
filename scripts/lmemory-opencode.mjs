// OpenCode 2.x. Only the event envelope and current human prompt cross stdin.
// The Rust worker reads the finalized session from the host database.
import { spawn } from "node:child_process";
import { homedir } from "node:os";
import { join } from "node:path";

const bin = process.env.LMEMORY_RUST_BIN || join(homedir(), ".local", "bin", process.platform === "win32" ? "lmemory.exe" : "lmemory");
const vault = process.env.LMEMORY_VAULT;
const warn = e => console.warn("[lmemory] capture unavailable", e.code || e.name);
function capture(kind, session_id, cwd, prompt = "") {
  return new Promise((resolve) => {
    const child = spawn(bin, [...(vault ? ["--vault", vault] : []), "capture", kind, "--agent", "opencode"], {
      env: { ...process.env, LMEMORY_AUTO_SKILL_SYNC: "0" }, stdio: ["pipe", "pipe", "ignore"], timeout: 5000,
    });
    let text = "";
    child.stdout.setEncoding("utf8").on("data", chunk => { text += chunk; });
    child.stdin.on("error", warn);
    child.on("error", e => { warn(e); resolve(""); });
    child.once("close", code => {
      if (code !== 0) console.warn("[lmemory] capture failed", code);
      try {
        resolve(code === 0 && text.trim() ? JSON.parse(text).hookSpecificOutput?.additionalContext || "" : "");
      } catch (e) { warn(e); resolve(""); }
    });
    child.stdin.end(JSON.stringify({ session_id, cwd, prompt }));
  });
}
export default {
  id: "lmemory-capture",
  async setup(ctx) {
    if (!ctx?.event?.subscribe || !ctx.session?.hook) return;
    const controller = new AbortController();
    const active = new Map();
    const before = await ctx.session.hook("prompt", async ({ sessionID, prompt }) => {
      if (!sessionID || !prompt?.text) return;
      try {
        const session = await ctx.session.get({ sessionID });
        if (!session || session.parentID) return;
        const cwd = session.directory || ctx.location?.directory;
        if (!cwd) return;
        const extra = capture("prompt", sessionID, cwd, prompt.text);
        active.set(sessionID, { cwd, extra });
        await extra;
      } catch (e) { warn(e); }
    });
    const context = await ctx.session.hook("context", async (event) => {
      const row = active.get(event.sessionID);
      if (row && Array.isArray(event.system)) {
        const text = await row.extra;
        if (text && !event.system.some(part => part.text === text)) event.system.push({ type: "text", text });
      }
    });
    const consume = async () => {
      for await (const { type, data } of ctx.event.subscribe({ signal: controller.signal })) {
        if (!["session.execution.succeeded", "session.execution.failed", "session.execution.interrupted"].includes(type)) continue;
        const sid = data.sessionID;
        let row = active.get(sid);
        active.delete(sid);
        if (!row && sid) {
          try {
            const session = await ctx.session.get({ sessionID: sid });
            if (session?.directory && !session.parentID) row = { cwd: session.directory };
          } catch (e) { warn(e); }
        }
        if (!row) continue;
        await capture(type.endsWith("succeeded") ? "turn" : "interrupt", sid, row.cwd);
      }
    };
    const consuming = consume().catch(e => { if (!controller.signal.aborted) warn(e); });
    return async () => {
      controller.abort();
      await Promise.all([before?.dispose?.(), context?.dispose?.(), consuming]);
    };
  },
};
