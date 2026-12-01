#!/usr/bin/env python3
"""Pick one canonical row for a literal query. Exit 1 if none or ambiguous."""
from __future__ import annotations

import argparse
import functools
import os
import re
import sys
import unicodedata
from datetime import date
from pathlib import Path

# 别名表是宿主的资产，放在库里（跟着库同步、进库的 git 快照），代码目录里那份只是样例兜底。
MAP_REL = "90 系统文件/canonical_sources.psv"


def map_for(vault: Path | None) -> Path:
    """The alias table in force: `LMEMORY_MAP`, else the vault's own table, else the shipped sample."""
    raw = os.environ.get("LMEMORY_MAP", "").strip()
    if raw:
        return Path(raw)
    if vault is not None:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import zones

        if zones.path(vault, MAP_REL).is_file():
            return zones.path(vault, MAP_REL)
    return Path(__file__).resolve().parent / "canonical_sources.psv"


PARTICLES = set("的了着过地得")
_CJK_RUN_RE = re.compile(r"[\u3400-\u9fff]+")
_CLAUSE_TAIL_PARTICLE = set("吗呢吧啊没")
_DE_PROTECT_PREV = set("目标")
_ASCII_WORD = re.compile(r"[a-z0-9]")
LITERAL_IDENTIFIER = re.compile(r"(?<![A-Za-z0-9_])_*[A-Z][A-Z0-9]*(?:_+[A-Z0-9]+)+_*(?![A-Za-z0-9_])")


def parse_frontmatter(path: Path) -> dict[str, str]:
    return _frontmatter(path) or {}


def _frontmatter(path: Path) -> dict[str, str] | None:
    if not path.is_file():
        return None
    text = path.read_text(encoding="utf-8", errors="replace")
    if not text.startswith("---"):
        return {}
    parts = text.split("---", 2)
    if len(parts) < 3:
        return {}
    found: dict[str, str] = {}
    for raw in parts[1].splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or ":" not in line:
            continue
        name, val = line.split(":", 1)
        found[name.strip()] = val.strip().strip('"').strip("'")
    return found


def parse_day(raw: str) -> date | None:
    text = (raw or "").strip()
    if not text:
        return None
    try:
        return date.fromisoformat(text[:10])
    except ValueError:
        return None


DEAD_STATUSES = {"superseded", "retired", "rejected", "deprecated", "archived"}


def in_force(fm: dict[str, str], today: date) -> tuple[bool, str, str]:
    valid_from = parse_day(fm.get("valid_from") or fm.get("verified_at") or "")
    invalid_at = parse_day(fm.get("invalid_at") or "")
    valid_s = valid_from.isoformat() if valid_from else ""
    invalid_s = invalid_at.isoformat() if invalid_at else ""
    # a replaced or rejected page must not be claimed by the lock or listed in L0
    if (fm.get("status") or "").strip().lower() in DEAD_STATUSES:
        return False, valid_s, invalid_s
    if valid_from and valid_from > today:
        return False, valid_s, invalid_s
    if invalid_at and invalid_at <= today:
        return False, valid_s, invalid_s
    return True, valid_s, invalid_s


def live_rows(
    rows: list[tuple[str, list[str], str, str]],
    vault: Path | None,
    today: date | None = None,
) -> list[tuple[str, list[str], str, str]]:
    """Drop expired / not-yet-valid / missing sources when a vault is given."""
    if vault is None:
        return rows
    today = today or date.today()
    kept: list[tuple[str, list[str], str, str]] = []
    for case_id, aliases, source, anchor in rows:
        meta = _frontmatter(vault / source)
        if meta is not None and in_force(meta, today)[0]:
            kept.append((case_id, aliases, source, anchor))
    return kept


def _strip_cjk_particles(run: str) -> str:
    """Strip structural Chinese particles only in longer runs (>= 4 chars) so 2-3 char content words
    such as 目的地 / 得到 / 过时 stay intact."""
    n = len(run)
    if n <= 3:
        return run
    out: list[str] = []
    for i, ch in enumerate(run):
        prev = run[i - 1] if i > 0 else ""
        nxt = run[i + 1] if i + 1 < n else ""
        if ch == "的":
            if prev in _DE_PROTECT_PREV or nxt == "确" or i == 0:
                out.append(ch)
            continue
        if ch == "了":
            if i > 0 and (i == n - 1 or nxt in _CLAUSE_TAIL_PARTICLE) and nxt not in ("解", "结"):
                continue
        if ch in ("过", "着"):
            if i > 0 and nxt in ("了", "吗", "的"):
                continue
        out.append(ch)
    return "".join(out)


@functools.lru_cache(maxsize=65536)
def _norm_spaced(value: str) -> str:
    """Normalized string that preserves a single space only between adjacent ASCII alphanumeric tokens
    so Latin substring matching can enforce word boundaries."""
    pieces: list[str] = []
    need_space = False
    for char in unicodedata.normalize("NFKC", value or ""):
        if char.isspace() or unicodedata.category(char).startswith(("P", "S")):
            need_space = True
            continue
        low = char.lower()
        if need_space and pieces and pieces[-1].isascii() and pieces[-1].isalnum() and low.isascii() and low.isalnum():
            pieces.append(" ")
        pieces.append(low)
        need_space = False
    joined = "".join(pieces)
    return _CJK_RUN_RE.sub(lambda m: _strip_cjk_particles(m.group(0)), joined)


def _bounded_in(needle: str, haystack: str) -> bool:
    """True when normalized `needle` appears in `haystack` on ASCII word boundaries whenever its edges are Latin/digit."""
    ns = _norm_spaced(needle)
    hs = _norm_spaced(haystack)
    if not ns or not hs:
        return False
    left = r"(?<![a-z0-9])" if (ns[0].isascii() and ns[0].isalnum()) else ""
    right = r"(?![a-z0-9])" if (ns[-1].isascii() and ns[-1].isalnum()) else ""
    return re.search(left + re.escape(ns) + right, hs) is not None


@functools.lru_cache(maxsize=65536)
def normalize(value: str) -> str:
    """Pure: the same string always normalizes the same way, so a resident lookup process keeps the results
    (each lookup otherwise re-normalizes every alias in the table)."""
    return _norm_spaced(value).replace(" ", "")


def load_rows(path: Path) -> list[tuple[str, list[str], str, str]]:
    rows: list[tuple[str, list[str], str, str]] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw or raw.startswith("#"):
            continue
        parts = raw.split("|", 3)
        if len(parts) != 4:
            raise ValueError(f"routing map row: {raw}")
        case_id, aliases_raw, source, anchor = parts
        aliases = [item.strip() for item in aliases_raw.split(";") if item.strip()]
        rows.append((case_id, aliases, source, anchor))
    return rows


def rows_for_lock(query: str, rows: list[tuple[str, list[str], str, str]], vault: Path):
    """Only an exact shortcut with an answer supported by its source can skip recall."""
    import kb
    import zones
    from corrections import LINE_CORRECTION_PREFIXES
    from lmemory_redact import is_secret_page

    q = normalize(query)
    identifiers = set(LITERAL_IDENTIFIER.findall(query))
    matched = []
    for case, aliases, relative, anchor in rows:
        exact = [alias for alias in aliases if q and normalize(alias) == q]
        evidence = normalize(anchor)
        if not exact or not evidence:
            continue
        source = vault / relative
        try:
            resolved = source.resolve()
            root = vault.resolve()
            if not resolved.is_relative_to(root):
                continue
            paths = {relative, resolved.relative_to(root).as_posix()}
            meta = _frontmatter(resolved)
            if meta is None or any(is_secret_page(zones.canon(vault, path), meta) for path in paths):
                continue
            text = resolved.read_text(encoding="utf-8", errors="replace")
            if any(kb.reason(vault, path, text) for path in paths):
                continue
            if kb.fm_reason(kb.head_of(text)) and not any(kb._under(path, kb.mine_marked(vault)) for path in paths):
                continue
            if identifiers and not identifiers.issubset(LITERAL_IDENTIFIER.findall(text)):
                continue
            body = text.partition("\n---")[2] if text.startswith("---\n") else text
            if meta.get("type") == "session-excerpt":
                continue
            lines = body.splitlines()
            for index, line in enumerate(lines):
                if index + 1 < len(lines) and lines[index + 1].lstrip().startswith(LINE_CORRECTION_PREFIXES):
                    continue
                line = re.sub(r"^\s*(?:>\s*)+(?:\[!\w+\]\s*)?", "", line).strip()
                if not line or re.search(r"[?？]", line):
                    continue
                sentences = re.split(r"(?<=[.!])\s+|(?<=[。！])", line)
                # Match the whole statement so a shorter anchor cannot lose a negation in the source.
                quote = next((part.strip() for part in [line, *sentences] if normalize(part) == evidence), None)
                if quote:
                    matched.append((case, exact, relative, quote))
                    break
        except (OSError, RuntimeError):
            continue
    return matched


def stands_in_for(q: str, a: str) -> bool:
    """A query shorter than the alias may stand in for it only when it is most of it.

    `how` sits inside `how to handle clippings` without meaning it, so a latin
    fragment has to carry the alias. One CJK character already carries a word.
    """
    if all(ord(char) < 128 for char in q):
        return len(q) >= 4 and len(q) * 2 >= len(a)
    return len(q) >= 2


LOCK_BAND = 100


def carries(a: str, q: str) -> bool:
    """An alias inside a longer question locks only when it carries the question.

    `日更` sits inside `日更能不能交给云端跑` without being what the question is about.
    """
    return len(a) >= 4 or len(a) * 2 >= len(q)


def alias_score(query: str, alias: str) -> int:
    q = normalize(query)
    a = normalize(alias)
    if not q or not a:
        return 0
    if a == q:
        qs, as_ = _norm_spaced(query), _norm_spaced(alias)
        # Prevent cross-space ASCII collisions like "not e" == "note" while allowing CJK/punct variants.
        if qs == as_ or not (qs.isascii() and as_.isascii() and (" " in qs) != (" " in as_)):
            return 1000 + len(a)
    if a in q and _bounded_in(alias, query):
        # below LOCK_BAND: still ranks the suggestion, never claims the page
        return 500 + len(a) if carries(a, q) else 60 + len(a)
    if q in a and stands_in_for(q, a) and _bounded_in(query, alias):
        return 100 + len(q)
    return 0


HINT_FUNCTION = set("的了我你他她它吗呢吧啊么什怎样哪是有在要不能会该这那个")


def is_cjk(char: str) -> bool:
    return "\u3400" <= char <= "\u9fff"


@functools.lru_cache(maxsize=512)
def hint_terms(text: str) -> tuple[frozenset[str], frozenset[str]]:
    bigrams = frozenset(left + right for left, right in zip(text, text[1:])
                        if is_cjk(left) and is_cjk(right) and left not in HINT_FUNCTION and right not in HINT_FUNCTION)
    return bigrams, frozenset(c for c in text if not is_cjk(c))


def near_score(query: str, alias: str) -> int:
    """Weaker overlap for suggestions only. Never used as a canonical hit."""
    hit = alias_score(query, alias)
    if hit:
        return hit
    q = normalize(query)
    a = normalize(alias)
    if len(q) < 2 or len(a) < 2:
        return 0
    n = 0
    for left, right in zip(q, a):
        if left != right:
            break
        n += 1
    if n >= 2:
        return 40 + n
    # 汉字只算连着的双字，而且不算虚字双字：零散的单字（「剪辑」和「剪藏原件」共有「剪」「件」）、
    # 「什么」这种问句词，都不说明问的是这一页
    q_cjk, q_other = hint_terms(q)
    a_cjk, a_other = hint_terms(a)
    shared = q_cjk & a_cjk
    if shared:
        return 21 + len(shared)
    overlap = len(q_other & a_other)
    if overlap >= 2:
        return 20 + overlap
    return 0


def scores_for(query: str, rows: list[tuple[str, list[str], str, str]]) -> dict[str, int]:
    scores: dict[str, int] = {}
    for case_id, aliases, _source, _anchor in rows:
        best = 0
        for alias in aliases:
            best = max(best, alias_score(query, alias))
        if best >= LOCK_BAND:
            scores[case_id] = best
    return scores


def pick(scores: dict[str, int], source_by_id: dict[str, str]) -> str | None:
    if not scores:
        return None
    top = max(scores.values())
    winners = [case_id for case_id, score in scores.items() if score == top]
    if len(winners) == 1:
        return winners[0]
    if len({source_by_id[case_id] for case_id in winners}) == 1:
        return sorted(winners)[0]
    return None


def lookup(
    query: str,
    rows: list[tuple[str, list[str], str, str]],
    vault: Path | None = None,
    today: date | None = None,
) -> tuple[str, str, str] | None:
    rows = live_rows(rows, vault, today)
    source_by_id = {case_id: source for case_id, _aliases, source, _anchor in rows}
    winner = pick(scores_for(query, rows), source_by_id)
    if winner is None and len(query.split()) > 1:
        # Token fallback: only whole-alias hits count. A token that is just a fragment of an
        # alias (`纠错` in `纠错优先级`) must not speak for the rest of `Claude Code 纠错`.
        token_scores: dict[str, int] = {}
        for token in query.split():
            for case_id, score in scores_for(token, rows).items():
                if score < 500:
                    continue
                token_scores[case_id] = token_scores.get(case_id, 0) + score
        winner = pick(token_scores, source_by_id)
    if winner is None:
        return None
    for case_id, _aliases, source, anchor in rows:
        if case_id == winner:
            return case_id, source, anchor
    return None


def suggestions(
    query: str,
    rows: list[tuple[str, list[str], str, str]],
    limit: int = 5,
    vault: Path | None = None,
    today: date | None = None,
) -> list[tuple[int, str, str, str]]:
    ranked: list[tuple[int, str, str, str]] = []
    for case_id, aliases, source, _anchor in rows:
        best = 0
        best_alias = aliases[0] if aliases else ""
        for alias in aliases:
            score = near_score(query, alias)
            if score > best:
                best = score
                best_alias = alias
        if best:
            ranked.append((best, case_id, best_alias, source))
    ranked.sort(key=lambda item: (-item[0], item[1]))
    if vault is None:
        return ranked[:limit]
    today = today or date.today()
    live = []
    for item in ranked:
        if len(live) == limit:
            break
        meta = _frontmatter(vault / item[3])
        if meta is not None and in_force(meta, today)[0]:
            live.append(item)
    return live[:limit]


def query_conflict(
    query: str,
    rows: list[tuple[str, list[str], str, str]],
    vault: Path | None = None,
    today: date | None = None,
) -> dict | None:
    """Ask the host when a miss is a tie between two different pages in the hit band.

    Hit band is alias_score >= 100. Weak overlap hints (20–40) are not a choice.
    """
    live = live_rows(rows, vault, today)
    if not live or lookup(query, live) is not None:
        return None
    source_by_id = {case_id: source for case_id, _aliases, source, _anchor in live}
    scores = scores_for(query, live)
    if not scores:
        token_scores: dict[str, int] = {}
        for token in query.split():
            for case_id, score in scores_for(token, live).items():
                token_scores[case_id] = token_scores.get(case_id, 0) + score
        scores = token_scores
    if not scores:
        return None
    top = max(scores.values())
    if top < 100:
        return None
    winners = [case_id for case_id, score in scores.items() if score == top]
    files = {source_by_id[cid] for cid in winners if cid in source_by_id}
    if len(winners) < 2 or len(files) < 2:
        return None
    left_id, right_id = sorted(winners)[:2]

    def named(case_id: str) -> tuple[str, str]:
        for cid, aliases, source, _anchor in live:
            if cid != case_id:
                continue
            best = 0
            name = aliases[0] if aliases else case_id
            for alias in aliases:
                score = alias_score(query, alias)
                if score > best:
                    best = score
                    name = alias
            return name, source
        return case_id, ""

    left_alias, left_source = named(left_id)
    right_alias, right_source = named(right_id)
    return {
        "kind": "ambiguous-query",
        "left": (left_id, left_alias, left_source, top),
        "right": (right_id, right_alias, right_source, top),
        "host_prompt": (
            f"「{query}」同时打到 {left_id}（{left_alias} → {left_source}）"
            f"和 {right_id}（{right_alias} → {right_source}）。锁不能猜。选一个，或说都不是。"
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--map", required=True)
    parser.add_argument("--vault", required=True)
    parser.add_argument("--query", default="")
    parser.add_argument("--route", default="")
    parser.add_argument("--suggest", action="store_true")
    parser.add_argument("--explain", action="store_true")
    parser.add_argument("--limit", type=int, default=5)
    args = parser.parse_args()
    rows = load_rows(Path(args.map))
    vault = Path(args.vault)

    if args.explain:
        if not args.query:
            return 2
        conflict = query_conflict(args.query, rows_for_lock(args.query, rows, vault), vault=vault)
        if not conflict:
            sys.stdout.write("conflict: no\n")
            return 0
        left_id, left_alias, left_source, left_score = conflict["left"]
        right_id, right_alias, right_source, right_score = conflict["right"]
        sys.stdout.write("conflict: yes\n")
        sys.stdout.write(f"conflict_kind: {conflict['kind']}\n")
        sys.stdout.write(
            f"conflict_left: {left_id}|{left_alias}|{left_source}|{left_score}\n"
        )
        sys.stdout.write(
            f"conflict_right: {right_id}|{right_alias}|{right_source}|{right_score}\n"
        )
        sys.stdout.write(f"host_prompt: {conflict['host_prompt']}\n")
        return 0

    if args.suggest:
        if not args.query:
            return 2
        for score, case_id, alias, relative_source in suggestions(
            args.query, rows, args.limit, vault=vault
        ):
            source = vault / relative_source
            if not source.is_file():
                continue
            sys.stdout.write(f"{case_id}|{alias}|{relative_source}|{score}\n")
        return 0

    if not args.query:
        return 2
    hit = lookup(args.query, rows_for_lock(args.query, rows, vault), vault=vault)
    if hit is None:
        return 1
    case_id, relative_source, anchor = hit
    source = vault / relative_source
    if not source.is_file():
        print(f"Canonical source missing: {source}", file=sys.stderr)
        return 1
    from lmemory_redact import redact

    sys.stdout.write(f"{case_id}|{relative_source}|{redact(anchor)}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
