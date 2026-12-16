#!/usr/bin/env python3
"""Exercise the actual release attachments using temporary homes and no injected engine."""
from __future__ import annotations

import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import threading


def clean_env(home: Path, **extra: str) -> dict[str, str]:
    path = [p for p in os.environ.get("PATH", os.defpath).split(os.pathsep)
            if p and not shutil.which("lmemory", path=p)]
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "PATHEXT") if k in os.environ}
    temp = home / "tmp"
    temp.mkdir(parents=True, exist_ok=True)
    env.update(HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / "appdata"),
               PATH=os.pathsep.join(path), LANG="en_US.UTF-8", PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1",
               TMPDIR=str(temp), TEMP=str(temp), LMEMORY_EMBED="0", LMEMORY_HOST_CLI="0", LMEMORY_NOTIFY="0",
               LMEMORY_NO_QUERY_LOG="1", LMEMORY_NO_CAPTURE="1", LMEMORY_NO_PROMPT="1", LMEMORY_AUTO_SKILL_SYNC="0",
               XDG_CONFIG_HOME=str(home / ".config"), UV_CACHE_DIR=str(home / "uv-cache"),
               PIPX_HOME=str(home / "pipx"), PIPX_BIN_DIR=str(home / "bin"), UV_TOOL_DIR=str(home / "uv-tools"),
               npm_config_cache=str(home / "npm-cache"), npm_config_userconfig=str(home / ".npmrc"))
    env.update(extra)
    return env


def run(command, env, work, *, stdin=None, timeout=200):
    return subprocess.run(command, cwd=work, env=env, input=stdin, capture_output=True,
                          encoding="utf-8", errors="replace", timeout=timeout)


def verify_mcp(command, env, work):
    reqs = [
        {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                                                     "clientInfo": {"name": "release-smoke", "version": "1"}}},
        {"method": "notifications/initialized"}, {"id": 2, "method": "tools/list"},
        {"id": 3, "method": "tools/call", "params": {"name": "lmemory_ask", "arguments": {"query": "home"}}},
    ]
    rpc = "".join(json.dumps({"jsonrpc": "2.0", **message}) + "\n" for message in reqs)
    result = run(command, env, work, stdin=rpc, timeout=90)
    replies = {row["id"]: row.get("result", {}) for row in map(json.loads, result.stdout.splitlines())}
    tools = {row["name"] for row in replies.get(2, {}).get("tools", [])}
    answer = replies.get(3, {})
    if not (result.returncode == 0 and "serverInfo" in replies.get(1, {}) and "lmemory_ask" in tools
            and answer.get("isError") is False and "memory:" in answer["content"][0]["text"]):
        raise RuntimeError(f"Installed MCP command did not answer: {result.stderr or result.stdout}")


def pi_install(label, command, env, work, *, reject_reason="", engine_hash=None):
    pi = Path(env["HOME"]) / ".pi" / "agent"
    pi.mkdir(parents=True)
    result = run(command, env, work)
    mcp = pi / "mcp.json"
    if reject_reason:
        if not (result.returncode != 0 and reject_reason in result.stderr and not mcp.exists() and not (pi / "lmemory").exists()):
            raise RuntimeError(f"{label} did not fail closed: {result.stdout}\n{result.stderr}")
        print(f"ok {label}: rejected before writing MCP config or vault")
        return
    if result.returncode != 0 or not mcp.is_file():
        raise RuntimeError(f"{label} failed: {result.stdout}\n{result.stderr}")
    server = json.loads(mcp.read_text(encoding="utf-8"))["mcpServers"]["lmemory"]
    engine = Path(env["HOME"]) / ".local/share/lmemory/bin" / ("lmemory.exe" if os.name == "nt" else "lmemory")
    if engine_hash and hashlib.sha256(engine.read_bytes()).hexdigest() != engine_hash:
        raise RuntimeError(f"{label}: installed engine differs from verified release build")
    verify_mcp([server["command"], *server.get("args", [])], {**env, **server.get("env", {})}, work)
    print(f"ok {label}: installed, initialized and answered via registered MCP command")


def verify_assets(assets: Path, base: str, tag: str, work: Path, *, bad_base="") -> None:
    import build_mcpb
    from pack_native import native_target, verify_archive

    version = tag.removeprefix("v")
    archive = assets / f"lmemory-v{version}-{native_target()}.tar.gz"
    engine_hash = verify_archive(archive)
    npm = shutil.which("npm.cmd" if os.name == "nt" else "npm")
    if not npm:
        raise RuntimeError("npm is required for the release installation checks")
    npm_install = [npm, "exec", "--offline", "--yes", "--package", str(assets / f"dsh-lmemory-{version}.tgz"), "--",
                   "dsh-lmemory", "--apps", "pi", "--import", "none", "--yes", "--lang", "zh"]
    flags = {"LMEMORY_RELEASE_BASE": base, "LMEMORY_TAG": tag}
    if os.name == "nt":
        bootstrap = ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(assets / "bootstrap.ps1")]
    else:
        bootstrap = ["/bin/sh", str(assets / "bootstrap.sh")]
    env = clean_env(work / "bootstrap", **flags)
    vault = Path(env["HOME"]) / ".pi/agent/lmemory"
    pi_install("release bootstrap", [*bootstrap, "--minimal", "--apps", "pi", "--lang", "zh", "--no-open",
                                    "--vault", str(vault)], env, work, engine_hash=engine_hash)
    pi_install("npm archive", npm_install, clean_env(work / "npm", **flags), work, engine_hash=engine_hash)
    if bad_base:
        env = clean_env(work / "connect", **flags)
        sample = Path(env["HOME"]) / "sample"
        shutil.copytree(Path(__file__).resolve().parents[1] / "template-zh", sample)
        pi_install("bootstrap --connect on a clean home", [*bootstrap, "--connect", "pi", "--vault", str(sample)], env, work)
        desktop_config = Path(env["HOME"]) / "desktop.json"
        recorded = Path(env["HOME"]) / "settings" / "vault"
        result = run([*bootstrap, "--connect", "claude-desktop", "--vault", str(sample)],
                     {**env, "LMEMORY_CLAUDE_DESKTOP_CONFIG": str(desktop_config), "LMEMORY_CLAUDE_DESKTOP_RUNNING": "1",
                      "LMEMORY_VAULT_FILE": str(recorded)}, work)
        deferred_bundle = recorded.parent / "Lmemory.mcpb"
        if not deferred_bundle.is_file() or desktop_config.exists():
            raise RuntimeError(f"Desktop was not left untouched with a fallback bundle: {result.stdout}\n{result.stderr}")
        problems = build_mcpb.check(deferred_bundle, base)
        if problems:
            raise RuntimeError("Desktop fallback bundle cannot start: " + "; ".join(problems))
        print("ok running Desktop: untouched settings and a runnable fallback MCPB")
        pi_install("npm without native assets", npm_install,
                   clean_env(work / "blocked", LMEMORY_RELEASE_BASE=base + "/missing"), work,
                   reject_reason="SHA256SUMS HTTP 404")
        pi_install("npm with invalid engine checksum", npm_install,
                   clean_env(work / "bad-npm", LMEMORY_RELEASE_BASE=bad_base), work,
                   reject_reason="SHA-256 mismatch")
        env = clean_env(work / "bad-bootstrap", LMEMORY_RELEASE_BASE=bad_base, LMEMORY_TAG=tag)
        pi_install("bootstrap with invalid engine checksum", [*bootstrap, "--minimal", "--apps", "pi", "--no-open",
                  "--vault", str(Path(env["HOME"]) / ".pi/agent/lmemory")], env, work, reject_reason="SHA-256 mismatch")
    problems = build_mcpb.check(assets / "Lmemory.mcpb", base)
    if problems:
        raise RuntimeError("Standalone MCPB failed:\n" + "\n".join(problems))
    print("ok standalone MCPB: installed its engine and answered over stdio")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("assets", type=Path)
    parser.add_argument("--tag", required=True)
    args = parser.parse_args()
    assets = args.assets.resolve()
    with TemporaryDirectory(prefix="lmemory-release-test-") as temp:
        work = Path(temp)
        served = work / "served"
        bad = served / "bad"
        bad.mkdir(parents=True)
        # Serve the real archives unchanged; only the negative case's manifest is corrupted.
        import re

        for f in assets.iterdir():
            if f.is_file():
                shutil.copy2(f, served / f.name)
                if f.suffix in {".gz", ".tgz"}:
                    os.link(served / f.name, bad / f.name)
        good_sums = (served / "SHA256SUMS").read_text(encoding="ascii")
        (bad / "SHA256SUMS").write_text(re.sub(r"(?m)^[a-f0-9](?=[a-f0-9]{63}  lmemory-v)",
                                              lambda m: "1" if m[0] == "0" else "0", good_sums), encoding="ascii")
        with ThreadingHTTPServer(("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=str(served))) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            base = f"http://127.0.0.1:{server.server_port}"
            try:
                verify_assets(assets, base, args.tag, work, bad_base=base + "/bad")
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
