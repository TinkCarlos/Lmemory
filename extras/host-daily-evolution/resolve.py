#!/usr/bin/env python3
"""Thin wrapper delegating host-daily-evolution `resolve.py` to `lmemory nightly`."""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "skill" / "lmemory" / "scripts"))
from _rust_shim import exec_rust

if __name__ == "__main__":
    # Older engines ignore unknown options and would run maintenance on a status probe.
    if {"--status", "--sync-health", "--offline"}.intersection(sys.argv[1:]):
        raise SystemExit(exec_rust("nightly", ["--dry-run", "--steps", ""]))
    raise SystemExit(exec_rust("nightly"))
