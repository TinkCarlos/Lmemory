#!/usr/bin/env python3
"""Thin Rust forwarding shim -> `lmemory nightly`."""
import sys
from _rust_shim import exec_rust

def main(argv=None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    return exec_rust("nightly", raw if "--steps" in raw else ["--steps", "consolidate_topics", *raw])

if __name__ == "__main__":
    raise SystemExit(main())
