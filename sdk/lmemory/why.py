"""Thin Python wrapper delegating `lmemory why` to Rust binary."""
from __future__ import annotations
import json, subprocess, sys
from pathlib import Path
from .cli import _find_rust_bin

def run(vault: str, question: str, lang: str | None = None, as_json: bool = False) -> int:
    rbin = _find_rust_bin()
    if not rbin:
        print("lmemory Rust binary not found", file=sys.stderr)
        return 1
    args = [rbin, "--vault", str(vault), "why", question]
    if lang:
        args.extend(["--lang", lang])
    if as_json:
        args.append("--json")
    return subprocess.run(args).returncode

def explain_json(vault: str, question: str, lang: str | None = None) -> dict:
    rbin = _find_rust_bin()
    if not rbin:
        return {}
    args = [rbin, "--vault", str(vault), "why", question, "--json"]
    if lang:
        args.extend(["--lang", lang])
    r = subprocess.run(args, capture_output=True, text=True)
    return json.loads(r.stdout) if r.returncode == 0 and r.stdout.strip().startswith("{") else {}
