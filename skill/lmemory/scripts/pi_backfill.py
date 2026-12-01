"""Pi's opt-in, local-only history pilot. No hooks, model calls, or Git writes."""
from __future__ import annotations

import os
import re
import secrets
import stat
import sys
from collections import defaultdict
from contextlib import suppress
from datetime import date, datetime, timedelta
from pathlib import Path
from uuid import UUID

import import_sessions as sessions
import zones
from lmemory_redact import human_words, is_secret_page, redact

FOLDER = f"{sessions.FOLDER}/Pi"
DIGEST_HEADS = (*sessions.DIGEST_HEADS, "## 现在有效的、被取代的（模型整理，待你确认）")
EXCERPT_HEAD_RE = re.compile(r"^## (?:摘录|Excerpt)\b")


def message_text(message: dict) -> str:
    blocks = message.get("content")
    if isinstance(blocks, str):
        return blocks
    if not isinstance(blocks, list):
        return ""
    return "\n".join(b["text"] for b in blocks if isinstance(b, dict) and b.get("type") == "text"
                     and isinstance(b.get("text"), str))


def read_session(path: Path) -> dict | None:
    with path.open(encoding="utf-8", errors="replace") as stream:
        entries = sessions.json_rows(stream)
        header = next(entries, {})
        if header.get("type") != "session":
            return None
        # A fork copies old turns. Only import questions written after the fork was created.
        forked_at = sessions._dt(header.get("timestamp", "")) if header.get("parentSession") else None
        if header.get("parentSession") and forked_at is None:
            return None
        try:
            sid = str(UUID(str(header.get("id", ""))))
        except ValueError:
            return None
        branch = active_branch(entries)
    return {"id": sid, "cwd": str(header.get("cwd") or ""),
            "turns": completed_turns(branch, forked_at)}


def active_branch(entries) -> list[dict]:
    by_id: dict[str, dict] = {}
    leaf = None
    for row in entries:
        msg = row.get("message")
        if isinstance(msg, dict) and msg.get("role") == "user" and sessions.NO_CAPTURE.search(message_text(msg)):
            return []  # Opt-out also applies when it is on an abandoned branch.
        key = row.get("id")
        if isinstance(key, str) and key and "parentId" in row:
            by_id[key] = row
            leaf = key
    # Pi stores a tree. Follow only the last persisted branch, not earlier alternatives or tool results.
    branch = []
    while isinstance(leaf, str) and leaf in by_id:
        row = by_id.pop(leaf)
        branch.append(row)
        leaf = row["parentId"]
    return branch[::-1] if leaf is None else []  # Broken chains cannot be paired reliably.


def user_text(message: dict) -> str:
    ask = human_words(message_text(message))
    if (sessions.NOISE.match(ask) or ask.startswith("<skill name=")
            or (ask.startswith("Background subagent job ") and " finished" in ask.split("\n", 1)[0])):
        return ""
    return ask


def completed_turns(branch: list[dict], forked_at: datetime | None) -> list[dict]:
    turns = []
    turn: dict = {}
    for row in branch:
        msg = row.get("message")
        if row.get("type") != "message" or not isinstance(msg, dict):
            continue
        if msg.get("role") == "user":
            if turn.get("answer"):
                turns.append(turn)
                turn = {}
            ts = str(row.get("timestamp", ""))
            when = sessions._dt(ts)
            if when is None or (forked_at is not None and when < forked_at):
                turn = {}
                continue
            ask = user_text(msg)
            if not ask:
                continue
            if turn:
                turn["questions"].append(ask)
            else:
                turn = {"ts": ts, "ask": ask, "questions": [ask], "answer": ""}
        elif turn and msg.get("role") == "assistant":
            if msg.get("stopReason") == "stop":
                turn["answer"] = message_text(msg).strip()
            else:
                # Keep the active turn so a retry/continuation in the same turn can still finish;
                # an unfinished tail turn is dropped by the final `if turn.get("answer")` check.
                turn["answer"] = ""
    if turn.get("answer"):
        turns.append(turn)
    return turns


def _parse_frontmatter(text: str) -> dict[str, str]:
    norm = text.replace("\r\n", "\n")
    if not norm.startswith("---\n") or "\n---" not in norm[4:]:
        return {}
    meta: dict[str, str] = {}
    for line in norm[4:norm.index("\n---", 4)].splitlines():
        if ":" in line and not line.startswith((" ", "-", "\t")):
            k, v = line.split(":", 1)
            meta[k.strip()] = v.strip()
    return meta


def _excerpt_section(text: str) -> str:
    norm = text.replace("\r\n", "\n")
    for sec in re.split(r"(?m)(?=^##[ \t])", norm):
        if EXCERPT_HEAD_RE.match(sec.partition("\n")[0].strip()):
            return sec.strip()
    return ""


def _extract_preserved(text: str) -> tuple[str, int | None, list[str], dict[str, str]]:
    """Extract (digest body, digest_turns, manual `##` sections, frontmatter) from an existing note."""
    norm = text.replace("\r\n", "\n")
    meta = _parse_frontmatter(norm)
    body = norm.split("\n---", 1)[1] if norm.startswith("---\n") and "\n---" in norm[4:] else norm
    digest = ""
    manual: list[str] = []
    for sec in re.split(r"(?m)(?=^##[ \t])", body):
        first_line = sec.partition("\n")[0].strip()
        if not first_line.startswith("## "):
            continue
        if first_line in DIGEST_HEADS:
            digest = sec.partition("\n")[2].strip()
        elif EXCERPT_HEAD_RE.match(first_line):
            continue
        else:
            manual.append(sec.strip("\n"))
    covers: int | None = None
    if digest:
        raw_covers = meta.get("digest_turns", "") or meta.get("turns", "")
        if raw_covers.isdigit():
            covers = int(raw_covers)
    return digest, covers, manual, meta


def _merge_page(entry: dict, lang: str, existing_text: str | None, target_name: str) -> tuple[str | None, bool]:
    """Return (text_to_write or None if unchanged/foreign, is_update)."""
    if existing_text is None:
        return sessions.render(entry, lang=lang, local_only=True), False
    digest, covers, manual, meta = _extract_preserved(existing_text)
    if meta.get("source") != sessions.MARK:
        return None, False
    merged_entry = dict(entry)
    if meta.get("superseded_by"):
        merged_entry["superseded_by"] = meta["superseded_by"]
    rendered = sessions.render(merged_entry, digest=digest, covers=covers, lang=lang, local_only=True)
    if is_secret_page(target_name, meta):
        rendered = rendered.replace("---\n", "---\nsecret: true\n", 1)
    if manual:
        rendered = rendered.rstrip("\n") + "\n\n" + "\n\n".join(redact(s) for s in manual) + "\n"
    if rendered == existing_text:
        return None, False
    if (meta.get("turns") == str(len(entry["turns"]))
            and bool(meta.get("project_root")) == bool(entry.get("root"))
            and _excerpt_section(rendered) == _excerpt_section(existing_text)):
        return None, False
    return rendered, True


def open_folder(base: int, parts: tuple[str, ...], *, create: bool = False) -> int:
    """Walk from a pinned directory, refusing symlinks in every component."""
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.dup(base)
    try:
        for part in parts:
            if create:
                with suppress(FileExistsError):
                    os.mkdir(part, mode=0o700, dir_fd=fd)
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def publish_page(vault: int, parts: tuple[str, ...], target: str, entry: dict, lang: str) -> tuple[str, bool]:
    """Publish a new note or incrementally update an existing lmemory-import note without following symlinks.
    Returns (outcome: 'new'|'updated'|'existing', cleanup_failed)."""
    directory = open_folder(vault, parts, create=True)
    try:
        existing_text: str | None = None
        try:
            st = os.stat(target, dir_fd=directory, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            if not stat.S_ISREG(st.st_mode):
                return "existing", False
            rfd = os.open(target, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=directory)
            with os.fdopen(rfd, "r", encoding="utf-8", errors="replace") as stream:
                existing_text = stream.read()
        text, is_update = _merge_page(entry, lang, existing_text, target)
        if text is None:
            return "existing", False
        name = ".pi-backfill-" + secrets.token_hex(12)
        fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
        outcome = "existing"
        cleanup_failed = False
        need_unlink = True
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as stream:
                stream.write(text)
            if is_update:
                os.replace(name, target, src_dir_fd=directory, dst_dir_fd=directory)
                need_unlink = False
                outcome = "updated"
            else:
                try:
                    os.link(name, target, src_dir_fd=directory, dst_dir_fd=directory)
                except FileExistsError:
                    pass
                else:
                    outcome = "new"
        finally:
            if need_unlink:
                try:
                    os.unlink(name, dir_fd=directory)
                except OSError:
                    cleanup_failed = True
                    print("Pi backfill could not remove a private .pi-backfill-* temporary file.", file=sys.stderr)
        return outcome, cleanup_failed
    finally:
        os.close(directory)


def run(vault: Path, root: Path, dry_run: bool) -> dict:
    if os.name != "posix":
        raise ValueError("Pi backfill is a macOS/Linux pilot")
    vault = vault.absolute()
    if ".." in vault.parts:
        raise ValueError("Pi backfill requires an absolute vault path without '..'")
    if dry_run:
        return backfill(vault, root, None)
    root_fd = os.open(vault.anchor, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        vault_fd = open_folder(root_fd, vault.parts[1:])
    finally:
        os.close(root_fd)
    try:
        return backfill(vault, root, vault_fd)
    finally:
        os.close(vault_fd)


def backfill(vault: Path, root: Path, vault_fd: int | None) -> dict:
    dry_run = vault_fd is None
    today = date.today()
    first = today - timedelta(days=6)
    cutoff = datetime.combine(first, datetime.min.time()).timestamp()
    counts = {"host": "pi", "mode": "dry-run" if dry_run else "local", "pages": 0, "updated": 0, "existing": 0, "turns": 0}
    if not root.is_dir():
        return {**counts, "status": "no-pi-history"}
    folder = zones.path(vault, FOLDER)
    if not folder.resolve().is_relative_to(vault.resolve()):
        raise ValueError("Pi excerpts must stay inside the memory folder")
    parts = folder.relative_to(vault).parts
    if ".." in parts:
        raise ValueError("Pi excerpts must stay inside the memory folder")
    roots_out = list(sessions.load_state().get("exclude_roots") or [])
    lang = zones.lang(vault)
    seen: set[Path] = set()
    # Pi's top-level project/session layout excludes nested worker transcripts.
    for path in sorted(root.glob("*/*.jsonl")):
        if path.is_symlink() or path.parent.is_symlink() or path.stat().st_mtime < cutoff:
            continue
        parsed = read_session(path)
        if not parsed or not parsed["turns"] or sessions.excluded(parsed, roots_out):
            continue
        days: dict[date, list[dict]] = defaultdict(list)
        for turn in parsed["turns"]:
            day = sessions.local_day(turn["ts"])
            if day and first <= day <= today:
                days[day].append(turn)
        for day, turns in days.items():
            target = folder / f"{day.isoformat()}-pi-{parsed['id']}.md"
            if target in seen:
                continue
            seen.add(target)
            entry = {"agent": "pi", "id": parsed["id"], "day": day, "turns": turns,
                     "project": sessions.clean(Path(parsed["cwd"]).name, 80).replace("\n", " ") if parsed["cwd"] else "",
                     "root": sessions.project_root(parsed["cwd"]) if parsed["cwd"] else "",
                     "title": sessions.clean(turns[0]["ask"], 60).split("\n", 1)[0]}
            if vault_fd is None:
                if target.is_symlink():
                    outcome = "existing"
                elif target.is_file():
                    merged, is_update = _merge_page(entry, lang, target.read_text(encoding="utf-8", errors="replace"),
                                                    target.name)
                    outcome = "updated" if (merged is not None and is_update) else "existing"
                elif target.exists():
                    outcome = "existing"
                else:
                    outcome = "new"
            else:
                outcome, cleanup_failed = publish_page(vault_fd, parts, target.name, entry, lang)
                if cleanup_failed:
                    counts["cleanup_errors"] = counts.get("cleanup_errors", 0) + 1
            if outcome in ("new", "updated"):
                counts["pages"] += 1
                counts["turns"] += len(turns)
                if outcome == "updated":
                    counts["updated"] += 1
            else:
                counts["existing"] += 1
    return counts
