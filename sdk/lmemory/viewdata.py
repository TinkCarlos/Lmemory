"""Read-only data layer wrapper behind `lmemory view` (delegates to Rust `lmemory`)."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from types import SimpleNamespace

from . import router_dir
from .cli import _find_rust_bin

MAX_LIST = 200
SEARCH_CAP = 1000
BODY_MAX = 400_000
REPORT = "90 系统文件/自动化/夜间维护.md"
CORRECTIONS = "90 系统文件/Agent记忆/纠错与取代记录.md"
LEARNED = "90 系统文件/自动化/下意识触发词-自学习.psv"


def mods() -> SimpleNamespace:
    import sys
    here = str(router_dir())
    if here not in sys.path:
        sys.path.insert(0, here)
    import recall_index
    import zones
    return SimpleNamespace(ri=recall_index, zones=zones)


class Store:
    def __init__(self, vault: Path) -> None:
        self.vault = Path(vault)
        self.lang = "en"

    def refresh(self, force: bool = False) -> dict:
        rbin = _find_rust_bin()
        if not rbin:
            return {}
        args = [rbin, "--vault", str(self.vault), "recall", "--stats"]
        if force:
            args.append("--rebuild")
        r = subprocess.run(args, capture_output=True, text=True)
        return json.loads(r.stdout) if r.returncode == 0 and r.stdout.strip().startswith("{") else {}
