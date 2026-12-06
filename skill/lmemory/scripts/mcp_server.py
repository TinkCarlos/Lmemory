#!/usr/bin/env python3
"""Thin MCP server & note wrapper forwarding to `lmemory mcp|note`."""
from __future__ import annotations
from _rust_shim import exec_rust, run_rust

def note(args: dict) -> tuple[str, bool]:
    text = str((args or {}).get("text", "")).strip()
    kind = str((args or {}).get("kind", "note")).strip() or "note"
    if not text:
        return ("text is required", True)
    res = run_rust("note", ["--kind", kind, text])
    if res.returncode != 0:
        return ((res.stderr or res.stdout or "note failed").strip(), True)
    return (res.stdout.strip(), False)

def main(argv=None) -> int:
    return exec_rust("mcp", argv)

if __name__ == "__main__":
    raise SystemExit(main())
