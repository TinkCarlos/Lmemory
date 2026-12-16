#!/usr/bin/env python3
"""Thin wrapper delegating host-daily-evolution `intraday_capture.py` to `lmemory import`."""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "skill" / "lmemory" / "scripts"))
from _rust_shim import exec_rust

if __name__ == "__main__":
    argv = list(sys.argv[1:])
    if "--intraday" not in argv:
        argv = ["--intraday", *argv]
    raise SystemExit(exec_rust("import", argv))
