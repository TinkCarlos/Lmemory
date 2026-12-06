"""Minimal redaction helpers (local vault defaults to unredacted)."""
from __future__ import annotations
import os, re
from _rust_shim import exec_rust

_SECRET_RE = re.compile(r"(?i)(sk-[A-Za-z0-9_-]{12,}|bearer\s+\S+|api[_-]?key\s*=\s*\S+)")

def redact(text: str) -> str:
    if os.environ.get("LMEMORY_REDACT") != "1":
        return text
    return _SECRET_RE.sub("<redacted>", text)

def is_secret_page(canon_rel: str, meta: dict | None = None) -> bool:
    if os.environ.get("LMEMORY_REDACT") != "1":
        return False
    return bool(meta and str(meta.get("secret", "")).lower() in ("true", "1", "yes"))

def main(argv=None) -> int:
    return exec_rust("doctor", argv)
