#!/usr/bin/env python3
"""Set a frontmatter field on the daily-evolution health page. Never writes secrets."""

from __future__ import annotations

import sys
from pathlib import Path

sys.path[:0] = [
    str(Path(__file__).resolve().parents[2] / "skill/lmemory/scripts"),
    str(Path.home() / ".agents/skills/lmemory/scripts"),
]
from nightly import set_frontmatter  # noqa: E402


def main() -> None:
    if len(sys.argv) != 4:
        raise SystemExit("usage: patch_health.py HEALTH_MD field value")
    path = Path(sys.argv[1])
    field = sys.argv[2]
    value = sys.argv[3]
    if field not in {"lamp", "self_evolution_key", "lmemory_writer"}:
        raise SystemExit("field not allowed")
    if value not in {"running", "unused", "missing", "present", "dead", "unknown"}:
        raise SystemExit("value not allowed")
    set_frontmatter(path, {field: value})


if __name__ == "__main__":
    main()
