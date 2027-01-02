"""Lmemory from Python: ask your memory a question, check its health, write a note.

    import lmemory
    a = lmemory.ask("how do we ship a release?")
    a.page, a.how, a.refused        # the page it came from, the one-line answer, True when the memory does not know
    a.references                    # knowledge-base pages (reference material), listed apart from the answer
    lmemory.note("Releases are tagged from main only.", kind="decision")

The memory is `vault=`, else `LMEMORY_VAULT` (`OBSIDIAN_VAULT`, the older name, also works), else the folder the
one-line install recorded (`~/.config/lmemory/vault`).
Lookups run on this machine; nothing is sent anywhere.
"""

from __future__ import annotations

import os
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

__version__ = "2.6.0"
ROUTES = ("search", "evidence", "preference", "correction", "memory", "project", "suggest", "raw")


def router_dir() -> Path:
    """The router's scripts: the copy installed with this package, else the repository this file sits in."""
    try:
        import lmemory_router  # 打包时随包装进来的那份路由器

        return Path(list(lmemory_router.__path__)[0]).resolve()  # 没有 __init__.py 的命名空间包，只有 __path__
    except ImportError:
        here = Path(__file__).resolve().parents[2] / "skill" / "lmemory" / "scripts"
        if (here / "route_knowledge.py").exists():
            return here
        raise RuntimeError("Lmemory's router scripts were not found; reinstall the package") from None


@dataclass
class Answer:
    """One receipt. `fields` holds every `key: value` line; the properties name the ones most callers need."""

    text: str
    fields: dict = field(default_factory=dict)

    @property
    def hits(self) -> list[dict]:
        """The pages recall listed, best first: `{"page", "tier", "status", "how"}`. A replaced page can be listed
        (tier `dead`, status `superseded`) so you see it was replaced; it is never the answer."""
        out: list[dict] = []
        inside = False
        for line in _receipt_lines(self.text):
            if line.startswith("recall:"):
                inside = line.strip() == "recall:"
                continue
            if not inside:
                continue
            if line.startswith("- "):
                head, _, rest = line[2:].partition(" tier=")
                meta = dict(kv.split("=", 1) for kv in ("tier=" + rest).split() if "=" in kv) if rest else {}
                out.append({"page": head.strip(), "tier": meta.get("tier", ""), "status": meta.get("status", ""), "how": ""})
            elif line.startswith("  how: ") and out:
                out[-1]["how"] = line[len("  how: "):].strip()
            elif not line.startswith(" "):
                inside = False
        return out

    @property
    def references(self) -> list[dict]:
        """Pages of the knowledge base the receipt listed apart (`knowledge_base:`): reference material someone else
        wrote, never the answer to what you decided. `{"page", "kb", "title", "source"}`, best first."""
        out: list[dict] = []
        inside = False
        for line in _receipt_lines(self.text):
            if line.startswith("knowledge_base:"):
                inside = True
                continue
            if not inside:
                continue
            if line.startswith("- "):
                head, sep, rest = line[2:].rpartition(" kb=")
                if not sep:
                    head, rest = rest, ""
                out.append({"page": head.strip(), "kb": rest.split()[0] if rest else "", "title": "", "source": ""})
            elif line.startswith("  title: ") and out:
                out[-1]["title"] = line[len("  title: "):].strip()
            elif line.startswith("  source: ") and out:
                out[-1]["source"] = line[len("  source: "):].strip()
            elif not line.startswith(" "):
                inside = False
        return out

    @property
    def state(self) -> str:
        """The receipt's first line, as one word: `direct` (a grounded shortcut or verified historical answer), `related`
        (only related pages: answer only if one of them states it outright), `none` (the memory does not have it;
        also `related` under strict mode)."""
        import re

        m = re.match(r"[a-z]+", self.fields.get("memory", ""))
        return m.group(0) if m else ""

    @property
    def memory_none(self) -> bool:
        """True when your memory has nothing on the question and only the knowledge base matched."""
        return self.fields.get("memory", "").startswith("none")

    def _top(self) -> dict:
        return next((h for h in self.hits if h["tier"] != "dead" and h["status"] != "superseded"), {})

    @property
    def page(self) -> str:
        """The page the answer comes from: the locked page on an exact match, else recall's best live page."""
        if self.refused:
            return ""
        if self.fields.get("canonical_match") == "true":
            return self.fields.get("source", "")
        return self._top().get("page", "")

    @property
    def how(self) -> str:
        """The one line that answers it (recall's `how:`), empty when the memory does not know."""
        return "" if self.refused else (self._top().get("how") or self.fields.get("how", ""))

    @property
    def refused(self) -> bool:
        return self.memory_none or self.fields.get("recall", "").startswith("none")

    @property
    def confidence(self) -> str:
        return self.fields.get("recall_confidence", "")

    def __str__(self) -> str:
        return self.text


def _receipt_lines(text: str) -> list[str]:
    # Older engines echoed the whole question, including pasted receipts, before retrieval_status.
    before, start, rest = text.partition("\nquery: ")
    query, end, result = rest.rpartition("\nretrieval_status: ")
    if start and end:
        text = before + start + " ".join(query.splitlines()) + end + result
    return text.splitlines()


def _parse(text: str) -> dict:
    out: dict = {}
    for line in _receipt_lines(text):
        if ": " in line and not line.startswith((" ", "-", "|")):
            k, v = line.split(": ", 1)
            out.setdefault(k.strip(), v.strip())
    return out


def _env(vault: str | os.PathLike | None) -> dict:
    env = dict(os.environ)
    if vault:  # 点名的文件夹优先：子进程里 LMEMORY_VAULT 会盖过 OBSIDIAN_VAULT，所以两个都设成它
        env["LMEMORY_VAULT"] = env["OBSIDIAN_VAULT"] = str(Path(vault).expanduser())
    return env


def _rust_bin() -> str | None:
    if os.environ.get("LMEMORY_FORCE_PYTHON") == "1":
        return None
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    repo_bin = Path(__file__).resolve().parents[2] / "target" / "release" / exe
    legacy = str(Path.home() / ".local/bin" / exe) if os.name != "nt" else ""
    for raw in (os.environ.get("LMEMORY_RUST_BIN", ""), str(repo_bin),
                str(Path.home() / ".local/share/lmemory/bin" / exe), legacy):
        if not raw:
            continue
        p = Path(raw).expanduser()
        try:
            if p.is_file() and os.access(p, os.X_OK):
                with p.open("rb") as fh:
                    magic = fh.read(2)
                if magic and magic != b"#!":
                    return str(p)
        except OSError:
            continue
    return None


def _route(route: str, question: str, vault: str | os.PathLike | None, timeout: float) -> Answer:
    rbin = _rust_bin()
    cmd = [rbin, "route", route, question] if rbin else [sys.executable, str(router_dir() / "route_knowledge.py"), route, question]
    proc = subprocess.run(cmd,
                          env=_env(vault), capture_output=True, text=True, timeout=timeout, stdin=subprocess.DEVNULL)
    if proc.returncode != 0:
        raise RuntimeError((proc.stderr or proc.stdout or f"router exited {proc.returncode}").strip()[-2000:])
    return Answer(proc.stdout.strip(), _parse(proc.stdout))


def ask(question: str, route: str = "search", vault: str | os.PathLike | None = None, timeout: float = 120) -> Answer:
    """Look the question up in the memory. `route` narrows where it looks (see ROUTES)."""
    if route not in ROUTES:
        raise ValueError(f"route must be one of {', '.join(ROUTES)}")
    return _route(route, question, vault, timeout)


def status(vault: str | os.PathLike | None = None) -> Answer:
    """Health of the memory and of the nightly job, with what to do when something is off."""
    return _route("status", "", vault, 120)


def note(text: str, kind: str = "note", vault: str | os.PathLike | None = None) -> str:
    """Write one line to today's notes page (a clue, not a rule), listed in the change ledger and one git commit."""
    rbin = _rust_bin()
    if rbin:
        cmd = [rbin] + (["--vault", str(Path(vault).expanduser())] if vault else []) + ["note", "--kind", kind, text]
        proc = subprocess.run(cmd, env=_env(vault), capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
        if proc.returncode != 0:
            raise ValueError((proc.stderr or proc.stdout or "note failed").strip())
        return proc.stdout.strip()
    sys.path.insert(0, str(router_dir()))
    import mcp_server

    saved_lm, saved_ob = os.environ.get("LMEMORY_VAULT"), os.environ.get("OBSIDIAN_VAULT")
    if vault:
        vstr = str(Path(vault).expanduser())
        os.environ["LMEMORY_VAULT"] = os.environ["OBSIDIAN_VAULT"] = vstr
    try:
        msg, err = mcp_server.note({"text": text, "kind": kind})
    finally:  # 不改调用方进程的环境
        for k, prev in (("LMEMORY_VAULT", saved_lm), ("OBSIDIAN_VAULT", saved_ob)):
            if prev is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = prev
    if err:
        raise ValueError(msg)
    return msg
