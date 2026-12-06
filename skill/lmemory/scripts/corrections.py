#!/usr/bin/env python3
"""Thin Rust forwarding shim -> `lmemory correct`."""
import sys
from _rust_shim import exec_rust

LOG_PAGE = "90 系统文件/Agent记忆/纠错与取代记录.md"

def main(argv=None) -> int:
    return exec_rust("correct", argv)

if __name__ == "__main__":
    raise SystemExit(main())
