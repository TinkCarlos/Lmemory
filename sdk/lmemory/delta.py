"""LD1: restore compact receipts from one private stdio connection and its local vault.

Pass a callable accepting MCP tools/call params and returning the first text block
(raise on RPC errors). Keep a single instance per ordered connection, not per user
of a shared gateway. Restored text, not a wire frame, is safe to pass to Answer.
"""
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from datetime import date, timedelta
from hashlib import sha256
import os
from pathlib import Path
import re
from time import perf_counter


_LABELS = {"a": "**答**：", "q": "- **问**：", "A": "**A**: ", "Q": "- **Q**: "}
_SPAN = re.compile(r"@([aAqQ])([1-9][0-9]{0,6}):([0-9]{1,7}):([0-9]{1,7})(…?)")
_MAX_PAGE = 1 << 20
_MAX_RECEIPT = 1 << 20


def _key(value):
    return sha256(value.encode("utf-8")).hexdigest()


class CitationView:
    """Per-receipt display: short log citations, verbatim evidence and a local source map."""

    def __init__(self, receipt):
        self.sources = {}
        self._headers = {}
        rows = receipt.split("\n")
        for i, line in enumerate(rows):
            if not line.startswith("- "):
                continue
            rel, sep, attrs = line[2:].rpartition(" tier=")
            if not sep or not rel.endswith(".md") or not attrs.startswith("log status=imported"):
                continue
            if "conflict=" in attrs:
                continue
            ref = f"[{len(self.sources) + 1}]"
            self.sources[ref] = rel
            # A context-only entry has no quote. Keep its human-readable title in the preview.
            title = ""
            if "(context)" in attrs:
                title = " " + re.sub(r"[（(][a-fA-F0-9-]{8,}[）)]$", "", Path(rel).stem)
            self._headers[i] = (ref, len(title))
            rows[i] = f"{ref}{title} log/imported{attrs[len('log status=imported'):]}"
        self.text = "\n".join(rows)

    def restore(self):
        rows = self.text.split("\n")
        for i, (ref, title_len) in self._headers.items():
            tail = rows[i][len(ref) + title_len + len(" log/imported"):]
            rows[i] = f"- {self.sources[ref]} tier=log status=imported{tail}"
        return "\n".join(rows)

    def verification(self, path, line, content):
        """A local verification delta. Pairs are (character offset, length) in the visible quote."""
        raw = {"path": path, "line": line, "content": content}
        rows = self.text.split("\n")
        for index, (ref, _) in self._headers.items():
            if self.sources[ref] != path:
                continue
            for row in rows[index + 1:]:
                if not row.startswith("  "):
                    break
                if row.startswith(f"  L{line}: "):
                    quote = row.split(": ", 1)[1].removesuffix("…")
                    chunks = []
                    start = 0
                    for match in re.finditer(r"[^\r\n]+", content):
                        part = match[0].strip()
                        if len(part) < 32:
                            continue
                        pos = quote.find(part[:32])
                        if pos < 0:
                            continue
                        n = min(len(part), len(quote) - pos)
                        if quote[pos:pos+n] != part[:n]:
                            continue
                        left = match.start() + match[0].index(part)
                        if start < left:
                            chunks.append(content[start:left])
                        chunks.append([pos, n])
                        start = left + n
                    if not chunks:
                        return raw
                    if start < len(content):
                        chunks.append(content[start:])
                    return {"ref": ref, "line": line, "parts": chunks}
        return raw

    def restore_verification(self, record):
        if "ref" not in record:
            return record
        ref, line = record["ref"], record["line"]
        rows = self.text.split("\n")
        index = next(i for i, (key, _) in self._headers.items() if key == ref)
        prefix = f"  L{line}: "
        quote = next(r[len(prefix):] for r in rows[index + 1:] if r.startswith(prefix))
        content = "".join(p if isinstance(p, str) else quote[p[0]:p[0]+p[1]] for p in record["parts"])
        return {"path": self.sources[ref], "line": line, "content": content}


_FOLLOW_UP = re.compile(
    r"这[个些项份里次样]|那[个些项份里次样]|它|上(?:次|一|面|述)|刚才|接着|继续|再(?:看|查|试|做)|然后|之前|原来|还有呢"
    r"|\b(?:it|that|this|these|those|them|previous|same|again|instead|continue|then"
    r"|ça|cela|cette|celui|celle|encore|précédent\w*|ensuite"
    r"|eso|esto|esa|ese|anterior\w*|entonces|continúa|otra vez)\b", re.I)
_DAY = re.compile(r"(?<!\d)(\d{4})[-/年](\d{1,2})[-/月](\d{1,2})(?!\d)")
_TIME_SHIFT = re.compile(r"现在|最新|刚刚|\d{1,2}月|\b(?:now|latest|ahora|maintenant)\b", re.I)

_RESET = re.compile(r"换个话题|另一个问题|先不谈|不说这个|\b(?:new topic|unrelated|switch topics?|different question)\b", re.I)
_ELLIPSIS = re.compile(
    r"^(?:那|再|还|能否|怎么|为什么|多少|原因|确认|改成|改为|试试|检查|修复|优化|看下|重新|帮我再|有没有)"
    r"|呢[？?。]?$|^(?:why|how (?:much|many|about)|what (?:about|else)|and|also|try|check|fix|update|"
    r"redo|change|use|do|keep|make|remove|add|show|run|please|pourquoi|et|y|por qué)\b", re.I)
# Only explicit names, not every English word. Fingerprints never leave this client.
_ENTITY = re.compile(r"[\x60“「《]([^\x60”」》\n]{2,64})[\x60”」》]|(?<![a-zA-Z0-9_])([a-zA-Z][a-zA-Z0-9_.-]{1,62}[a-zA-Z0-9])(?![a-zA-Z0-9_])")
_RELATIVE = re.compile(
    r"(?P<next>次日|翌日|第二天|后一天|下一天|\b(?:the )?(?:next day|following day|day after|lendemain|día siguiente)\b)"
    r"|(?P<prev>前一天|上一天|\b(?:the )?(?:previous day|day before|veille|día anterior)\b)"
    r"|(?P<same>当天|那天|\b(?:that day|same day|ese día|ce jour)\b)", re.I)
_CLOCK = re.compile(
    r"(?P<prev>昨天|昨日|\b(?:yesterday|ayer|hier)\b)|(?P<next>明天|明日|\b(?:tomorrow|mañana|demain)\b)"
    r"|(?P<same>今天|今日|\b(?:today|hoy|aujourd['’]hui)\b)", re.I)


def _entities(query):
    return {_key((name or word).casefold()) for name, word in _ENTITY.findall(query)
            if name or re.search(r"[0-9_.-]|[a-z][A-Z]|[A-Z]{2}", word)}


def _dated(query, anchor=None):
    days = _DAY.findall(query)
    clock = list(_CLOCK.finditer(query))
    relative = list(_RELATIVE.finditer(query))
    if len(days) + len(clock) + len(relative) != 1:
        return None
    try:
        if days:
            return date(*map(int, days[0])).isoformat()
        if relative and not anchor:
            return None
        base = date.today() if clock else date.fromisoformat(anchor)
        shift = {"prev": -1, "next": 1, "same": 0}[(clock or relative)[0].lastgroup]
        return (base + timedelta(days=shift)).isoformat()
    except (ValueError, OverflowError):
        return None


class DeltaSession:
    """Only references to local Markdown and previously returned lines can be expanded."""

    def __init__(self, vault):
        self.root = Path(vault).resolve(strict=True)
        if not self.root.is_dir():
            raise NotADirectoryError(self.root)
        self._recent = deque(maxlen=1024)
        self._paths = None
        self._reset = True
        self.stats = {}
        self.reset_dialogue()

    def reset_dialogue(self):
        """Forget user-turn continuity, independently of the lossless wire dictionary."""
        self._thread = None
        self._project = None
        self._history = deque(maxlen=3)
        self._recent_questions = deque(maxlen=3)
        self._subject = set()
        self._day = None
        self._last_meta = {}
        self._last_route = None

    def _catalog(self):
        start = perf_counter()
        paths = {}
        for parent, dirs, files in os.walk(self.root):
            dirs[:] = [s for s in dirs if not s.startswith(".") and s not in ("node_modules", "target", "__pycache__")]
            folder = Path(parent).relative_to(self.root).as_posix()
            prefix = "" if folder == "." else folder + "/"
            for name in files:
                if name.endswith(".md"):
                    rel = prefix + name
                    digest = _key(rel)[:12]
                    paths[digest] = rel if digest not in paths else None
        return paths, (perf_counter() - start) * 1000

    def _page(self, key):
        rel = self._paths.get(key)
        if not rel:
            raise ValueError("missing or ambiguous path")
        return rel

    def _lines(self, rel):
        path = (self.root / rel).resolve(strict=True)
        if not path.is_relative_to(self.root) or path.suffix != ".md" or not path.is_file():
            raise ValueError("unsafe Markdown source")
        with path.open("rb") as stream:
            raw = stream.read(_MAX_PAGE + 1)
        self.stats["local_bytes"] += len(raw)
        self.stats["local_reads"] += 1
        if len(raw) > _MAX_PAGE:
            raise ValueError("oversized Markdown source")
        return raw.decode("utf-8").split("\n")

    def _restore(self, frame):
        head, _, payload = frame.partition("\n")
        if len(frame) > 2 * _MAX_RECEIPT:
            raise ValueError("oversized frame")
        page = lines = None
        result = []
        size = 0
        for row in payload.split("\n"):
            if row.startswith("@@"):
                row = row[1:]
            elif row.startswith(("@p", "@i")):
                key, attrs = row[2:14], row[14:]
                if row.startswith("@i"):
                    attrs = "log status=imported" + attrs
                elif attrs.startswith(" "):
                    attrs = attrs[1:]
                else:
                    raise ValueError("invalid path record")
                row = f"- {self._page(key)} tier={attrs}"
                self.stats["paths"] += 1
            elif row.startswith("@r") and re.fullmatch("[0-9]{1,4}", row[2:]):
                row = self._recent[int(row[2:])]
                self.stats["reused"] += 1
            elif row.startswith("@"):
                match = _SPAN.fullmatch(row)
                if not match or not page:
                    raise ValueError("invalid quote record")
                tag, num, pos, length, suffix = match.groups()
                if lines is None:
                    lines = self._lines(page)
                start, offset, count = int(num) - 1, int(pos), int(length)
                block = " ".join(s for line in lines[start:start + 128] if (s := line.strip())).encode()
                if offset + count > len(block):
                    raise ValueError("quote outside source")
                text = block[offset:offset + count].decode()
                row = f"  L{num}: {_LABELS[tag]}{text}{suffix}"
                self.stats["spans"] += 1
            if row.startswith("- "):
                rel, sep, _ = row[2:].rpartition(" tier=")
                if sep and rel.endswith(".md"):
                    page, lines = rel, None
            n = len(row.encode())
            size += n + 1
            if size > _MAX_RECEIPT:
                raise ValueError("oversized receipt")
            if 32 <= n <= 8192:
                self._recent.appendleft(row)
            result.append(row)
        text = "\n".join(result)
        if not text.startswith("memory: ") or head != "@LD1:" + _key(text)[:32]:
            raise ValueError("receipt changed")
        return text

    def ask(self, send, query, *, route="evidence", project=None, previous_query=None, conversation_id=None):
        """Set a conversation_id and project for automatic follow-ups on one ordered connection."""
        if route not in ("evidence", "search"):
            raise ValueError("delta supports evidence and search only")
        if not conversation_id or conversation_id != self._thread or (project is not None and project != self._project):
            self.reset_dialogue()
        if conversation_id:
            self._thread = conversation_id
            if project is not None:
                self._project = project
            project = self._project
        key = _key(query.strip())
        # Expanding the last receipt isn't a new turn. Two consecutive user
        # requests with identical text, however, can refer to different steps.
        repeated = bool(self._history and key == self._history[0])
        again = repeated and self._last_route == "evidence" and route == "search"
        names = set()
        day = None
        continuation = False
        reset = False
        if conversation_id and project and not again:
            names = _entities(query)
            reset = _RESET.search(query) or (self._subject and names and self._subject.isdisjoint(names))
            day = _dated(query, None if reset else self._day)
            if self._history and not reset and len(query) <= 192:
                # Returning to an earlier user request after an intervening turn
                # can be a continuation. Only send the contiguous history.
                continuation = bool(key in self._recent_questions or _FOLLOW_UP.search(query) or _ELLIPSIS.search(query.strip())
                                    or self._subject & names or (_RELATIVE.search(query) and day))
        meta = {}
        if previous_query is not None:
            if not project or not project.strip() or not previous_query.strip():
                raise ValueError("an explicit project and previous question are required")
            meta["lmemory/after"] = _key(previous_query.strip())
        elif again:
            meta = self._last_meta
        elif (continuation and not (_DAY.search(query) or _TIME_SHIFT.search(query) or _CLOCK.search(query))
              and (day or not _RELATIVE.search(query))):
            meta["lmemory/after"] = self._history[0]
            if len(self._history) > 1:
                meta["lmemory/earlier"] = list(self._history)[1:]
            if day or self._day:
                meta["lmemory/day"] = day or self._day
        elif (conversation_id and project and self._history and not reset and not self._day
              and 3 <= len(query) <= 192 and not (_DAY.search(query) or _CLOCK.search(query)
              or _RELATIVE.search(query) or re.search(r"\d{1,2}月", query))):
            # Correlate one adjacent request on this stream only. No topic or date inheritance.
            meta["lmemory/adjacent"] = self._history[0]
        args = {"route": route, "query": query}
        if project is not None:
            args["project"] = project
        params = {"name": "lmemory_ask", "arguments": args}
        if meta:
            params["_meta"] = meta
        text = self._request(send, params)
        if conversation_id and project:
            if text.startswith("memory: none"):
                self._history.clear()
                self._recent_questions.clear()
                self._subject.clear()
                self._day = None
                self._last_meta = {}
                self._last_route = None
            elif not again:
                if reset or previous_query is not None:
                    self._recent_questions.clear()
                self._recent_questions.appendleft(key)
                # A single neighbour must not extend the next turn's history across a topic change.
                if "lmemory/after" not in meta or previous_query is not None:
                    self._history.clear()
                # The topic can outlive the three request digests, but cannot supply a fourth one.
                if names or not continuation or previous_query is not None:
                    self._subject = names
                self._history.appendleft(key)
                self._day = day or meta.get("lmemory/day")
                self._last_meta = meta
                self._last_route = route
        return text

    def _request(self, send, params):
        """Decode before returning text. If out of sync, re-query once with the legacy wire format."""
        self.stats = dict(paths=0, spans=0, reused=0, local_bytes=0, local_reads=0,
                          indexed_paths=0, fallbacks=0, restore_ms=0.0)
        request = dict(params, _meta={**params.get("_meta", {}), "lmemory/delta": int(not self._reset)})
        if self._paths is None:
            # The first RPC and the local directory scan are independent. Both finish inside this call.
            with ThreadPoolExecutor(max_workers=1) as pool:
                scan = pool.submit(self._catalog)
                frame = send(request)
                self._paths, self.stats["catalog_ms"] = scan.result()
                self.stats["indexed_paths"] = len(self._paths)
        else:
            frame = send(request)
        self._reset = False
        if not frame.startswith("@LD1:"):
            return frame
        start = perf_counter()
        try:
            return self._restore(frame)
        except (OSError, ValueError, IndexError):
            self._recent.clear()
            self._paths = None
            self._reset = True
            self.stats["fallbacks"] = 1
        finally:
            self.stats["restore_ms"] = (perf_counter() - start) * 1000
        response = send(params)
        if response.startswith("@LD1:"):
            raise ValueError("expected a full receipt after resync")
        return response
