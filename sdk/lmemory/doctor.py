"""Thin wrapper delegating `lmemory doctor` to Rust binary."""
from __future__ import annotations
import subprocess, sys
from .cli import _find_rust_bin

def run(*args, **kwargs) -> int:
    rbin = _find_rust_bin()
    if not rbin:
        print("lmemory Rust binary not found", file=sys.stderr)
        return 1
    argv = [rbin, "doctor"]
    if args and args[0]:
        if "doctor" == "doctor":
            argv.extend(["--vault", str(args[0])])
        else:
            argv.extend(["--lang", str(args[0])])
    if len(args) > 1 and args[1] and "doctor" == "demo":
        argv.append("--keep")
    return subprocess.run(argv).returncode
