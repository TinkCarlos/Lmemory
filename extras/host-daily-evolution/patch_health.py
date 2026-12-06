#!/usr/bin/env python3
"""Thin wrapper delegating host-daily-evolution `patch_health.py` to `lmemory status`."""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "skill" / "lmemory" / "scripts"))
from _rust_shim import exec_rust

if __name__ == "__main__":
    raise SystemExit(exec_rust("status"))
