"""Validate daily notes from the vault, independently of the writer's exit code."""

from __future__ import annotations

import re
from datetime import date
from pathlib import Path

import zones

LOG_DIR = "05 时间日志"
DAY_FILE = re.compile(r"^(\d{2})[|｜](.+)\.md$")
STUB_MARKERS = ("待总结", "to-summarize", "to_summarize")


def _status_and_body(text: str) -> tuple[str, str]:
    if text.startswith("---\n"):
        header, fence, body = text[3:].partition("\n---")
        if fence:
            for line in reversed(header.splitlines()):
                key, _, value = line.partition(":")
                if key.strip() == "status":
                    return value.strip().strip("\"'").lower().replace("_", "-"), body
            return "", body
    return "", text


def classify_day(paths: list[Path]) -> tuple[str, str | None]:
    """A real note takes precedence over an empty file or a retained pending note."""
    result: tuple[str, str | None] = ("missing", None)
    for path in paths:
        status, body = _status_and_body(path.read_text(encoding="utf-8-sig", errors="replace"))
        stub = any(mark in path.name.lower() for mark in STUB_MARKERS)
        stub = stub or status == "to-summarize"
        if not stub and body.strip():
            return "sealed", path.name
        if not stub or result[0] == "missing":
            result = ("stub" if stub else "empty", path.name)
    return result


def is_sealed(vault: Path, day: date) -> bool:
    month = zones.path(vault, LOG_DIR) / day.strftime("%Y-%m")
    day_prefix = day.strftime("%d")
    paths = [
        path for path in month.glob(f"{day_prefix}*.md")
        if path.is_file() and (match := DAY_FILE.fullmatch(path.name)) and match[1] == day_prefix
    ]
    return classify_day(paths)[0] == "sealed"
