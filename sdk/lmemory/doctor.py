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
    vault_kw = kwargs.get("vault")
    i = 0
    while i < len(args):
        a = str(args[i])
        if a == "--vault" and i + 1 < len(args):
            argv.extend(["--vault", str(args[i + 1])])
            vault_kw = None
            i += 2
            continue
        if a == "--json":
            if "--json" not in argv:
                argv.append("--json")
        elif i == 0 and a and not a.startswith("-"):
            argv.extend(["--vault", a])
            vault_kw = None
        i += 1
    if vault_kw:
        argv.extend(["--vault", str(vault_kw)])
    if kwargs.get("as_json") and "--json" not in argv:
        argv.append("--json")
    return subprocess.run(argv).returncode
