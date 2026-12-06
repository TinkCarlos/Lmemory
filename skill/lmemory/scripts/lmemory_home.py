"""Minimal path helpers for thin Python shims."""
from __future__ import annotations
import os
from pathlib import Path

def vault_file() -> Path:
    raw = os.environ.get("LMEMORY_VAULT_FILE", "").strip()
    if raw:
        return Path(raw).expanduser()
    cfg = Path(os.environ.get("XDG_CONFIG_HOME") or "~/.config").expanduser()
    return cfg / "lmemory" / "vault"

def remember(vault: Path) -> Path:
    vf = vault_file()
    vf.parent.mkdir(parents=True, exist_ok=True)
    canon = str(Path(vault).expanduser().resolve())
    vf.write_text(f"{canon}\n", encoding="utf-8")
    return vf

def vault_path(explicit: str | None = None) -> str:
    if explicit:
        return str(Path(explicit).expanduser())
    for k in ("LMEMORY_VAULT", "OBSIDIAN_VAULT"):
        v = os.environ.get(k, "").strip()
        if v:
            return str(Path(v).expanduser())
    rec = vault_file()
    if rec.is_file():
        return rec.read_text(encoding="utf-8").strip()
    return ""

def state_dir() -> Path:
    return Path(os.environ.get("LMEMORY_STATE_DIR") or "~/.local/state/lmemory").expanduser()
