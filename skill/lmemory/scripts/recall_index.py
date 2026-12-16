#!/usr/bin/env python3
"""Thin recall wrapper delegating to `lmemory recall --json`."""
from __future__ import annotations
import json, re, unicodedata
from _rust_shim import exec_rust, run_rust

ASK_LINE = re.compile(r"^- \*\*(?:问|Q)\*\*(?:\s*[（(]([^）)\n]*)[）)])?\s*[：:]\s?(.*)$")
ANSWER_LINE = re.compile(r"^\s+\*\*(?:答|A)\*\*[：:]\s?(.*)$")
CAPTURE_HEAD = re.compile(r"^## (?:摘录(?:[（( ]|$)|Excerpt(?:[（( ]|$)|补录原对话\s*$)")

def split_frontmatter(text: str) -> tuple[dict[str, str], str]:
    text = (text or "").replace("\r\n", "\n")
    if not text.startswith("---\n"):
        return {}, text
    end = text.find("\n---", 4)
    if end < 0:
        return {}, text
    meta: dict[str, str] = {}
    for line in text[4:end].splitlines():
        if ":" in line and not line.startswith((" ", "-", "\t")):
            k, _, v = line.partition(":")
            k, v = k.strip(), v.strip()
            meta[k] = v[1:-1] if k == "project_root" and len(v) >= 2 and v[0] in "\"'" and v[0] == v[-1] else v.strip('"').strip("'")
    return meta, text[end + 4:].lstrip("-\n")

def history_key(text: str) -> str:
    clean = " ".join(unicodedata.normalize("NFKC", text).casefold().replace("`", "").replace("**", "").lstrip(" #-–>*").rstrip("。！？!?").split())
    return re.sub(r"(?<=[\u3400-\u9fff]) (?=[\u3400-\u9fff])", "", clean)

def session_turns(text: str, role_lines: bool = False, captured_only: bool = False, only_key: str | None = None):
    ask, reply, first, quote, when = None, [], 0, "", ""
    active, explicit_roles = not captured_only, role_lines
    for number, line in enumerate(text.replace("\r\n", "\n").split("\n"), 1):
        if captured_only and line.startswith("## "):
            if ask is not None:
                yield ask, " ".join(reply), first, quote, when
            ask = None
            active = bool(CAPTURE_HEAD.match(line))
            explicit_roles = role_lines or line.rstrip() == "## 补录原对话"
        if not active:
            continue
        m = ASK_LINE.match(line)
        if m:
            if ask is not None:
                yield ask, " ".join(reply), first, quote, when
            ask, reply, first, quote, when = m[2], [], 0, "", m[1] or ""
            if only_key is not None and history_key(ask) != only_key:
                ask = None
            continue
        if ask is None:
            continue
        a = ANSWER_LINE.match(line) if not explicit_roles or line.startswith("  **") else None
        if a or (line.startswith("  ") and first):
            said = (a[1] if a else line).strip()
            reply.append(said)
            if not quote and said:
                first, quote = number, said
            elif a and not first:
                first = number
        elif line.startswith("  ") and line.strip():
            ask += "\n" + line.strip()
    if ask is not None:
        yield ask, " ".join(reply), first, quote, when

def recall(vault, query: str, scope: str = "", limit: int = 5, lines: int = 1, assoc: bool = True, **_) -> dict:
    args = ["--vault", str(vault), "--query", query, "--limit", str(limit), "--lines", str(lines), "--json"]
    if scope:
        args.extend(["--scope", scope])
    res = run_rust("recall", args)
    if res.returncode != 0:
        raise RuntimeError((res.stderr or res.stdout or f"recall exited {res.returncode}").strip()[-2000:])
    return json.loads(res.stdout)

def main(argv=None) -> int:
    return exec_rust("recall", argv)

if __name__ == "__main__":
    raise SystemExit(main())
