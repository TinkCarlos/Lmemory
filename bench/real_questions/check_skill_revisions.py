"""Check version pinning against existing, authorized local skill snapshots.

This command makes no adoption request and never treats a read as a success.
The current directory and each older directory must contain unmodified Markdown
skills from one real project. Use a copy of its existing import consent file.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def manifest(vault, project):
    entries = {}
    for page in vault.rglob("*.md"):
        require(not page.is_symlink(), "linked skill file")
        parts = page.read_text(encoding="utf-8").split("---", 2)
        if len(parts) < 3 or parts[0].strip():
            continue
        meta = {k: v.strip().strip('"') for k, v in re.findall(
            r"(?m)^([a-z_]+):[ \t]*([^\n]*)$", parts[1])}
        if (meta.get("type") != "lmemory-skill" or meta.get("status") != "active"
                or meta.get("project_root") != project):
            continue
        require(meta.get("secret", "").lower() not in ("true", "1", "yes"), "sensitive page")
        key, version = meta["skill_id"], meta["version"]
        require(key not in entries and version.isdecimal() and int(version) > 0, "ambiguous version")
        entries[key] = int(version)
    require(entries, "no versioned project skills")
    return entries


def snapshot(path):
    return {f.relative_to(path): (f.stat().st_mtime_ns, hashlib.sha256(f.read_bytes()).digest())
            for f in path.rglob("*") if f.is_file() and not f.is_symlink()}


def verify(binary, vault, project, current, previous, env, mode):
    opts = dict(env, LMEMORY_ASSIST="on" if mode == "strict" else mode,
                LMEMORY_STRICT=str(int(mode == "strict")))
    before = snapshot(vault), snapshot(Path(env["LMEMORY_STATE_DIR"]))
    with subprocess.Popen([binary, "--vault", vault, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8", env=opts) as proc:
        def call(method, params):
            req = dict(jsonrpc="2.0", id=1, method=method, params=params)
            proc.stdin.write(json.dumps(req) + "\n")
            proc.stdin.flush()
            return json.loads(proc.stdout.readline())["result"]

        call("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                                clientInfo=dict(name="skill-revision-check", version="1")))

        def read(ident, stale=False):
            reply = call("tools/call", dict(name="lmemory_skill", arguments=dict(id=ident, cwd=project)))
            text = reply["content"][0]["text"]
            require(reply["isError"] == stale, "incorrect revision acceptance")
            if stale:
                require(text.startswith("skill version unavailable") and "skill_ref:" not in text,
                        "stale request returned unexpected content")
            return text

        receipts = {}
        for key, version in current.items():
            text = read(key)
            require(f"(skill_id: {key}, status: active)" in text, "wrong skill or status")
            suffix = f"\nskill_ref: {key}@v{version}"
            if mode == "on":
                require(text.endswith(suffix), "receipt does not match source revision")
                ref = text.rsplit("\n", 1)[1].removeprefix("skill_ref: ")
                require(read(ref) == text, "pinned read changed the response")
            else:
                require("\nskill_ref:" not in text, "legacy receipt changed")
            receipts[key] = hashlib.sha256(text.removesuffix(suffix).encode()).hexdigest()
        for key, version in previous:
            read(f"{key}@v{version}", stale=True)
        proc.stdin.close()
        require(proc.wait(timeout=15) == 0, "MCP exited abnormally")
    require(before == (snapshot(vault), snapshot(Path(env["LMEMORY_STATE_DIR"]))), "read changed data")
    return receipts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("binary", "current", "project", "consent"):
        parser.add_argument("--" + flag, required=True, type=Path)
    parser.add_argument("--earlier", required=True, type=Path, action="append")
    args = parser.parse_args()
    project = str(args.project.resolve(strict=True))
    registration = args.consent.read_bytes()
    consent = json.loads(registration)
    require(consent.get("consent") is True, "no capture consent")
    require(not any(Path(project).is_relative_to(Path(path).expanduser().resolve())
                    for path in consent.get("exclude_roots", []) if path), "excluded project")
    current = manifest(args.current, project)
    with tempfile.TemporaryDirectory() as tmp:
        state = Path(tmp) / "state"
        state.mkdir(mode=0o700)
        (state / "import.json").write_bytes(registration)
        env = dict(PATH=os.environ["PATH"], HOME=tmp, LMEMORY_STATE_DIR=str(state),
                   LMEMORY_CACHE_DIR=str(Path(tmp) / "cache"), LMEMORY_NO_QUERY_LOG="1",
                   LMEMORY_NO_CAPTURE="1", LMEMORY_ADAPT="off", LMEMORY_EMBED="0",
                   LMEMORY_HOST_CLI="0", HF_HUB_OFFLINE="1", LMEMORY_AUTO_SKILL_SYNC="0")
        old = set()
        for vault in args.earlier:
            earlier = manifest(vault, project)
            verify(args.binary, vault, project, earlier, (), env, "on")
            old.update((k, v) for k, v in earlier.items() if k in current and v < current[k])
        require(old, "no real previous versions to check")
        legacy = verify(args.binary, args.current, project, current, (), env, "off")
        for mode in ("shadow", "strict", "on"):
            actual = verify(args.binary, args.current, project, current, old if mode == "on" else (), env, mode)
            require(actual == legacy, "unexpected change to skill body")
    print(json.dumps({"active_versions": len(current), "earlier_rejected": len(old),
                      "unmodified": True, "modes": 4}))


if __name__ == "__main__":
    main()
