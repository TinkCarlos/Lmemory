#!/usr/bin/env python3
"""Thin Rust forwarding shim -> `lmemory import` with minimal state/eval helpers."""
from __future__ import annotations
import contextlib, json, os
from pathlib import Path
from _rust_shim import exec_rust

MARK = "lmemory-import"
FOLDER = "05 时间日志/会话摘录"
DIGEST_HEADS = ("## 定了什么", "## What was decided", "## 现在有效的")

def state_file() -> Path:
    d = os.environ.get("LMEMORY_STATE_DIR") or str(Path.home() / ".local/state/lmemory")
    return Path(d).expanduser() / "import.json"

def load_state() -> dict:
    try:
        return json.loads(state_file().read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}

def save_state(state: dict) -> Path:
    sf = state_file()
    sf.parent.mkdir(parents=True, exist_ok=True)
    sf.write_text(json.dumps(state, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return sf

def agy_workspaces(meta_path: Path) -> dict[str, list[str]]:
    try:
        data = json.loads(Path(meta_path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    out: dict[str, list[str]] = {}
    for sid, row in (data.get("conversations") or {}).items():
        uris = ((row or {}).get("summary") or {}).get("WorkspaceURIs") or []
        if uris:
            out[str(sid)] = [str(u) for u in uris if u]
    return out

@contextlib.contextmanager
def hold_lock():
    yield

def main(argv=None) -> int:
    return exec_rust("import", argv)

if __name__ == "__main__":
    raise SystemExit(main())
