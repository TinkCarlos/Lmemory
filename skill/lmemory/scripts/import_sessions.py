#!/usr/bin/env python3
"""Import the agent sessions already on this machine, so the vault is useful on day one.

Reads Claude Code (`~/.claude/projects/*/*.jsonl`), Codex (`~/.codex/sessions/YYYY/MM/DD/*.jsonl`) and Cursor agent
(`~/.cursor/projects/*/agent-transcripts/<id>/<id>.jsonl`) transcripts and writes one page per session and day under `05 时间日志/会话摘录/`, named after the session's title (or its first
question): what you asked and the agent's closing answer, turn by turn. Tool calls, tool output, thinking, injected
context and headless runs (`claude -p`, `codex exec`, the nightly job itself) are dropped; every line goes through
`redact()` first, so a key that once scrolled past in a session prints as `<redacted>`.

Local by default: nothing leaves the machine, no model is called. `--distill` sends each session's excerpt (already
redacted) to the nightly model lane and puts "what was decided / what changed" at the top of its page — that line is
what an agent's question lands on. `--dry-run` says how many characters that would send before anything is sent.

A page this script did not write is never touched (`source: lmemory-import` in its frontmatter marks ours). Re-running
rewrites only our pages, so the excerpt follows the transcript; a page already distilled keeps its digest until the
session grows. Rewriting a session-day page also carries forward its manually restored `## 补录原对话` sections.
`--consent` records your yes for the nightly job, which then imports yesterday on its own; `--revoke`
takes it back. The nightly job imports nothing without that yes.

Living next to another collector. A host that already logs its sessions day by day (a `type: daily-log` page under
`05 时间日志/`, such as the one a daily-evolution job writes) gets no second copy of that work: a session the log
lists by id (`` `claude:<id>` ``, or an 8+ hex prefix) or a day the log's collector covered is matched, and
`--overlap` says what to do with it: `link` (the default) writes the turn-by-turn page and links it to the day's log
(`covered_by`), `skip` writes nothing for it. A forked or resumed session that copied an earlier one's turns is
matched by content: turns are keyed by their time and question, the longer session keeps the shared turns and the
other keeps only its own (`forked_from`); one wholly inside another gets no page.

Keeping a session out. A session with `#不记` (or `#nocapture`) in any of its questions is neither imported nor
distilled, and a page already written for it is removed; so is every session whose project root is on the
`--exclude-root` list (saved with `--consent`). `--intraday` is what a daytime timer runs: like `--nightly` it does
nothing without consent and uses the lane and distill choice recorded then, over today and yesterday.

Every turn. `--file X --local` is what the turn-end hooks (Claude Code `Stop`, Codex `Stop`, Cursor `stop`) run: the
page follows the session turn by turn, with no model call even when distilling was turned on; the session-end hook
distills. A page that was distilled when the session was shorter keeps that digest (and the turn count it covers)
until the next distill, which then sends only the new turns.

Env: `LMEMORY_CLAUDE_PROJECTS`, `LMEMORY_CODEX_SESSIONS`, `LMEMORY_CURSOR_PROJECTS` point at other transcript roots
(tests, other machines).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import defaultdict
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import zones  # noqa: E402
from lmemory_home import project_root, vault_path  # noqa: E402
from lmemory_redact import human_words, is_secret_page, redact  # noqa: E402

FOLDER = "05 时间日志/会话摘录"
PAGE_LANG = "zh"  # 库的语言（zones.lang）：英文库里召回给的 how 是英文；main() 里按库设
MARK = "lmemory-import"
ASK_MAX = 600        # 每条提问最多保留的字数
ANSWER_MAX = 900     # 每条回答最多保留的字数
PAGE_MAX = 40_000    # 一页（一个会话的一天）的摘录上限
DISTILL_MAX = 24_000
DISTILL_MIN_TURNS = 2
DISTILL_SESSIONS = 40  # 一次最多提炼多少个会话（最新的优先）
# 提问里带这个标记的会话：不导入、不提炼，已写的页删掉
NO_CAPTURE = re.compile(r"#(不记|nocapture)(?![0-9A-Za-z_])", re.I)
# 注入的上下文、命令回显、系统提醒：不是用户说的话
NOISE = re.compile(r"^\s*(<(environment_context|user_instructions|system-reminder|command-|local-command|"
                   r"task-notification|turn_aborted|permissions)|# AGENTS\.md|Caveat: The messages below|"
                   r"This session is being continued)", re.I)
TAGS = re.compile(r"<(system-reminder|ide_selection|ide_opened_file)>.*?</\1>", re.S)
UNSAFE = re.compile(r"[\\/:*?\"<>|#^\[\]\n\r\t]+")


def state_file() -> Path:
    base = Path(os.environ.get("LMEMORY_STATE_DIR") or Path.home() / ".local/state/lmemory")
    return base / "import.json"


def load_state() -> dict:
    try:
        return json.loads(state_file().read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def save_state(data: dict) -> None:
    path = state_file()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


def roots() -> dict[str, Path]:
    home = Path.home()
    return {"claude-code": Path(os.environ.get("LMEMORY_CLAUDE_PROJECTS") or home / ".claude/projects"),
            "codex": Path(os.environ.get("LMEMORY_CODEX_SESSIONS") or home / ".codex/sessions"),
            "cursor": Path(os.environ.get("LMEMORY_CURSOR_PROJECTS") or home / ".cursor/projects")}


def _dt(ts: str) -> datetime | None:
    try:
        return datetime.fromisoformat(ts.replace("Z", "+00:00")).astimezone()
    except (ValueError, AttributeError):
        return None


def local_day(ts: str) -> date | None:
    dt = _dt(ts)
    return dt.date() if dt else None


def local_hm(ts: str) -> str:
    dt = _dt(ts)
    return dt.strftime("%H:%M") if dt else "--:--"


def clean(text: str, limit: int) -> str:
    text = TAGS.sub("", text or "").strip()
    text = re.sub(r"\n{3,}", "\n\n", text)
    text = redact(text)
    if len(text) > limit:
        text = text[:limit].rstrip() + " …"
    return text


def role_lines(text: str) -> str:
    return "\n    ".join(text.replace("\r\n", "\n").splitlines())


def _texts(content, kinds: tuple[str, ...]) -> list[str]:
    if isinstance(content, str):
        return [content]
    if isinstance(content, list):
        return [c.get("text", "") for c in content if isinstance(c, dict) and c.get("type") in kinds]
    return []


def json_rows(lines):
    for line in lines:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict):
            yield row


def _lines(path: Path):
    try:
        with path.open(encoding="utf-8", errors="replace") as fh:
            yield from json_rows(fh)
    except OSError:
        return


def _add_tool(turn: dict, label: str) -> None:
    if not label:
        return
    tools = turn.setdefault("tools", [])
    if label not in tools and len(tools) < 8:
        tools.append(label)


def _claude_tools(turn: dict, content) -> None:
    if not isinstance(content, list):
        return
    for c in content:
        if not isinstance(c, dict) or c.get("type") != "tool_use":
            continue
        name = str(c.get("name") or "").strip()
        inp = c.get("input") if isinstance(c.get("input"), dict) else {}
        fp = inp.get("file_path") or inp.get("path") or ""
        label = f"{name}:{Path(str(fp)).name}" if fp and name in ("Edit", "Write", "MultiEdit", "NotebookEdit") else name
        _add_tool(turn, label)


def read_claude(path: Path) -> dict:
    """{turns: [{ts, ask, answer}], cwd, title, id} of one Claude Code transcript; empty turns for a headless run."""
    s = {"turns": [], "cwd": "", "title": "", "id": path.stem}
    modern = human = False  # 新版 transcript 会给你打的每一轮标 origin.kind=human
    for d in _lines(path):
        if d.get("type") == "queue-operation":
            modern = True
        if d.get("type") == "custom-title" and d.get("customTitle"):
            s["title"] = str(d["customTitle"])
            continue
        if d.get("isSidechain") or d.get("isMeta") or d.get("isCompactSummary") is True:
            continue
        if str(d.get("entrypoint") or "").startswith("sdk-"):
            return {**s, "turns": []}  # 无头调用（夜间任务、脚本里的 claude -p）：是自动化，不是你说的话
        origin = d.get("origin")
        if isinstance(origin, dict) and origin.get("kind") not in (None, "human"):
            continue  # 后台任务通知之类
        if isinstance(origin, dict) and origin.get("kind") == "human" and d.get("type") == "user":
            human = True
        s["cwd"] = d.get("cwd") or s["cwd"]
        msg = d.get("message") or {}
        if d.get("type") == "user":
            asks = [h for t in _texts(msg.get("content"), ("text",)) if t.strip() and not NOISE.match(t) for h in [human_words(t)] if h]
            if asks:
                s["turns"].append({"ts": d.get("timestamp", ""), "ask": "\n".join(asks), "answer": ""})
        elif d.get("type") == "assistant" and s["turns"]:
            _claude_tools(s["turns"][-1], msg.get("content"))
            said = [t for t in _texts(msg.get("content"), ("text",)) if t.strip()]
            if said:
                s["turns"][-1]["answer"] = said[-1]  # 这一轮最后说的那段，通常是结论
    if modern and not human:
        # 在桌面会话的 shell 里跑的 `claude -p` 继承了 entrypoint=claude-desktop，认不出是 sdk；但它没有一轮是人打的
        return {**s, "turns": []}
    return s


PATCH_FILES = re.compile(r"^\*\*\* (?:Update|Add|Delete) File: (.+)$", re.M)


def read_codex(path: Path) -> dict:
    s = {"turns": [], "cwd": "", "title": "", "id": path.stem}
    for d in _lines(path):
        p = d.get("payload")
        if not isinstance(p, dict):
            continue
        if d.get("type") == "session_meta":
            s["cwd"] = p.get("cwd") or s["cwd"]
            s["id"] = str(p.get("id") or s["id"])
            if "exec" in str(p.get("originator") or ""):
                return {**s, "turns": []}  # codex exec：无头自动化
            continue
        if d.get("type") == "response_item" and p.get("type") in ("function_call", "custom_tool_call") and s["turns"]:
            name = str(p.get("name") or "").strip()
            if name == "apply_patch":
                raw = str(p.get("input") or p.get("arguments") or "")
                files = [Path(f.strip()).name for f in PATCH_FILES.findall(raw)]
                for fn in files[:4]:
                    _add_tool(s["turns"][-1], f"apply_patch:{fn}")
                if not files:
                    _add_tool(s["turns"][-1], name)
            else:
                _add_tool(s["turns"][-1], name)
            continue
        if d.get("type") != "response_item" or p.get("type") != "message":
            continue
        if p.get("role") == "user":
            asks = [h for t in _texts(p.get("content"), ("input_text",)) if t.strip() and not NOISE.match(t) for h in [human_words(t)] if h]
            if asks:
                s["turns"].append({"ts": d.get("timestamp", ""), "ask": "\n".join(asks), "answer": ""})
        elif p.get("role") == "assistant" and s["turns"]:
            said = [t for t in _texts(p.get("content"), ("output_text",)) if t.strip()]
            if said:
                s["turns"][-1]["answer"] = said[-1]
    return s


# Cursor 在每条提问前面加 `<timestamp>Wednesday, Oct 8, 2026, 10:42 PM (UTC-7)</timestamp>`，问题本身包在
# `<user_query>` 里；记录本身没有时间字段
CURSOR_TS = re.compile(r"<timestamp>\s*\w+,\s*(\w{3})\w*\s+(\d{1,2}),\s*(\d{4}),\s*(\d{1,2}):(\d{2})\s*([AP]M)?"
                       r"\s*(?:\(UTC([+-]\d{1,2})(?::?(\d{2}))?\))?\s*</timestamp>", re.I)
CURSOR_QUERY = re.compile(r"<user_query>(.*?)</user_query>", re.S)
CURSOR_WRAP = re.compile(r"<(timestamp|image_files|attached_files|user_info|rules|agent_requestable_workspace_rules|"
                         r"open_and_recently_viewed_files|system_reminder|git_status)>.*?</\1>", re.S)
MONTHS = {m: i for i, m in enumerate(("jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov",
                                      "dec"), 1)}


def _cursor_ts(text: str) -> str:
    """The `<timestamp>` Cursor puts on a question, as an ISO string in UTC; "" when there is none."""
    m = CURSOR_TS.search(text)
    if not m or m.group(1).lower()[:3] not in MONTHS:
        return ""
    mon, day, year, hh, mm, ampm, oh, om = m.groups()
    hour = int(hh) % 12 + (12 if (ampm or "").upper() == "PM" else 0) if ampm else int(hh)
    off = timedelta(hours=int(oh or 0), minutes=(int(om or 0) * (-1 if (oh or "").startswith("-") else 1)))
    try:
        local = datetime(int(year), MONTHS[mon.lower()[:3]], int(day), hour, int(mm), tzinfo=timezone(off))
    except ValueError:
        return ""
    return local.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def cursor_cwd(slug: str) -> str:
    """`Users-you-code-my-app` → `/Users/you/code/my-app`: Cursor names a project folder after its path with
    `/` turned into `-`, so a name that itself has a `-` is ambiguous. Walk the disk and take the path that exists."""
    parts = [p for p in slug.split("-") if p]

    def walk(base: Path, i: int) -> Path | None:
        if i == len(parts):
            return base
        for j in range(len(parts), i, -1):  # 先试最长的名字
            nxt = base / "-".join(parts[i:j])
            if nxt.is_dir():
                found = walk(nxt, j)
                if found:
                    return found
        return None

    root = Path(Path.home().anchor or "/")
    found = walk(root, 0)
    return str(found) if found else ""


def read_cursor(path: Path) -> dict:
    """{turns, cwd, title, id} of one Cursor agent transcript (`agent-transcripts/<id>/<id>.jsonl`)."""
    s = {"turns": [], "cwd": "", "title": "", "id": path.stem}
    try:
        mtime = datetime.fromtimestamp(path.stat().st_mtime, timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")
    except OSError:
        mtime = ""
    for d in _lines(path):
        msg = d.get("message") or {}
        if d.get("role") == "user":
            raw = "\n".join(t for t in _texts(msg.get("content"), ("text",)) if t.strip())
            qs = CURSOR_QUERY.findall(raw)
            ask = "\n".join(q.strip() for q in qs) if qs else CURSOR_WRAP.sub("", raw).strip()
            ask = human_words(ask) if ask and not NOISE.match(ask) else ""  # 跨会话消息、通知、注入的内容不算你的一轮
            if ask:
                # 没有 <timestamp> 的提问记在文件最后修改的时刻上
                s["turns"].append({"ts": _cursor_ts(raw) or mtime, "ask": ask, "answer": ""})
        elif d.get("role") == "assistant" and s["turns"]:
            _claude_tools(s["turns"][-1], msg.get("content"))
            said = [t for t in _texts(msg.get("content"), ("text",)) if t.strip()]
            if said:
                s["turns"][-1]["answer"] = said[-1]
    # 记录在 `<项目目录名>/agent-transcripts/<id>/<id>.jsonl`
    up = path.parents
    if len(up) >= 3 and up[1].name == "agent-transcripts":
        s["cwd"] = cursor_cwd(up[2].name)
        s["project"] = "" if s["cwd"] or up[2].name == "empty-window" else up[2].name  # 目录已删：用记录目录名
    return s


def transcripts(since: date) -> list[tuple[str, Path]]:
    """Transcript files touched on or after `since` (mtime), oldest first."""
    cut = datetime.combine(since, datetime.min.time()).timestamp()
    found: list[tuple[float, str, Path]] = []
    for agent, root in roots().items():
        if not root.is_dir():
            continue
        for path in root.rglob("*.jsonl"):
            try:
                mtime = path.stat().st_mtime
            except OSError:
                continue
            if mtime < cut or "subagents" in path.parts:
                continue
            if agent == "cursor" and "agent-transcripts" not in path.parts:
                continue  # ~/.cursor/projects 下还有别的 JSONL（工具输出之类），只要会话记录
            found.append((mtime, agent, path))
    return [(a, p) for _, a, p in sorted(found)]


def agent_of(path: Path) -> str:
    """Which agent wrote a transcript, from where it lives (or, failing that, its first lines)."""
    for agent, root in roots().items():
        try:
            path.resolve().relative_to(root.resolve())
            return agent
        except ValueError:
            pass
    if "agent-transcripts" in path.parts:
        return "cursor"
    return "codex" if path.name.startswith("rollout-") else "claude-code"


READERS = {"claude-code": read_claude, "codex": read_codex, "cursor": read_cursor}


EVAL_TEMP_CWD_PARTS = (
    "lmemory-llm-",
    "lmemory-probe-",
    "eval-antigravity-",
    "rw-agy-",
    "judge-agy-",
    "slot-",
)
EVAL_PROMPT_PREFIXES = (
    "把下面每一条历史对话改写成【普通用户",
    "你是客观严谨的评测裁判",
    "[System Instructions]",
    "你是独立只读复核者",
)


def capture_disabled_by_env() -> bool:
    return any(
        os.environ.get(k, "").strip() == "1"
        for k in ("LMEMORY_NO_QUERY_LOG", "LMEMORY_NO_CAPTURE", "ZEROGROK_CHILD_RUN")
    )


def is_eval_or_temp_cwd(cwd: str) -> bool:
    norm = (cwd or "").strip().replace("\\", "/").lower()
    if not norm:
        return False
    if (
        norm in ("/tmp", "/private/tmp")
        or norm.startswith(("/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/"))
        or "/t/tmp" in norm
    ):
        return True
    return any(p in norm for p in EVAL_TEMP_CWD_PARTS)


def is_eval_prompt(text: str) -> bool:
    s = (text or "").lstrip()
    if s.startswith("/plan "):
        s = s[6:].lstrip()
    return s.startswith(EVAL_PROMPT_PREFIXES)


def excluded(s: dict, roots_out: list[str]) -> bool:
    """`#不记` in any question of the session, temp/eval cwd or prompt, or its project root on the exclude list."""
    turns = s.get("turns") or []
    if any(NO_CAPTURE.search(t["ask"] or "") for t in turns):
        return True
    if is_eval_or_temp_cwd(str(s.get("cwd") or "")):
        return True
    if turns and is_eval_prompt(str(turns[0].get("ask") or "")):
        return True
    root = project_root(s["cwd"]) if s["cwd"] and roots_out else ""
    return bool(root) and any(_within(root, r) for r in roots_out)


def _within(path: str, base: str) -> bool:
    """`path` is `base` or under it, by path parts (Windows separators and case included), never by string prefix."""
    try:
        Path(path).relative_to(base)
        return True
    except ValueError:
        return False


def collect(since: date, until: date, files: list[Path] | None = None, roots_out: list[str] | None = None,
            dropped: dict[str, str] | None = None) -> list[dict]:
    """One entry per (session, local day): {agent, id, day, project, title, turns}. Sessions kept out (`excluded`)
    and headless runs are left out, `dropped` maps their ids to why ("kept out" / "headless")."""
    out: list[dict] = []
    for agent, path in ([(agent_of(f), f) for f in files] if files else transcripts(since)):
        s = READERS[agent](path)
        if not s["turns"]:
            if dropped is not None:
                dropped[s["id"]] = "headless"  # 无头调用：以前误导入过的页这一轮删掉
            continue
        if excluded(s, roots_out or []):
            if dropped is not None:
                dropped[s["id"]] = "kept out"
            continue
        by_day: dict[date, list[dict]] = defaultdict(list)
        for t in s["turns"]:
            day = local_day(t["ts"])
            if day and since <= day <= until:
                by_day[day].append(t)
        for day, turns in by_day.items():
            out.append({"agent": agent, "id": s["id"], "day": day, "turns": turns,
                        "project": Path(s["cwd"]).name if s["cwd"] else s.get("project", ""),
                        "root": project_root(s["cwd"]),
                        "title": s["title"] or clean(turns[0]["ask"], 60).split("\n")[0]})
    out.sort(key=lambda e: (e["day"], e["turns"][0]["ts"]))
    return out


def turn_key(t: dict) -> str:
    """A turn's identity: when it was asked and what. A fork copies both verbatim; two sessions that merely start with
    the same question ("再来一轮") were asked at different times."""
    import hashlib

    return hashlib.sha1(f"{t['ts']}|{t['ask'][:400]}".encode("utf-8")).hexdigest()[:12]


def find_transcript(agent: str, sid: str) -> Path | None:
    """The transcript file of one session, from its id: only used when a fork's earlier half has to be re-read."""
    root = roots().get(agent)
    if not root or not root.is_dir() or not re.fullmatch(r"[0-9A-Za-z._-]+", sid):
        return None
    pattern = {"claude-code": f"*/{sid}.jsonl", "codex": f"**/*{sid}.jsonl",
               "cursor": f"*/agent-transcripts/{sid}/{sid}.jsonl"}[agent]
    return next(iter(sorted(root.glob(pattern))), None)


def dedupe_forks(entries: list[dict], folder: Path) -> tuple[list[dict], list[Path], int]:
    """Entries with turns copied from another session removed: (entries to write, our pages to delete, how many dropped).

    Sessions of one day whose first turns are the same turn (same time, same question) are one conversation split by
    a fork or resume. The one with the most turns keeps everything; each other keeps only the turns nobody before it
    kept, and points at the session that has the rest; one with nothing of its own gets no page (and its old page, if
    we wrote one, goes). A page of ours for such a session that is not in this run is read back from its transcript."""
    for e in entries:
        e["keys"] = [turn_key(t) for t in e["turns"]]
        e["first_key"] = e["keys"][0]  # 切掉共有轮次后仍按原来的第一轮归组（写进页面的 first_turn）
    groups: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for e in entries:
        groups[(e["day"].isoformat(), e["keys"][0])].append(e)
    if folder.is_dir():
        mine = {(e["id"], e["day"].isoformat()) for e in entries}
        for path in folder.glob("*.md"):
            meta = frontmatter(path)
            key = (meta.get("date", ""), meta.get("first_turn", ""))
            if meta.get("source") != MARK or key not in groups or (meta.get("session"), key[0]) in mine:
                continue
            found = find_transcript(meta.get("agent", ""), meta.get("session", ""))
            if not found:
                continue
            day = date.fromisoformat(key[0])
            for e in collect(day, day, [found]):
                e["keys"] = [turn_key(t) for t in e["turns"]]
                e["first_key"] = e["keys"][0] if e["keys"] else ""
                if e["keys"] and e["keys"][0] == key[1]:
                    groups[key].append(e)
                    entries.append(e)
                    mine.add((e["id"], key[0]))
    drop, delete = set(), []
    for group in groups.values():
        if len({e["id"] for e in group}) < 2:
            continue
        taken: set[str] = set()
        owner = ""
        for e in sorted(group, key=lambda x: (-len(x["turns"]), x["turns"][-1]["ts"], x["id"])):
            own = [(k, t) for k, t in zip(e["keys"], e["turns"]) if k not in taken]
            if not own:
                drop.add(id(e))
                continue
            if len(own) < len(e["turns"]):
                e["forked_from"], e["shared_turns"] = owner, len(e["turns"]) - len(own)
                e["keys"], e["turns"] = [k for k, _ in own], [t for _, t in own]
            owner = owner or e["id"]
            taken.update(e["keys"])
    if drop:
        have = existing(folder)
        delete = [have[(e["id"], e["day"].isoformat())] for e in entries
                  if id(e) in drop and (e["id"], e["day"].isoformat()) in have]
    return [e for e in entries if id(e) not in drop], delete, len(drop)


DAILY_ID = re.compile(r"`(?:(claude|claude-code|codex|cursor|dsh|sygj):)?([0-9A-Za-z][0-9A-Za-z._-]{7,})`")


def daily_coverage(vault: Path) -> tuple[dict[tuple[str, str], str], dict[str, str]]:
    """What another collector already logged: ({(session id or 8+ char prefix, day): log page}, {day: log page}).
    A log covers only its own day: a session it names that ran on past midnight is not covered for the next day.

    A `type: daily-log` page under `05 时间日志/` counts; it covers its whole day when a collector wrote it
    (`source_kind` in its frontmatter), and covers a session it names by id (`` `claude:5ee9241f-…` ``, or a bare
    hex prefix such as `` `f8f9e03e` ``, which is how a distilled log cites sessions). Our own pages never count."""
    ids: dict[tuple[str, str], str] = {}
    days: dict[str, str] = {}
    base = zones.path(vault, "05 时间日志")
    if not base.is_dir():
        return ids, days
    for path in base.glob("*/*.md"):
        if path.parent.name == Path(FOLDER).name:
            continue
        meta = frontmatter(path)
        if meta.get("type", "").strip("\"'") != "daily-log":
            continue
        rel = zones.canon(vault, str(path.relative_to(vault)).replace(os.sep, "/"))
        day = meta.get("date", "").strip("\"'")
        if not day:
            continue
        if meta.get("source_kind"):
            days.setdefault(day, rel)
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for agent, sid in DAILY_ID.findall(text):
            if agent or re.fullmatch(r"[0-9a-f]{8,}", sid):
                ids.setdefault((sid, day), rel)
    return ids, days


def covered_by(e: dict, ids: dict[tuple[str, str], str], days: dict[str, str],
               peers: set[str] | frozenset[str] = frozenset()) -> str:
    """The daily log that already has this session-day, or ''."""
    sid, day = e["id"], e["day"].isoformat()
    if (sid, day) in ids:
        return ids[(sid, day)]
    ambiguous = False
    for (known, d), rel in ids.items():
        if d == day and sid.startswith(known):
            if any(other != sid and other.startswith(known) for other in peers):
                ambiguous = True
                continue
            return rel
    return "" if ambiguous else days.get(day, "")


CODEX_FILE_ID = re.compile(r"([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl(?:\.zst)?$", re.I)


def codex_prefix_peers(prefix: str) -> set[str]:
    """Find potential owners even when a session-end import was given just one transcript."""
    if not re.fullmatch(r"[0-9a-f]{8}", prefix, re.I):
        return set()
    root = roots()["codex"]
    return {hit[1] for folder in (root, root.with_name("archived_sessions"))
            for path in folder.rglob(f"rollout-*{prefix}*.jsonl*")
            if (hit := CODEX_FILE_ID.search(path.name)) and hit[1].startswith(prefix)}


def file_name(e: dict) -> str:
    title = UNSAFE.sub(" ", e["title"]).strip(" .") or "会话"
    sid = e["id"] if e["agent"] == "codex" else e["id"][:8]
    sid = re.sub(r"[^a-zA-Z0-9_-]", "_", sid)
    return f"{e['day'].isoformat()}｜{title[:40].strip()}（{sid}）.md"


def frontmatter(path: Path) -> dict[str, str]:
    try:
        text = path.read_text(encoding="utf-8")[:800].replace("\r\n", "\n")
    except OSError:
        return {}
    if not text.startswith("---\n"):
        return {}
    meta = {}
    for line in text[4:].split("\n---", 1)[0].splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            meta[k.strip()] = v.strip()
    return meta


def existing(folder: Path) -> dict[tuple[str, str], Path]:
    """Our pages by (session id, day), so a renamed session replaces its old page instead of adding one."""
    found: dict[tuple[str, str], Path] = {}
    if folder.is_dir():
        for path in folder.glob("*.md"):
            meta = frontmatter(path)
            if meta.get("source") == MARK and meta.get("session"):
                found[(meta["session"], meta.get("date", ""))] = path
    return found


def saved_supplements(path: Path) -> tuple[str, bool]:
    """Keep manually restored transcript sections with their original roles and protection."""
    text = path.read_text(encoding="utf-8")
    sections = re.split(r"(?m)(?=^#{1,2}[ \t])", text)
    supplement = "\n\n".join(section.rstrip("\n") for section in sections
                             if section.partition("\n")[0].rstrip() == "## 补录原对话")
    from recall_index import split_frontmatter

    return supplement, is_secret_page(path.name, split_frontmatter(text)[0])


def old_digest(path: Path | None, turns: int) -> str:
    """Keep a digest already made for this page unless the session has grown since."""
    if not path or not path.is_file():
        return ""
    meta = frontmatter(path)
    if meta.get("digest_turns") != str(turns):
        return ""
    text = path.read_text(encoding="utf-8")
    m = re.search(r"\n(?:" + "|".join(re.escape(h) for h in DIGEST_HEADS) + r")\n\n(.*?)\n\n## ", text, re.S)
    return m.group(1).strip() if m else ""


DIGEST_HEAD = "## 定了什么、改了什么（模型提炼）"
# 旧页的标题（1.2 及以前要人确认）：读的时候照样认
DIGEST_HEADS = (DIGEST_HEAD, "## 定了什么、改了什么（模型提炼，待你确认）")
CONTEXT_TURNS = 2  # 续提炼时往前多带几轮：改主意常常跨过上次提炼停下的地方


def prior_digest(path: Path | None, e: dict) -> tuple[list[str], int]:
    """(lines, turns they cover) of a digest made when this session was shorter, so only the new turns are sent.
    A session ends many times (closing a window, `/clear`, a resume that ends again); re-sending the whole excerpt each
    time would multiply the cost by the number of ends. Only when the first turn is the same and nothing was cut."""
    if not path or not path.is_file() or e.get("forked_from"):
        return [], 0
    meta = frontmatter(path)
    try:
        done = int(meta.get("digest_turns", ""))
    except ValueError:
        return [], 0
    if not 0 < done < len(e["turns"]) or meta.get("first_turn") != e.get("first_key"):
        return [], 0
    text = path.read_text(encoding="utf-8")
    head = next((h for h in DIGEST_HEADS if h in text), "")
    block = text.split(head, 1)[1].split("\n## ", 1)[0] if head else ""
    lines = [ln.strip() for ln in block.splitlines() if ln.strip().startswith(("-", "*"))]
    return (lines, done) if lines else ([], 0)


def render(e: dict, digest: str = "", covers: int | None = None, *,
           lang: str | None = None, local_only: bool = False) -> str:
    """The page for one session and day. `covers`: how many turns the digest was made from (all of them by default)."""
    turns = e["turns"]
    en = (lang or PAGE_LANG) == "en"
    status = "superseded" if e.get("superseded_by") else "imported"  # 后来的会话整页改掉了它：重新导入也照旧标着
    meta = ["---", "type: session-excerpt", f"source: {MARK}", "excerpt_format: role-lines-v2",
            f"status: {status}", f"date: {e['day'].isoformat()}",
            f"agent: {e['agent']}", f"session: {e['id']}", f"project: {e['project'] or '-'}",
            *([f"project_root: {e['root']}"] if e.get("root") else []), f"turns: {len(turns)}",
            f"first_turn: {e.get('first_key') or turn_key(turns[0])}"]
    if e.get("forked_from"):
        meta.append(f"forked_from: {e['forked_from']}")
    if e.get("covered_by"):
        meta.append(f'covered_by: "[[{e["covered_by"].removesuffix(".md")}]]"')
    if e.get("superseded_by"):
        meta.append(f"superseded_by: {e['superseded_by']}")
    title = clean(e["title"], 80).replace("\n", " ")
    meta.append(f"title: {title}")
    if digest:
        meta.append(f"digest_turns: {len(turns) if covers is None else covers}")
        first = re.sub(r"^[-*]\s*", "", digest.strip().splitlines()[0])
        meta.append(f"how: {first}")  # 召回命中这页时先给的那一句：这段会话定下来的第一件事
    else:
        meta.append(f"how: session excerpt ({len(turns)} turns, not distilled yet): {title}" if en
                    else f"how: 会话摘录（{len(turns)} 轮，还没提炼）：{title}")
    out = meta + ["---", "", f"# {title}", ""]
    if digest:
        out += [DIGEST_HEAD, "", digest.strip(), ""]
    if en:
        out += [f"## Excerpt ({e['day'].isoformat()} · {e['project'] or '?'} · {e['agent']} · {len(turns)} turns)", "",
                "Local redacted excerpt; not a confirmed decision or model summary." if local_only else
                "Only your questions and each turn's closing answer, redacted. The digest above is written by a model; "
                "every run's changes are in the memory change ledger, and one command takes a run back.", ""]
    else:
        out += [f"## 摘录（{e['day'].isoformat()} · {e['project'] or '?'} · {e['agent']} · {len(turns)} 轮）", "",
                "仅为本机脱敏摘录，不是已确认的决定，也没有调用模型提炼。" if local_only else
                "只留你的提问和每轮最后的回答，已脱敏。上面的提炼由模型自动写入，每一轮改了什么记在「记忆变更记录」里，不对可以一条命令撤销。", ""]
    if e.get("covered_by"):
        out[-1:-1] = [f"That day's daily note: [[{e['covered_by'].removesuffix('.md')}]] (that page sums the day up; "
                      "this one has each turn)." if en else
                      f"当天的日更：[[{e['covered_by'].removesuffix('.md')}]]（那页是当天总结，这页是逐轮原话）。"]
    if e.get("forked_from"):
        out[-1:-1] = [f"The first {e['shared_turns']} turns of this session are shared with session "
                      f"`{e['forked_from'][:8]}` and are on its page." if en else
                      f"这段会话的前 {e['shared_turns']} 轮和会话 `{e['forked_from'][:8]}` 共有，在那一页。"]
    size = sum(len(x) for x in out)
    for i, t in enumerate(turns):
        if size > PAGE_MAX:
            out.append(f"- ({len(turns) - i} more turns, past the page's limit, not shown)" if en
                       else f"- （还有 {len(turns) - i} 轮，超出一页的摘录上限，未展开）")
            break
        questions = t.get("questions")
        if questions:
            remaining = max(ASK_MAX, PAGE_MAX - size)
            parts = []
            for j, question in enumerate(questions):
                part = clean(question, ASK_MAX)
                if parts and len(part) + 1 > remaining:
                    n = len(questions) - j
                    parts.append(f"({n} queued questions not shown: page limit)" if en
                                 else f"（另有 {n} 条排队提问，因页长限制未展开）")
                    break
                parts.append(part)
                remaining -= len(part) + 1
            ask = "\n".join(parts)
        else:
            ask = clean(t["ask"], ASK_MAX)
        ask = role_lines(ask)
        block = [f"- **Q** ({local_hm(t['ts'])}): {ask}" if en else f"- **问**（{local_hm(t['ts'])}）：{ask}"]
        if t["answer"]:
            block.append(("  **A**: " if en else "  **答**：") + role_lines(clean(t["answer"], ANSWER_MAX)))
        out += block
        size += sum(len(b) for b in block)
    return "\n".join(out).rstrip() + "\n"


DISTILL_JSON_PROMPT = """下面是一个人和他的编程 agent 在 {day} 的一段会话摘录（项目：{project}；只有提问和每轮最后的回答，已脱敏）。
{state_block}
只做一件事：提取本段摘录里**真正定下来的事**和**改主意的事**，输出一个 JSON 对象：
{{"decisions": [{{"entity": "主题或配置项", "val": "当前定下来的做法或取值", "old": "若本段改了主意则填原来的做法，否则留空字符串", "ts": "HH:MM", "turn": "HH:MM"}}], "lessons": {lessons_schema}}}

规则：
- decisions 最多 8 条；只写本段摘录明确拍板、确认或实施的内容，不推测、不补充；没有就返回 []。
- ts 和 turn 填对应那一轮提问的 HH:MM 时间；若是把前面的决定改成了新做法，old 写清楚原来的做法、val 写清楚新做法。
- 不算决定/改动（严禁输出）：
  1. 提示词改写确认请求（如「按这个范围检查吗？（确认 / 修改 / 使用原文）」）；
  2. 只读核查、方案讨论、未执行或明说「未运行模型或改动产品代码」「仅核对需求和验收边界」「只读审查」「未修改」的轮次（不得从此类轮次抽取「原来 … → 改成 …」或已完成改动）；
  3. 提问或验证/重测指令里引用的其他项目或历史测试样例（例如当前项目为 {project} 时，验证或重测提示词里提到的其他项目名）。
- 操作步骤、临时排查猜测、一次性任务不要列。
{lessons_rule}- 只输出合法 JSON，不要额外前言或总结。

摘录：

{text}
"""
SEGMENT_CHARS = 6_000   # 长会话按轮切成这么长的段分别提炼：一次只看整段，写满 8 条就把后面的决定挤掉了
DIGEST_LINES = 24       # 一页最多留这么多条；开新会话时只带 8 条，改主意的排在最前
RUNNING_STATE_CHARS = 800
NONE_LINES = ("没有定下来的事", "没有改主意的事")
TURN_MARK = re.compile(r"(?m)^- \*\*(?:问\*\*（|Q\*\* \()")  # 中文库「- **问**（」，英文库「- **Q** (」
EXCERPT_HEAD = re.compile(r"\n## (?:摘录|Excerpt)\b")
HM_RE = re.compile(r"(?:（|\()\s*(\d{1,2}:\d{2})\s*(?:）|\))")
OLD_SIDE_RE = re.compile(r"^(?:原来|以前|之前|起初|最初)\s*")
NEW_SIDE_RE = re.compile(r"^(?:改成|改为|改用|换成|换用)\s*")
PROMPT_CONFIRM_RE = re.compile(
    r"优化后的提示词|（\s*确认\s*/\s*修改\s*/\s*使用原文\s*）|按这个(?:范围|方向|方案)(?:检查|执行|处理)吗"
)
READONLY_REPLY_RE = re.compile(
    r"未运行模型或改动产品代码|仅核对需求和验收边界|本轮只做核验|只读审查|仅做?(?:核查|核验|审查|分析)|"
    r"未改动?(?:任何|产品)?代码|未修改(?:代码|任何文件|产品)|"
    r"(?:^|[，。；\n])(?:本轮|此次|这次)?(?:均)?未修改(?:$|[，。；\n])|"
    r"只(?:核对|检查|分析|审查).*?(?:未改|不改|不修改)"
)
COMPLETED_CHANGE_RE = re.compile(
    r"→|改成|改为|改用|换成|换用|撤掉|删掉|移除|取消|已改|已修|已换|已切|已删|已加|统一使用|固定为|"
    r"\b(?:fixed|changed|switched|removed|replaced|updated|renamed)\b", re.I
)
TEST_FIXTURE_ASK_RE = re.compile(
    r"重测|复测|复验|测试样例|真实会话|确认.*?(?:没有漏掉|能在新(?:聊天|会话)里查回|查回)|"
    r"用.*?(?:样本|样例|会话|fixture).*?(?:验证|测试|重测)|"
    r"\b(?:re-?test|test\s*(?:fixture|case|sample)|verify\b.*\brecall)\b", re.I
)
TEST_FIXTURE_ANS_RE = re.compile(
    r"查回|召回|新.*(?:聊天|会话)|测试结果|验证结果|重测|复测|复验|核验明细|\bverified\b|\brecalled\b", re.I
)
FOREIGN_TOKEN_RE = re.compile(r"\b[A-Z][A-Za-z0-9_-]{2,}\b")


def excerpt_of(page: str) -> str:
    """The excerpt part of a session page (after `## 摘录` / `## Excerpt`); the whole text when there is no heading."""
    m = EXCERPT_HEAD.search(page)
    return page[m.end():] if m else page


def segments(body: str) -> list[str]:
    """The excerpt cut at turn boundaries into pieces of about SEGMENT_CHARS."""
    starts = [m.start() for m in TURN_MARK.finditer(body)]
    if not starts:
        return [body]
    head, out, cur = body[: starts[0]], [], ""
    for a, b in zip(starts, starts[1:] + [len(body)]):
        turn = body[a:b]
        if cur and len(cur) + len(turn) > SEGMENT_CHARS:
            out.append(head + cur)
            cur = ""
        cur += turn
    return out + ([head + cur] if cur else [])


def _turn_text(t: dict, en: bool) -> str:
    questions = t.get("questions")
    ask = "\n".join(clean(q, ASK_MAX) for q in questions) if questions else clean(t.get("ask", ""), ASK_MAX)
    ask = role_lines(ask)
    hm = local_hm(t.get("ts", ""))
    block = [f"- **Q** ({hm}): {ask}" if en else f"- **问**（{hm}）：{ask}"]
    if t.get("answer"):
        block.append(("  **A**: " if en else "  **答**：") + role_lines(clean(t["answer"], ANSWER_MAX)))
    if t.get("tools"):
        tools = redact(", ".join(str(x) for x in t["tools"][:8]))
        block.append(f"  [tools: {tools}]" if en else f"  [工具：{tools}]")
    return "\n".join(block) + "\n"


def turn_segments(turns: list[dict], start: int = 0, lang: str | None = None) -> list[tuple[str, int]]:
    """Build distillation segments directly from `turns[start:]` through `len(turns)`, returning `(text, covered_turns)`."""
    if start >= len(turns):
        return []
    en = (lang or PAGE_LANG) == "en"
    out: list[tuple[str, int]] = []
    cur = ""
    for idx in range(start, len(turns)):
        piece = _turn_text(turns[idx], en)
        if cur and len(cur) + len(piece) > SEGMENT_CHARS:
            out.append((cur, idx))
            cur = ""
        cur += piece
    if cur:
        out.append((cur, len(turns)))
    return out


def _hm_of(line: str) -> str:
    hits = HM_RE.findall(line)
    if not hits:
        return ""
    hh, mm = hits[-1].split(":")
    return f"{int(hh):02d}:{mm}"


def _hm_minutes(hm: str) -> int:
    if not hm or ":" not in hm:
        return -1
    hh, mm = hm.split(":", 1)
    return int(hh) * 60 + int(mm)


def merge_digest(lines: list[str]) -> list[str]:
    """Drop "nothing decided" lines and near-duplicates, keeping `→` and newer entries over earlier plain lines and
    suppressing redundant plain `B` lines when `原来 A → 改成 B` from the same turn/entity already exists."""
    import recall_index as ri

    def words(s: str) -> set[str]:
        s = HM_RE.sub(" ", s)
        return {t for t in ri.question_terms(s) if t not in ri.EN_FUNCTION}

    def new_words(k: str) -> set[str]:
        _, rhs = k.split("→", 1)
        return words(NEW_SIDE_RE.sub("", rhs.strip()))

    cleaned = [(i, ln.strip(), _hm_of(ln), "→" in ln)
               for i, ln in enumerate(lines)
               if ln.strip() and not any(n in ln for n in NONE_LINES)]
    # Deduplicate `→` lines first (newer timestamp first, ties preserve order), then plain lines (newer first).
    order = sorted(
        cleaned,
        key=lambda item: (
            0 if item[3] else 1,
            -_hm_minutes(item[2]) if item[2] else 1,
            item[0] if (item[3] and item[2]) else -item[0],
        ),
    )
    kept: list[tuple[int, str, str, bool, set[str], set[str]]] = []
    for idx, ln, hm, is_arrow in order:
        w = words(ln)
        dup = False
        for _, _k, khm, k_arrow, kw, knew in kept:
            if w and kw and len(w & kw) / max(1, len(w | kw)) >= 0.5:
                dup = True
                break
            if not is_arrow and k_arrow and w:
                # Suppress redundant plain B line (or earlier plain A line) already covered by `原来 A → 改成 B`.
                same_or_newer = (not hm or not khm or _hm_minutes(hm) >= _hm_minutes(khm))
                if knew and same_or_newer and (w & knew) and len(w & kw) / len(w) >= 0.75:
                    dup = True
                    break
                if hm and khm and _hm_minutes(hm) <= _hm_minutes(khm) and w <= kw:
                    dup = True
                    break
        if not dup:
            kept.append((idx, ln, hm, is_arrow, w, new_words(ln) if is_arrow else set()))
    kept.sort(key=lambda item: (0 if item[3] else 1, item[0]))
    return [item[1] for item in kept[:DIGEST_LINES]]


def from_turn(body: str, n: int) -> str:
    """The excerpt from its n-th turn on (the heading kept)."""
    starts = [m.start() for m in TURN_MARK.finditer(body)]
    if not starts or n <= 0:
        return body
    return body[: starts[0]] + (body[starts[n]:] if n < len(starts) else "")


def _clean_field(val) -> str:
    return re.sub(r"\s+", " ", str(val or "")).strip()


def _norm_hm(val) -> str:
    m = re.search(r"\b(\d{1,2}):(\d{2})\b", str(val or ""))
    if not m:
        return ""
    hh, mm = int(m.group(1)), int(m.group(2))
    return f"{hh:02d}:{mm:02d}" if hh < 24 and mm < 60 else ""


def _format_decision(d) -> dict | None:
    if isinstance(d, str):
        ln = redact(d.strip())
        if not ln:
            return None
        if not ln.startswith(("-", "*")):
            ln = "- " + ln
        return {"line": ln, "entity": "", "hm": _hm_of(ln), "is_change": "→" in ln}
    if not isinstance(d, dict):
        return None
    entity = _clean_field(d.get("entity"))
    val = _clean_field(d.get("val") or d.get("value") or d.get("new"))
    old = _clean_field(d.get("old"))
    hm = _norm_hm(d.get("turn") or d.get("ts"))
    if not val and not old:
        return None
    if old and old != val:
        old_clean = OLD_SIDE_RE.sub("", old).strip()
        val_clean = NEW_SIDE_RE.sub("", val).strip()
        prefix = entity if (entity and entity.lower() not in old_clean.lower() and entity.lower() not in val_clean.lower()) else ""
        core = f"{prefix}原来 {old_clean} → 改成 {val_clean}" if prefix else f"原来 {old_clean} → 改成 {val_clean}"
        is_change = True
    else:
        core = f"{entity}：{val}" if (entity and entity.lower() not in val.lower()) else val
        is_change = "→" in core
    ln = redact(f"- {core}" + (f"（{hm}）" if hm else ""))
    return {"line": ln, "entity": entity, "hm": hm, "is_change": is_change}


def _parse_distill_reply(text: str) -> tuple[bool, list[dict], list | None]:
    """Parse structured JSON `{decisions, lessons}` or plain Markdown `- ...` / `* ...` bullet lines."""
    raw = redact(text or "").strip()
    if not raw:
        return False, [], None
    stripped = re.sub(r"^```(?:json)?\s*|\s*```$", "", raw, flags=re.I | re.S).strip()
    m = re.search(r"\{.*\}", stripped, re.S)
    if m:
        try:
            data = json.loads(m.group(0))
        except ValueError:
            data = None
        if isinstance(data, dict) and ("decisions" in data or "lessons" in data):
            decs = data.get("decisions") if isinstance(data.get("decisions"), list) else []
            items = [it for d in decs if (it := _format_decision(d)) is not None]
            lessons = data.get("lessons") if isinstance(data.get("lessons"), list) else None
            return True, items, lessons
    bullets = [ln.rstrip() for ln in raw.splitlines() if ln.strip().startswith(("-", "*"))]
    items = [it for ln in bullets if (it := _format_decision(ln)) is not None]
    return False, items, None


def _claim_terms(text: str) -> set[str]:
    import recall_index as ri

    cleaned = HM_RE.sub(" ", text)
    return {t for t in ri.question_terms(cleaned) if t not in ri.EN_FUNCTION}


def _foreign_candidates(item: dict, project: str) -> list[str]:
    proj = (project or "").strip().lower()
    raw = [item.get("entity", "")] + FOREIGN_TOKEN_RE.findall(item.get("line", ""))
    cands: list[str] = []
    seen_lower: set[str] = set()
    for tok in raw:
        t = tok.strip()
        tl = t.lower()
        if len(t) < 2 or tl in seen_lower:
            continue
        if proj and (tl == proj or tl in proj or proj in tl):
            continue
        # Require either CamelCase/capitalized identifier or explicit JSON entity name
        if tok == item.get("entity", "") and len(t) >= 2:
            cands.append(t)
            seen_lower.add(tl)
        elif FOREIGN_TOKEN_RE.fullmatch(t):
            cands.append(t)
            seen_lower.add(tl)
    return cands


def _appears(token: str, text: str) -> bool:
    if not token or not text:
        return False
    if token.isascii():
        return bool(re.search(rf"(?<![A-Za-z0-9]){re.escape(token)}(?![A-Za-z0-9])", text, re.I))
    return token in text


def _sentences_with(token: str, text: str) -> list[str]:
    return [s.strip() for s in re.split(r"[。！？\n]+", text or "") if s.strip() and _appears(token, s)]


def _in_quotes_only(token: str, sent: str) -> bool:
    if sent.lstrip().startswith(">"):
        return True
    cleaned = re.sub(r"(?:「[^」]*」|“[^”]*”|\"[^\"]*\"|`[^`]*`)", " ", sent)
    return not _appears(token, cleaned)


def _is_test_fixture_only(token: str, turn_meta: list[dict]) -> bool:
    """True when `token` appears in the session's turns ONLY in read-only turns or inside quoted/test/verification clauses."""
    seen_any = False
    for m in turn_meta:
        in_ask = _appears(token, m["ask"])
        in_ans = _appears(token, m["ans"])
        if not (in_ask or in_ans):
            continue
        seen_any = True
        if m["prompt_confirm"] or m["readonly"]:
            continue
        for s in _sentences_with(token, m["ask"]):
            if not (TEST_FIXTURE_ASK_RE.search(s) or _in_quotes_only(token, s)):
                return False
        # If the user's ask in this turn only cited `token` as a test/verification fixture, the reply's mention is part of that test check.
        if in_ask:
            continue
        for s in _sentences_with(token, m["ans"]):
            if not (TEST_FIXTURE_ANS_RE.search(s) or _in_quotes_only(token, s)):
                return False
    return seen_any


def _filter_decisions(items: list[dict], turns: list[dict], project: str) -> list[dict]:
    """Deterministic anti-hallucination gate: reject prompt-confirm / read-only change claims and cross-project test fixtures."""
    if not items or not turns:
        return items
    turn_meta = []
    for t in turns:
        questions = t.get("questions")
        ask = "\n".join(questions) if questions else (t.get("ask") or "")
        ans = t.get("answer") or ""
        turn_meta.append({
            "hm": local_hm(t.get("ts", "")),
            "ask": ask,
            "ans": ans,
            "prompt_confirm": bool(PROMPT_CONFIRM_RE.search(ans)),
            "readonly": bool(READONLY_REPLY_RE.search(ans)),
            "terms": _claim_terms(ask + " " + ans),
        })
    kept: list[dict] = []
    for item in items:
        line = item["line"]
        if any(n in line for n in NONE_LINES):
            continue
        is_change = item["is_change"] or "→" in line or bool(COMPLETED_CHANGE_RE.search(line))
        at_hm = [m for m in turn_meta if item["hm"] and m["hm"] == item["hm"]]
        if at_hm:
            if all(m["prompt_confirm"] for m in at_hm):
                continue
            if is_change and all(m["readonly"] for m in at_hm):
                continue
        cw = _claim_terms(line)
        if cw:
            matched = [m for m in turn_meta
                       if len(cw & m["terms"]) >= min(2, len(cw)) and len(cw & m["terms"]) / len(cw) >= 0.4]
            if matched:
                if all(m["prompt_confirm"] for m in matched):
                    continue
                if is_change and all(m["readonly"] for m in matched):
                    continue
        if any(_is_test_fixture_only(tok, turn_meta) for tok in _foreign_candidates(item, project)):
            continue
        kept.append(item)
    return kept


def _update_running_state(running: list[tuple[str, str]], items: list[dict]) -> list[tuple[str, str]]:
    import recall_index as ri

    def words(s: str) -> set[str]:
        return {t for t in ri.question_terms(HM_RE.sub(" ", s)) if t not in ri.EN_FUNCTION}

    out = list(running)
    for item in items:
        ln, ent = item["line"], item["entity"].strip().lower()
        w = words(ln)
        filtered = []
        for old_ent, old_ln in out:
            same_ent = bool(ent and old_ent and ent == old_ent.lower())
            ow = words(old_ln)
            overlap = bool(w and ow and len(w & ow) / max(1, len(w | ow)) >= 0.5)
            if (same_ent and (item["is_change"] or overlap)) or overlap:
                continue
            filtered.append((old_ent, old_ln))
        filtered.append((item["entity"], ln))
        out = filtered
    return out


def _format_running_state(running: list[tuple[str, str]], limit: int = RUNNING_STATE_CHARS) -> str:
    if not running:
        return ""
    chosen: list[str] = []
    total = 0
    for _ent, ln in reversed(running):
        s = ln.strip()[:200]
        add = len(s) + (1 if chosen else 0)
        if total + add > limit:
            break
        chosen.append(s)
        total += add
    chosen.reverse()
    return "\n".join(chosen)


def _distill_prompt(e: dict, seg_text: str, running: list[tuple[str, str]], exp_on: bool) -> str:
    state = _format_running_state(running)
    state_block = (f"\n这段会话前面已经记下（供对照是否改主意，只输出本段新增或改动的条目）：\n{state}\n"
                   if state else "")
    lessons_schema = ('[{"title": "12-30字无题材经验", "situation": "当时处境", "action": "实际做法", '
                      '"result": "最终结果", "subject": ["题材词"], "lesson": "通用说法"}]'
                      if exp_on else "[]")
    lessons_rule = ("- lessons 最多 2 条：仅当本段遇到明确问题、实际采取了办法并看得到结果时提取可迁移经验卡"
                    "（lesson 不含 subject 词，数字必须原文出现），否则 []。\n" if exp_on else "")
    return DISTILL_JSON_PROMPT.format(
        day=e["day"].isoformat(),
        project=e.get("project") or "?",
        state_block=state_block,
        lessons_schema=lessons_schema,
        lessons_rule=lessons_rule,
        text=seg_text,
    )


def distill(e: dict, page: str, vault: Path, dry: bool, start: int = 0, prior: list[str] | None = None,
            state: dict | None = None) -> tuple[str, int]:
    """What was decided and what changed, from one session-day: single-pass stateful JSON distillation across all turns
    from `start` to `len(turns)`, with segment-level checkpointing and anti-hallucination gating."""
    import experience

    exp_on = experience.enabled()
    turns = e.get("turns") or []
    segs = turn_segments(turns, start, PAGE_LANG) if turns else [(s, len(turns)) for s in segments(from_turn(excerpt_of(page), start))]
    running: list[tuple[str, str]] = [("", ln) for ln in (prior or []) if not any(n in ln for n in NONE_LINES)]
    if dry:
        chars = sum(len(_distill_prompt(e, seg_text, running if idx == 0 else [], exp_on)) for idx, (seg_text, _cov) in enumerate(segs))
        return "", chars
    import llm

    all_items: list[dict] = []
    all_lessons: list[dict] = []
    saw_lessons_json = False
    chars = 0
    for seg_text, covered in segs:
        prompt = _distill_prompt(e, seg_text, running, exp_on)
        chars += len(prompt)
        reply = llm.complete(prompt, vault)
        is_json, items, lessons = _parse_distill_reply(reply)
        items = _filter_decisions(items, turns, e.get("project") or "")
        all_items.extend(items)
        running = _update_running_state(running, items)
        if is_json and lessons is not None:
            saw_lessons_json = True
            all_lessons.extend(x for x in lessons if isinstance(x, dict))
        if state is not None:
            merged_so_far = merge_digest(list(prior or []) + [it["line"] for it in all_items])
            state["partial_digest"] = "\n".join(merged_so_far) if merged_so_far else "- （这段会话没有定下来的事）"
            state["covers"] = covered
            state["chars"] = chars
            state["lessons"] = all_lessons[:2] if saw_lessons_json else None
    merged = merge_digest(list(prior or []) + [it["line"] for it in all_items])
    digest = "\n".join(merged) if merged else "- （这段会话没有定下来的事）"
    if state is not None:
        state["partial_digest"] = digest
        state["covers"] = len(turns)
        state["chars"] = chars
        state["lessons"] = all_lessons[:2] if saw_lessons_json else None
    return digest, chars


def _save_lessons(e: dict, lessons: list[dict], excerpt: str, vault: Path, source: str) -> list[Path]:
    import experience

    written: list[Path] = []
    day = e["day"].isoformat() if hasattr(e["day"], "isoformat") else str(date.today())
    for item in lessons[:2]:
        ok = isinstance(item, dict) and not experience.names_subject(item) and not experience.unsupported_figures(item, excerpt)
        card = experience.valid(item, excerpt) if ok else None
        path = experience.write_card(vault, card, source, day) if card else None
        if path:
            written.append(path)
    return written


_LOCK = None


def old_lines(path: Path | None) -> list[str]:
    """The digest lines a page had before this run (any heading version)."""
    if not path or not path.is_file():
        return []
    text = path.read_text(encoding="utf-8")
    head = next((h for h in DIGEST_HEADS if h in text), "")
    block = text.split(head, 1)[1].split("\n## ", 1)[0] if head else ""
    return [ln.strip() for ln in block.splitlines() if ln.strip().startswith(("-", "*"))]


def supersede_replaced(vault: Path, roots: set[str]) -> list[tuple[Path, str]]:
    """Session pages every decision of which a later change of mind replaced ("原来 A → 改成 B" on a later page, the
    rule session start already uses) get `status: superseded` and `superseded_by`, so a lookup no longer gives the
    old answer as current. Only our own pages; a page with any decision still standing is left alone. No model call.
    Returns [(old page, link to the page that replaced it)]."""
    import corrections
    import lmemory_capture

    out = []
    for root in sorted(r for r in roots if r):
        for old_rel, new_rel in lmemory_capture.replaced_pages(vault, root).items():
            path = zones.path(vault, old_rel)
            if not path.is_file() or frontmatter(path).get("source") != MARK:
                continue
            link = f'"[[{new_rel.removesuffix(".md")}]]"'
            path.write_text(corrections._frontmatter_set(path.read_text(encoding="utf-8"),
                                                         {"status": "superseded", "superseded_by": link}),
                            encoding="utf-8")
            out.append((path, link.strip('"')))
    return out


def log_run(vault: Path, rid: str, pages: list[dict], verdicts: list[dict], gone: list[Path],
            touched: list[Path], superseded: list[tuple[Path, str]] | None = None) -> None:
    """Make the run observable: one commit with exactly what it wrote, then its entry in the change ledger."""
    import capture_ledger

    if not (pages or verdicts or gone or superseded):
        return
    added = sum(len(p["added"]) for p in pages)
    sha = capture_ledger.commit(vault, rid, touched, f"run {rid}（{len(pages)} 页新增 {added} 条，判定纠正 {len(verdicts)} 条）")
    undo = f"python3 {Path(__file__).resolve()} --vault '{vault}' --undo {rid}"
    entry = capture_ledger.section(vault, rid, pages, verdicts, gone, undo, sha, superseded or [])
    ledger = capture_ledger.append(vault, entry)
    capture_ledger.commit(vault, rid, [ledger], f"变更记录 run {rid}", tagged=False)


def hold_lock() -> None:
    """One import at a time (a session-end hook and the nightly run, or two windows closing together): the second waits
    and then finds the first one's digest, instead of both sending the same session to the model."""
    global _LOCK
    try:
        import fcntl
    except ImportError:  # Windows：不加锁，最坏是同一会话提炼两次
        return
    path = state_file().with_name("import.lock")
    path.parent.mkdir(parents=True, exist_ok=True)
    _LOCK = path.open("w")
    fcntl.flock(_LOCK, fcntl.LOCK_EX)


def _progress(msg: str) -> None:
    if os.environ.get("LMEMORY_PROGRESS") == "1":
        print(f"[progress] {msg}", file=sys.stderr, flush=True)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--vault", default=vault_path())
    ap.add_argument("--days", type=int, default=7, help="how many days back, today included (default 7)")
    ap.add_argument("--all", "--all-history", action="store_true", dest="all_history",
                    help="import all available session history")
    ap.add_argument("--yesterday", action="store_true", help="only yesterday (what the nightly job runs)")
    ap.add_argument("--distill", action="store_true", help="also ask the model lane what each session decided")
    ap.add_argument("--dry-run", action="store_true", help="write nothing, send nothing: say what would happen")
    ap.add_argument("--consent", action="store_true", help="record your yes for the nightly job, then import")
    ap.add_argument("--revoke", action="store_true", help="the nightly job stops importing")
    ap.add_argument("--nightly", action="store_true", help="run only when consent was given (used by nightly.py)")
    ap.add_argument("--file", action="append", default=[], help="import this transcript only, all its days "
                    "(the session-end hook); runs only when consent was given")
    ap.add_argument("--overlap", choices=("link", "skip"), default="",
                    help="a session another collector's daily log already has: link the page to that log (default), or "
                         "write no page; saved with --consent")
    ap.add_argument("--local", action="store_true", help="write the excerpt only, never call a model (what the "
                    "turn-end hooks run; the session-end hook distills)")
    ap.add_argument("--intraday", action="store_true", help="today and yesterday, only when consent was given, with the "
                    "lane recorded then (what a daytime timer runs)")
    ap.add_argument("--undo", default="", metavar="RUN", help="take back everything run RUN wrote (its id is in "
                    "90 系统文件/自动化/记忆变更记录.md)")
    ap.add_argument("--exclude-root", action="append", default=[], help="never import sessions under this project "
                    "root; repeatable, saved with --consent")
    ap.add_argument("--distill-max", type=int, default=DISTILL_SESSIONS,
                    help="distill at most this many sessions, newest first (0 = unlimited)")
    ap.add_argument("--cli", default="", help=argparse.SUPPRESS)
    ap.add_argument("--model", default="", help=argparse.SUPPRESS)
    args = ap.parse_args()
    if args.cli:
        os.environ["LMEMORY_LEARN_CLI"] = args.cli
    if args.model:
        os.environ["LMEMORY_LEARN_MODEL"] = args.model
    if args.revoke:
        save_state({**load_state(), "consent": False})
        print(json.dumps({"import": "revoked"}))
        return 0
    if not args.vault:
        print("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault", file=sys.stderr)
        return 2
    vault = Path(args.vault).expanduser()
    if args.undo:
        import capture_ledger

        res = capture_ledger.undo(vault, args.undo)
        print(json.dumps(res, ensure_ascii=False))
        return 0 if res.get("undo") == "done" else 1
    st = load_state()
    scheduled = args.nightly or args.intraday or bool(args.file)
    if scheduled and not st.get("consent"):
        print(json.dumps({"import": "off", "reason": "no consent yet (import_sessions.py --consent)",
                          "chars": 0, "writes": []}))
        return 0
    distill_on = (args.distill or bool(scheduled and st.get("distill"))) and not args.local
    skipped_distill = ""
    manual_distill = bool(args.distill and not scheduled)
    if scheduled and st.get("cli") and not args.cli:
        # 会话结束时在会话自己的环境里跑：shell 里碰巧有哪个 API key 就发给谁，不该由它决定。用同意时点名的那条
        os.environ["LMEMORY_LEARN_CLI"] = st["cli"]
    if not args.dry_run:
        hold_lock()
    today = date.today()
    if args.yesterday or args.nightly:
        since = until = today - timedelta(days=1)
    elif args.intraday:
        since, until = today - timedelta(days=1), today
    elif args.all_history or args.days <= 0:
        since, until = date(1970, 1, 1), today
    else:
        since, until = today - timedelta(days=max(args.days, 1) - 1), today
    files = [Path(f).expanduser() for f in args.file if Path(f).expanduser().is_file()]
    if args.file:
        since, until = date(1970, 1, 1), today
        if not files:
            print(json.dumps({"import": "skipped", "reason": "transcript not found", "chars": 0, "writes": []}))
            return 0
    roots_out = [str(Path(r).expanduser().resolve()) for r in args.exclude_root] or list(st.get("exclude_roots") or [])
    dropped: dict[str, str] = {}
    _progress("scanning transcripts...")
    entries = collect(since, until, files or None, roots_out, dropped)
    _progress(f"found {len(entries)} session entries, deduplicating...")
    folder = zones.path(vault, FOLDER)
    global PAGE_LANG
    PAGE_LANG = zones.lang(vault)
    entries, forked_pages, forks_dropped = dedupe_forks(entries, folder)
    overlap = args.overlap or st.get("overlap") or "link"
    ids, days = daily_coverage(vault)
    import corrections

    cands = corrections.pending(folder)
    have = existing(folder)
    sessions_by_day: dict[str, set[str]] = defaultdict(set)
    for sid, day in have:
        sessions_by_day[day].add(sid)
    for e in entries:
        day, sid = e["day"].isoformat(), e["id"]
        peers = sessions_by_day[day]
        peers.add(sid)
        if args.file and e["agent"] == "codex" and ((day, sid[:8]) in cands or any(
                d == day and known != sid and sid.startswith(known) for known, d in ids)):
            peers.update(codex_prefix_peers(sid[:8]))
    covered = skipped_covered = 0
    for e in entries:
        e["covered_by"] = covered_by(e, ids, days, sessions_by_day[e["day"].isoformat()])
        covered += bool(e["covered_by"])
    if overlap == "skip":
        skipped_covered = sum(1 for e in entries if e["covered_by"])
        entries = [e for e in entries if not e["covered_by"]]
    removed = [path for (sid, _day), path in have.items() if sid in dropped]
    distill_candidates = sorted(
        (
            e for e in entries
            if len(e["turns"]) >= DISTILL_MIN_TURNS
            and not old_digest(have.get((e["id"], e["day"].isoformat())), len(e["turns"]))
        ),
        key=lambda e: e["turns"][-1]["ts"],
        reverse=True,
    )
    if args.distill_max > 0:
        distill_candidates = distill_candidates[:args.distill_max]
    to_distill = {id(e) for e in distill_candidates}
    distill_target = len(to_distill) if distill_on and not args.dry_run else 0
    total_entries = len(entries)
    _progress(f"importing {total_entries} sessions (pending distill: {distill_target})")
    import capture_ledger

    rid = capture_ledger.run_id()
    changed_pages: list[dict] = []   # 这一轮新写进提炼的行，记进变更记录
    verdicts: list[dict] = []
    touched: list[Path] = []          # 这一轮写过或删过的文件，进同一个提交
    written, kept, sent, calls, failed, incremental = [], [], 0, 0, 0, 0
    distill_attempt = 0
    blocked = {"deferred": 0, "skipped": 0}
    exp_cards = exp_failed = exp_uses = 0
    import experience
    uses_on = experience.digest_on() and not args.dry_run
    for idx, e in enumerate(entries, 1):
        if uses_on:
            # 经验卡被提出、被采纳（回复里带了卡号、下一句说照做了）：只读记录，不调模型，摘要按它排序
            try:
                exp_uses += experience.record_uses(vault, f"{e['agent']}:{e['id'][:8]}", e["turns"])
            except Exception as exc:  # noqa: BLE001
                print(f"experience uses: {str(exc)[:200]}", file=sys.stderr)
        before = have.get((e["id"], e["day"].isoformat()))
        target = folder / file_name(e)
        if before and e["agent"] == "codex" and before.name.endswith(f"（{e['id'][:8]}）.md"):
            target = before  # Existing links to an uncontested short name stay valid.
        if target.exists() and frontmatter(target).get("source") != MARK:
            kept.append(target.name)
            continue
        if before and before.exists():
            e["superseded_by"] = frontmatter(before).get("superseded_by", "")
        page = render(e)
        digest = old_digest(before, len(e["turns"]))
        covers = len(e["turns"])
        fresh = False
        attempted_distill = False
        if not digest and distill_on and id(e) in to_distill:
            attempted_distill = True
            distill_attempt += 1
            _progress(f"distilling {distill_attempt}/{distill_target} ({e['agent']} {e['day'].isoformat()})...")
            prior, done = prior_digest(before, e)
            incremental += bool(done)
            state: dict = {}
            lessons = None
            try:
                digest, n = distill(e, page, vault, args.dry_run, start=done, prior=prior, state=state)
                sent += n
                calls += 1
                fresh = bool(digest)
                lessons = state.get("lessons")
            except Exception as exc:  # noqa: BLE001  模型失败不影响本地摘录
                import llm

                if state.get("covers", 0) > done:
                    digest = state["partial_digest"]
                    covers = state["covers"]
                    sent += state.get("chars", 0)
                    calls += 1
                    fresh = bool(digest)
                    lessons = state.get("lessons")
                if manual_distill and isinstance(exc, llm.NoModel):
                    # 手动要提炼、却没有任何模型通道：说一次没做，后面的会话不再试，摘录照写，不算失败
                    distill_on = False
                    skipped_distill = ("no model lane (no API key, no logged-in agent CLI): the excerpts were written, "
                                       "nothing was sent; log in to claude / codex / grok or set a key, then run this again")
                    print("distill skipped: " + skipped_distill, file=sys.stderr)
                elif isinstance(exc, llm.NoModel):
                    blocked[exc.state] += 1
                else:
                    failed += 1
                    print(f"distill {target.name}: {str(exc)[:200]}", file=sys.stderr)
            if (fresh or args.dry_run) and experience.enabled():
                # 经验卡（实验，LMEMORY_EXPERIENCE=1）：优先复用单次 JSON 提炼返回的 lessons；仅纯文本兼容回退才调 extract
                link = f"[[{zones.canon(vault, str(target.relative_to(vault)).replace(os.sep, '/')).removesuffix('.md')}]]"
                try:
                    excerpt = "\n".join(_turn_text(t, PAGE_LANG == "en") for t in e["turns"][done:covers])
                    if args.dry_run:
                        cards, n = [], 0
                    elif lessons is not None:
                        cards, n = _save_lessons(e, lessons, excerpt, vault, link), 0
                    else:
                        cards, n = experience.extract(e, excerpt, vault, link, args.dry_run)
                    sent += n
                    for card in cards:
                        touched.append(card)
                        changed_pages.append({"path": card, "agent": e["agent"], "session": e["id"],
                                              "added": ["经验卡：" + card.stem.removeprefix("经验｜")]})
                    exp_cards += len(cards)
                except Exception as exc:  # noqa: BLE001
                    exp_failed += 1
                    print(f"experience {target.name}: {str(exc)[:200]}", file=sys.stderr)
        mine = []
        if fresh and not args.dry_run and covers == len(e["turns"]):
            day, sid = e["day"].isoformat(), e["id"]
            mine = cands.pop((day, sid), [])
            prefix = sid[:8]
            if prefix != sid and not any(other != sid and other.startswith(prefix) for other in sessions_by_day[day]):
                mine += cands.pop((day, prefix), [])
        if mine:
            # 你当场说的纠正，提炼里有对应的行就挂上那一行；没有就用你的原话补记进提炼（提炼漏掉的往往正是这一句）
            link = f"[[{zones.canon(vault, str(target.relative_to(vault)).replace(os.sep, '/')).removesuffix('.md')}]]"
            settled = corrections.settle(mine, [ln for ln in digest.splitlines() if ln.strip().startswith(("-", "*"))])
            extra = [corrections.own_line(r) for r in settled if not r["ok"] and r["said"].strip()]
            if extra:
                digest = digest.rstrip("\n") + "\n" + "\n".join(extra) + "\n"
            verdicts += [{**r, "link": link} if r["ok"] or not r["said"].strip()
                         else {**r, "link": link, "ok": True, "kind": "补记", "line": corrections.own_line(r)[2:]}
                         for r in settled]
        if not digest:
            # 这次没提炼（每轮的本地导入、提炼失败、超出这一轮的上限）：上次提炼的留着，并照实记它只覆盖到第几轮，
            # 下次提炼只发新增的那几轮
            prior, done = prior_digest(before, e)
            if prior:
                digest, covers = "\n".join(prior), done
        if digest:
            page = render(e, digest, covers)
        if fresh and not args.dry_run:
            had = set(old_lines(before))
            new = [ln for ln in digest.splitlines() if ln.strip().startswith(("-", "*"))]
            added = [ln for ln in new if ln not in had and not any(x in ln for x in NONE_LINES)]
            if added:
                changed_pages.append({"path": target, "agent": e["agent"], "session": e["id"], "added": added})
        if not args.dry_run:
            if before and before.exists():
                supplement, protected = saved_supplements(before)
                if protected:
                    page = page.replace("---\n", "---\nsecret: true\n", 1)
                if supplement:
                    page += "\n" + redact(supplement) + "\n"
            folder.mkdir(parents=True, exist_ok=True)
            tmp = target.with_name(target.name + ".tmp")
            tmp.write_text(page, encoding="utf-8")
            os.replace(tmp, target)
            if before and before != target and before.exists():
                before.unlink()  # 会话改了标题：换成新文件名，不留两份
                touched.append(before)
            touched.append(target)
        written.append(zones.canon(vault, str(target.relative_to(vault)).replace(os.sep, "/")))
        if attempted_distill or idx % 25 == 0 or idx == total_entries:
            _progress(f"imported {idx}/{total_entries} sessions (distilled: {calls}, failed: {failed})")
    if not args.dry_run:
        gone = []
        for path in forked_pages + removed:  # 整段都在另一个会话里的旧页；标了不记的会话以前写过的页
            if path.exists() and frontmatter(path).get("source") == MARK:
                path.unlink()
                gone.append(path)
        superseded = supersede_replaced(vault, {e.get("root") for e in entries if e.get("root")})
        touched += [old for old, _new in superseded]
        if verdicts:
            # hook 当场记下的候选先原样进一次提交：撤销这一轮时候选回到"待判定"，而不是跟着消失
            capture_ledger.commit(vault, rid, sorted({v["page"] for v in verdicts}), "纠正候选（hook 记下）", tagged=False)
        touched += corrections.mark(verdicts)
        log_run(vault, rid, changed_pages, verdicts, gone, touched + gone, superseded)
    if args.consent and not args.dry_run:
        save_state({**st, "consent": True, "distill": bool(args.distill), "overlap": overlap, "cli": args.cli,
                    "exclude_roots": roots_out,
                    "at": datetime.now(timezone.utc).isoformat(timespec="seconds")})
    row = {"import": "dry-run" if args.dry_run else "done", "from": since.isoformat(), "through": until.isoformat(),
           "sessions": len({e["id"] for e in entries}), "pages": len(entries),
           "turns": sum(len(e["turns"]) for e in entries), "agents": sorted({e["agent"] for e in entries}),
           "distilled": calls, "distill_incremental": incremental, "distill_failed": failed, "chars": sent, "overlap": overlap,
           **{f"distill_{state}_count": count for state, count in blocked.items() if count},
           **({"distill_skipped": skipped_distill} if skipped_distill else {}),
           "covered_by_daily_log": covered, "skipped_covered": skipped_covered, "fork_duplicates": forks_dropped,
           "kept_out": sum(1 for v in dropped.values() if v == "kept out"), "removed_kept_out": len(removed),
           "writes": [zones.real(vault, w) for w in written[:20]] + ([f"… {len(written) - 20} more"] if len(written) > 20 else []),
           "kept_foreign": kept,
           **({"experience_cards": exp_cards, "experience_failed": exp_failed} if experience.enabled() else {}),
           **({"experience_uses": exp_uses} if exp_uses else {})}
    print(json.dumps(row, ensure_ascii=False))
    return 1 if failed and not calls else 0


if __name__ == "__main__":
    raise SystemExit(main())
