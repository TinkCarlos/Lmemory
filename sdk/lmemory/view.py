"""Thin Python wrapper delegating `lmemory view` to Rust binary."""
from __future__ import annotations
import subprocess, sys
from .cli import _find_rust_bin

def run(vault: str | None, port: int = 0, open_browser: bool = False, demo: bool = False, verbose: bool = False, lang: str = "en") -> int:
    rbin = _find_rust_bin()
    if not rbin:
        print("lmemory Rust binary not found", file=sys.stderr)
        return 1
    args = [rbin]
    if vault:
        args.extend(["--vault", str(vault)])
    args.extend(["view", "--port", str(port), "--lang", lang])
    if open_browser:
        args.append("--open")
    if demo:
        args.append("--demo")
    if verbose:
        args.append("--verbose")
    return subprocess.run(args).returncode
