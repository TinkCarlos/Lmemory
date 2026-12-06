#!/usr/bin/env python3
"""Thin Rust forwarding shim -> `lmemory propose-aliases`."""
import sys
from _rust_shim import exec_rust

def main(argv=None) -> int:
    return exec_rust("propose-aliases", argv)

if __name__ == "__main__":
    raise SystemExit(main())
