#!/usr/bin/env python3
"""Antigravity hook adapter forwarding live hooks to Rust `lmemory agy-hook`."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

STATE_ROOT = Path(os.environ.get("AGY_HOOK_STATE_DIR") or Path.home() / ".gemini/config/hooks/state")
USER_REQ_RE = re.compile(r"<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>")
META_RE = re.compile(r"<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>[\s\S]*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>")
HARNESS_WRAP_RE = re.compile(
    r"^(?:<(?:t3_code_instructions|runtime_info)\b[^>]*>[\s\S]*?</(?:t3_code_instructions|runtime_info)>\s*)*"
    r"<user_request>([\s\S]*)</user_request>"
    r"(?:\s*<(?:t3_code_instructions|runtime_info)\b[^>]*>[\s\S]*?</(?:t3_code_instructions|runtime_info)>)*\s*$"
)
MACHINE_RE = re.compile(
    r"^\s*(?:\[plan review(?:\s+due)?\]|<(?:hook_prompt|system-reminder|task-notification)\b)",
    re.I,
)


def _out(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")


def _find_rust_bin() -> str | None:
    if os.environ.get("LMEMORY_FORCE_PYTHON") == "1":
        return None
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    repo_bin = Path(__file__).resolve().parents[2] / "target" / "release" / exe
    legacy = str(Path.home() / ".local/bin" / exe) if os.name != "nt" else ""
    for raw in (os.environ.get("LMEMORY_RUST_BIN", ""), str(repo_bin),
                str(Path.home() / ".local/share/lmemory/bin" / exe), legacy):
        if raw and Path(raw).expanduser().is_file():
            return str(Path(raw).expanduser())
    return None


def _extract_user_text(raw: str) -> str:
    if not raw:
        return ""
    cleaned = META_RE.sub("", str(raw))
    matches = USER_REQ_RE.findall(cleaned)
    body = "\n".join(m.strip() for m in matches if m.strip()) if matches else cleaned.strip()
    if "<user_request>" not in body:
        return body
    m = HARNESS_WRAP_RE.match(body)
    return m.group(1).strip() if m else body


def _latest_step_key(payload: dict) -> str | None:
    tpath = Path(str(payload.get("transcriptPath") or ""))
    if not tpath.is_file():
        return None
    size = tpath.stat().st_size
    for max_bytes in (512_000, 2_000_000, 8_000_000, 16_000_000):
        with tpath.open("rb") as fh:
            fh.seek(max(0, size - max_bytes))
            raw = fh.read().decode("utf-8", errors="replace")
        lines = raw.splitlines()[1:] if size > max_bytes else raw.splitlines()
        for line in reversed(lines):
            try:
                d = json.loads(line)
            except ValueError:
                continue
            if isinstance(d, dict) and d.get("type") == "USER_INPUT" and d.get("source") in ("USER_EXPLICIT", None):
                if d.get("step_index") is not None:
                    return f"step:{d['step_index']}"
        if size <= max_bytes:
            break
    return None


def _turn_keys(payload: dict, scan: dict | None = None) -> dict:
    step_num = scan.get("latest_user_step") if isinstance(scan, dict) else None
    step_key = f"step:{step_num}" if step_num is not None else _latest_step_key(payload)
    raw_input = str(payload.get("lastUserInput") or "")
    normalized = _extract_user_text(raw_input) or raw_input
    digest = hashlib.sha256(normalized.encode("utf-8", errors="replace")).hexdigest()[:16]
    outer_meta = "\n".join(m.group(0).strip() for m in META_RE.finditer(raw_input)).strip()
    meta_digest = hashlib.sha256(outer_meta.encode("utf-8", errors="replace")).hexdigest()[:16] if outer_meta else None
    init_steps = payload.get("initialNumSteps")
    init_key = f"init:{init_steps}:{digest}" if init_steps is not None else None
    return {"stepKey": step_key, "initKey": init_key, "digest": digest, "metaDigest": meta_digest, "fallbackKey": step_key or init_key or f"raw:{digest}"}


def _dedupe_turn(tool: str, conv_id: str, payload: dict, scan: dict | None = None) -> bool:
    cur = _turn_keys(payload, scan)
    cid = hashlib.sha256((conv_id or "default").encode("utf-8")).hexdigest()[:16]
    sf = STATE_ROOT / tool / f"turn-{cid}.json"
    try:
        prev = json.loads(sf.read_text(encoding="utf-8"))
        if isinstance(prev, dict) and (
            (cur["initKey"] and prev.get("initKey") == cur["initKey"])
            or (cur["stepKey"] and prev.get("stepKey") == cur["stepKey"])
            or (cur["metaDigest"] and prev.get("metaDigest") == cur["metaDigest"] and prev.get("digest") == cur["digest"])
            or prev.get("fallbackKey") == cur["fallbackKey"]
        ):
            return False
    except (OSError, ValueError):
        pass
    sf.parent.mkdir(parents=True, exist_ok=True)
    sf.write_text(json.dumps(cur), encoding="utf-8")
    return True


def _read_antigravity_turns(tpath: Path) -> list[dict]:
    full = tpath.with_name("transcript_full.jsonl")
    src = full if full.is_file() else tpath
    turns: list[dict] = []
    for line in src.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            d = json.loads(line)
        except ValueError:
            continue
        if not isinstance(d, dict):
            continue
        if d.get("type") == "USER_INPUT" and d.get("source") in ("USER_EXPLICIT", None):
            ask = _extract_user_text(str(d.get("content") or "")).strip()
            if ask and not MACHINE_RE.match(ask):
                turns.append({"ts": str(d.get("created_at") or ""), "ask": ask, "answer": ""})
        elif d.get("type") == "PLANNER_RESPONSE" and turns:
            ans = str(d.get("content") or "").strip()
            if ans:
                turns[-1]["answer"] = ans
    return turns


def _forward(subcmd: str, payload: dict | None = None, extra: list[str] | None = None) -> int:
    rbin = _find_rust_bin()
    if not rbin:
        _out({})
        return 0
    env = dict(os.environ)
    env["AGY_HOOK_STATE_DIR"] = str(STATE_ROOT)
    argv = [rbin, "agy-hook", subcmd] + list(extra or [])
    stdin_s = json.dumps(payload or {}, ensure_ascii=False) if payload is not None else None
    res = subprocess.run(argv, input=stdin_s, text=True, capture_output=True, env=env)
    if res.stdout.strip():
        sys.stdout.write(res.stdout)
    elif subcmd != "import-bg":
        _out({})
    return 0


def cmd_start(payload: dict) -> int:
    return _forward("start", payload)


def cmd_prompt(payload: dict) -> int:
    raw = str(payload.get("lastUserInput") or "")
    if not raw.strip() or MACHINE_RE.match(raw) or os.environ.get("LMEMORY_IN_DISTILL"):
        _out({})
        return 0
    return _forward("prompt", payload)


def cmd_stop(payload: dict) -> int:
    tpath = str(payload.get("transcriptPath") or "")
    cid = str(payload.get("conversationId") or "")
    cwd = str(payload.get("cwd") or payload.get("workspace") or "")
    st_dir = Path(os.environ.get("LMEMORY_STATE_DIR") or Path.home() / ".local/state/lmemory").expanduser()
    consented = False
    try:
        consented = bool(json.loads((st_dir / "import.json").read_text(encoding="utf-8")).get("consent"))
    except (OSError, ValueError):
        consented = False
    rbin = _find_rust_bin()
    if rbin and tpath and Path(tpath).is_file() and consented and not os.environ.get("LMEMORY_IN_DISTILL") and os.environ.get("LMEMORY_NO_CAPTURE") != "1":
        env = dict(os.environ)
        env["AGY_HOOK_STATE_DIR"] = str(STATE_ROOT)
        subprocess.Popen([rbin, "agy-hook", "import-bg", tpath, cid, cwd, "stop"], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    _out({})
    return 0


def cmd_import_bg(argv: list[str]) -> int:
    return _forward("import-bg", None, argv)


def main() -> int:
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "import-bg":
        return cmd_import_bg(sys.argv[2:])
    try:
        payload = json.loads(sys.stdin.read() or "{}")
    except ValueError:
        payload = {}
    pl = payload if isinstance(payload, dict) else {}
    return {"start": cmd_start, "prompt": cmd_prompt, "stop": cmd_stop}.get(cmd, lambda p: _forward(cmd, p))(pl)


if __name__ == "__main__":
    raise SystemExit(main())
