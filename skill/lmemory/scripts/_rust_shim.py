"""Thin Python forwarding shim to the native Rust `lmemory` engine."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[3]


def find_rust_bin() -> str | None:
    if os.environ.get("LMEMORY_FORCE_PYTHON") == "1":
        return None
    here = Path(__file__).resolve().parent
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    cands = [
        os.environ.get("LMEMORY_RUST_BIN", ""),
        str(_REPO_ROOT / "target" / "release" / exe),
        str(here / "bin" / exe),
        str(Path.home() / ".local" / "bin" / exe),
        shutil.which("lmemory") or "",
    ]
    for raw in cands:
        if not raw:
            continue
        p = Path(raw).expanduser()
        try:
            if p.is_file() and os.access(p, os.X_OK):
                with p.open("rb") as fh:
                    if fh.read(2) not in (b"", b"#!"):
                        return str(p)
        except OSError:
            continue
    return None


def exec_rust(subcmd: str, args: list[str] | None = None) -> int:
    rbin = find_rust_bin()
    if not rbin:
        print("lmemory native Rust binary not found; build with `cargo build --release` or set LMEMORY_RUST_BIN", file=sys.stderr)
        return 1
    argv = [subcmd] + (list(sys.argv[1:]) if args is None else list(args))
    if args is None and os.name != "nt":
        os.execv(rbin, [rbin, *argv])
    return subprocess.run([rbin, *argv]).returncode


def run_rust(subcmd: str, args: list[str] | None = None, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    rbin = find_rust_bin()
    if not rbin:
        raise RuntimeError("lmemory native Rust binary not found")
    argv = [rbin, subcmd] + list(args or [])
    return subprocess.run(argv, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL)
