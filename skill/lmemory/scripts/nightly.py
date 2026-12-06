#!/usr/bin/env python3
"""Thin nightly wrapper forwarding to `lmemory nightly`."""
from __future__ import annotations
from _rust_shim import exec_rust

REPORT = "90 系统文件/自动化/夜间维护.md"

def set_frontmatter(text: str, updates: dict[str, str]) -> str:
    lines = text.splitlines()
    if len(lines) >= 3 and lines[0].strip() == "---":
        for i in range(1, len(lines)):
            if lines[i].strip() == "---":
                fm = lines[1:i]
                body = lines[i + 1:]
                for k, v in updates.items():
                    replaced = False
                    for idx, ln in enumerate(fm):
                        if ln.startswith(f"{k}:"):
                            fm[idx] = f"{k}: {v}"
                            replaced = True
                            break
                    if not replaced:
                        fm.append(f"{k}: {v}")
                return "---\n" + "\n".join(fm) + "\n---\n" + "\n".join(body) + ("\n" if text.endswith("\n") else "")
    return text

def main(argv=None) -> int:
    return exec_rust("nightly", argv)

if __name__ == "__main__":
    raise SystemExit(main())
