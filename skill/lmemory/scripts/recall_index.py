#!/usr/bin/env python3
"""L1 recall: a rebuildable SQLite FTS5 cache over the vault's Markdown.

The lock (canonical_lookup) stays the only thing that may claim a page. Recall only ranks.
Text is pre-split into CJK bigrams and latin words, so FTS5's own bm25() does the scoring.
The cache lives outside the vault, follows file mtimes, and can be deleted at any time.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import sqlite3
import sys
import time
import unicodedata
from collections.abc import Set as AbstractSet
from functools import lru_cache
from itertools import chain
from operator import add
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import zones  # noqa: E402
import lmemory_redact  # noqa: E402
import associate  # noqa: E402
import kb  # noqa: E402
import evidence  # noqa: E402
from canonical_lookup import LITERAL_IDENTIFIER  # noqa: E402

redact = lmemory_redact.redact
is_secret_page = lmemory_redact.is_secret_page  # 其他夜间脚本经 ri.is_secret_page 用它

SCHEMA_VERSION = "recall-v25"  # Skip log entity triggers, dead titles/triggers, and add compound/coverage gating.
IMPORTED_SOURCES = {"lmemory-import", "krouter-import"}
STRONG_W = 0.5  # 软权重 ≥ 此值才算"有效匹配词"
MIN_STRONG_MATCH = 2
SCORE_MIN = 8.5  # bm25×分层权重的绝对下限
SINGLE_TERM_SCORE = 25.0  # 只有一个有效词时，分数要高到这个程度才回答
# 双字"像词"的下限：df(xy)/min(df(x),df(y))；跨词边界的拼接双字通常 < 0.1
WORDNESS_MIN = 0.12
STATUS_LINE_RE = re.compile(r"^(active|provisional|candidate|superseded|retired|rejected|status|状态)\b", re.I)
SKIP_PARTS = {"Clippings", ".trash", ".obsidian", "迁移备份", "node_modules", ".git"}
RULE_PREFIXES = (
    "02 经验与方法/",
    "90 系统文件/Agent记忆/",
    "90 系统文件/自动化/",
)
RULE_FILES = {"AGENTS.md", "Agent第二大脑.md", "01 项目/项目.md"}
DEAD_STATUS = {"superseded", "retired", "rejected", "deprecated", "archived"}
PAST_LOOKUP = re.compile(
    r"\b(?:formerly|previously|used to|(?:old|prior) (?:rule|policy|version|setting))\b|当初|以前|原先|旧版", re.I
)
HOW_MAX = 80
# 经验卡（experience.py）：别的任务里的经验，只作为「建议」另行输出，不进事实召回
EXPERIENCE_DIR = "02 经验与方法/经验卡"
# 技能（skills.py）：经验长成的做法，同样只在会话开始的摘要里列名字，宿主要用时取全文，不进事实召回
SKILLS_DIR = "02 经验与方法/技能"


def skills_rel(vault) -> str:
    """This vault's skills folder: an English vault whose zones file predates the `Skills` row still gets `Skills`."""
    rel = zones.real(vault, SKILLS_DIR)
    if rel.endswith("/技能") and zones.lang(vault) == "en":
        rel = rel[: -len("技能")] + "Skills"
    return rel
# 问句里的功能性双字，几乎每页都有，不参与召回
QUERY_STOP = {
    "什么", "怎么", "怎样", "能不", "不能", "是不", "不是", "哪个", "哪些", "哪里", "应该",
    "可以", "现在", "到底", "一下", "我的", "我们", "你的", "为什", "么要", "有没", "没有",
    "是什", "么样", "要不", "不要", "还是", "这个", "那个", "如何", "多少", "吗我",
    "关于", "帮我", "请问", "一首", "一个",
}
# 英文问句里的功能词：小库里多半一次都没出现，但它们不是「问的东西」。不当库外词数，只影响拒答
EN_FUNCTION = set("""
a an the and or but if then so of to in on at by for from with about into over under as is are was were be been
being am do does did done doing have has had having can could should would will shall may might must need needs
what which who whom whose when where why how many much long often far old there here this that these those it its
i me my we us our you your he him his she her they them their one ones any some all each every no not more most
less other else than too very just also only ever still again use used using get got make made way ways thing things
something anything everything nothing someone anyone everyone
please tell know want like up down out off before after during within without between through until since while
""".split())
# 含这些虚字的双字（`天的`、`帮我`、`与优`）出现得极频繁，"像词"指标会误判；只影响拒答，不影响排序
FUNCTION_CHARS = set("的了我你他她吗呢吧啊么什与和及在是有之于把被让给对从向到")
CJK_RE = re.compile(r"[㐀-鿿豈-﫿]+")
LATIN_RE = re.compile(r"[a-z0-9]+")  # 与 FTS5 unicode61 的切分一致


def cache_path(vault: Path) -> Path:
    base = Path(os.environ.get("LMEMORY_CACHE_DIR") or Path.home() / ".cache" / "lmemory")
    # Running workers from another release must never rebuild this version's index in place.
    digest = hashlib.sha1(f"{SCHEMA_VERSION}:{vault.resolve()}".encode("utf-8")).hexdigest()[:12]
    return base / f"recall-{digest}.sqlite"


def _pairs(run: str) -> tuple[str, ...]:
    return tuple(map(add, run, run[1:])) if len(run) > 1 else (run,)


_short_pairs = lru_cache(maxsize=8192)(_pairs)


def token_parts(text: str) -> tuple[list[str], list[str]]:
    return normalized_token_parts(unicodedata.normalize("NFKC", text or ""))


def normalized_token_parts(text: str) -> tuple[list[str], list[str]]:
    text = text.lower()
    out: list[str] = []
    for run in CJK_RE.findall(text):
        out.extend(_short_pairs(run) if len(run) <= 32 else _pairs(run))
    return out, [w for w in LATIN_RE.findall(text) if len(w) >= 2]


def tokens(text: str) -> list[str]:
    cjk, latin = token_parts(text)
    return cjk + latin


def split_frontmatter(text: str) -> tuple[dict[str, str], str]:
    # Windows 编辑器常存 CRLF：不规范化的话 frontmatter 整个读不出来，`status: superseded` 也就失效
    text = (text or "").replace("\r\n", "\n")
    if not text.startswith("---\n"):
        return {}, text
    end = text.find("\n---", 4)
    if end < 0:
        return {}, text
    meta: dict[str, str] = {}
    for line in text[4:end].splitlines():
        if ":" in line and not line.startswith((" ", "-", "\t")):
            key, _, value = line.partition(":")
            key, value = key.strip(), value.strip()
            if key == "project_root":
                # Imported absolute paths are unquoted and can end in a literal quote.
                if len(value) >= 2 and value[0] in "\"'" and value[0] == value[-1]:
                    value = value[1:-1]
                meta[key] = value
            else:
                meta[key] = value.strip('"').strip("'")
    return meta, text[end + 4 :].lstrip("-\n")


def unigrams(text: str) -> list[str]:
    text = unicodedata.normalize("NFKC", text or "").lower()
    return sorted(set("".join(CJK_RE.findall(text))))


def _clean(line: str) -> str:
    line = re.sub(r"^(>\s*(\[![^\]]+\]\s*)?|[-*+]\s+|\d+\.\s+)", "", line.strip())
    return re.sub(r"[*`_]|\[\[([^|\]]*\|)?|\]\]", "", line).strip()


def first_rule_line(body: str) -> str:
    plain = ""
    for raw in body.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", "|", "```", "<", "![", "%%")):
            continue
        cleaned = _clean(line)
        if len(cleaned) < 8 or STATUS_LINE_RE.match(cleaned):
            continue
        if "**" in line:
            # 准纠错/方法页的第一条加粗规则就是结论
            text = cleaned
            return text[: HOW_MAX - 1] + "…" if len(text) > HOW_MAX else text
        if not plain:
            plain = cleaned
    return plain[: HOW_MAX - 1] + "…" if len(plain) > HOW_MAX else plain


TRIGGER_GLOB = "下意识触发词*.psv"
CARD_GLOB = "下意识问答*.jsonl"  # answer_cards.py  # 人工/生成的触发词 + 夜间自学习的触发词


def alias_map(vault: Path | None = None) -> tuple[dict[str, list[str]], str]:
    """页面的召回触发词：人工锁别名（canonical_sources.psv）+ 90 系统文件/ 下的旁路 `下意识触发词.psv`（rel|词;词）。

    只用于召回排序，不参与锁定；锁定仍只认人工别名表。
    """
    from canonical_lookup import map_for

    sources = [map_for(vault)]
    system = zones.path(vault, "90 系统文件") if vault is not None else None
    if system is not None and system.is_dir():
        sources += sorted(system.rglob(TRIGGER_GLOB))
        sources += sorted(system.rglob(CARD_GLOB))
    out: dict[str, list[str]] = {}
    digest = hashlib.sha1()
    for path in sources:
        if not path.is_file():
            continue
        data = path.read_bytes()
        digest.update(data)
        for line in data.decode("utf-8", errors="replace").splitlines():
            if not line or line.startswith("#"):
                continue
            if line.startswith("{"):  # answer cards are read by card_triggers(), filtered by page hash
                continue
            parts = line.split("|")
            if len(parts) == 4:  # canonical map: id|aliases|source|anchor
                rel, words = parts[2], parts[1]
            elif len(parts) == 2:  # trigger sidecar: rel|words
                rel, words = parts
            else:
                continue
            out.setdefault(rel.strip(), []).extend(a.strip() for a in words.split(";") if a.strip())
    return out, digest.hexdigest()


TOPIC_PREFIX = "02 经验与方法/主题档案/"


def body_hash(raw_bytes: bytes) -> str:
    """问答卡绑定的哈希：只算正文。frontmatter 由机器和 agent 频繁改写（`nightly_at`、`status`、`verified_at`），
    改了它卡片说的事并没有变，不该让卡作废。"""
    _meta, body = split_frontmatter(raw_bytes.decode("utf-8", errors="replace"))
    return hashlib.sha1(body.encode("utf-8")).hexdigest()[:16]


def card_hashes(raw_bytes: bytes) -> frozenset[str]:
    """一张卡还算数的哈希：正文哈希（0.11.1 起写入的卡），或整页哈希（更早写入的卡，不必全部重写）。"""
    return frozenset({body_hash(raw_bytes), hashlib.sha1(raw_bytes).hexdigest()[:16]})


def card_triggers(vault: Path | None) -> dict[str, list[dict]]:
    """{rel: [card]} from 下意识问答*.jsonl; refresh() keeps only cards that match and are grounded in the page."""
    if vault is None or not zones.path(vault, "90 系统文件").is_dir():
        return {}
    return load_cards(vault)


def tier_of(rel: str, status: str) -> str:
    if status in DEAD_STATUS or status == "generated":
        return "dead"
    if rel.startswith(TOPIC_PREFIX):
        return "topic"
    if rel in RULE_FILES or rel.startswith(RULE_PREFIXES) or ("协作/" in rel and rel.startswith("90 系统文件/")):
        return "rule"
    if rel.startswith("05 时间日志/"):
        return "log"
    if rel.startswith("01 项目/") or rel.startswith("04 已完成与复盘/"):
        return "project"
    return "other"


def walk_md(vault: Path):
    """(absolute path, vault-relative posix path) as plain strings: no per-file pathlib work."""
    base = str(vault).rstrip("/")
    cut = len(base) + 1
    for root, dirs, files in os.walk(base, followlinks=True):
        dirs[:] = [d for d in dirs if d not in SKIP_PARTS and not d.startswith(".")]
        # 库内相对路径一律用 `/`：Windows 上 os.walk 给的是 `\`，分级、区名映射、卡片、别名表都按 `/` 比对
        reldir = root[cut:].replace(os.sep, "/")
        for name in files:
            if name.endswith(".md"):
                yield f"{root}/{name}", (f"{reldir}/{name}" if reldir else name)


def iter_markdown(vault: Path):
    for full, rel in walk_md(vault):
        yield Path(full), rel


def connect(db: Path) -> sqlite3.Connection:
    db.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(db, timeout=60)  # 另一个进程在重建索引时等它（五万页全量约 25 秒）
    con.execute("PRAGMA busy_timeout=15000")
    mode_row = con.execute("PRAGMA journal_mode").fetchone()
    if not mode_row or str(mode_row[0]).lower() != "wal":
        try:
            con.execute("PRAGMA journal_mode=WAL")
        except sqlite3.OperationalError as exc:
            if getattr(exc, "sqlite_errorcode", None) != sqlite3.SQLITE_BUSY and str(exc) != "database is locked":
                raise
    has_meta = con.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta'").fetchone()
    row = con.execute("SELECT v FROM meta WHERE k='schema'").fetchone() if has_meta else None
    if row and row[0] == SCHEMA_VERSION:
        return con
    con.execute("BEGIN IMMEDIATE")
    con.execute("CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT)")
    row = con.execute("SELECT v FROM meta WHERE k='schema'").fetchone()
    if row and row[0] == SCHEMA_VERSION:
        con.commit()
        return con
    schema = """
        DROP TABLE IF EXISTS vcol; DROP TABLE IF EXISTS vinst; DROP TABLE IF EXISTS vrow; DROP TABLE IF EXISTS docs; DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS fm;
        DROP TABLE IF EXISTS history_turns;
        DROP TABLE IF EXISTS memory_facts;
        CREATE VIRTUAL TABLE docs USING fts5(
            rel UNINDEXED, title, triggers, body, uni, tier UNINDEXED, status UNINDEXED, how UNINDEXED, name UNINDEXED,
            tokenize='unicode61');
        CREATE VIRTUAL TABLE vrow USING fts5vocab(docs, 'row');
        CREATE VIRTUAL TABLE vinst USING fts5vocab(docs, 'instance');
        CREATE VIRTUAL TABLE vcol USING fts5vocab(docs, 'col');
        CREATE TABLE files(rel TEXT PRIMARY KEY, mtime_ns INTEGER, size INTEGER, rid INTEGER);
        -- 每页 frontmatter 的原文（已脱敏、小写），只给字面检索预筛用：frontmatter 不进全文索引
        CREATE TABLE fm(rel TEXT PRIMARY KEY, text TEXT);
        CREATE TABLE history_turns(rid INTEGER, day TEXT, project TEXT, question TEXT);
        CREATE INDEX history_turn_question ON history_turns(question, day);
        CREATE INDEX history_turn_rid ON history_turns(rid);
        CREATE INDEX history_turn_project ON history_turns(project);
        CREATE TABLE IF NOT EXISTS memory_facts (
            fact_id INTEGER PRIMARY KEY,
            project_root TEXT NOT NULL DEFAULT '',
            entity TEXT NOT NULL,
            slot TEXT NOT NULL DEFAULT 'rule',
            value TEXT NOT NULL,
            old_value TEXT NOT NULL DEFAULT '',
            supersedes_id INTEGER,
            status TEXT NOT NULL DEFAULT 'active',
            confidence TEXT NOT NULL DEFAULT 'high',
            day TEXT NOT NULL DEFAULT '',
            hm TEXT NOT NULL DEFAULT '',
            rel TEXT NOT NULL,
            line_no INTEGER NOT NULL DEFAULT 1
        );
        CREATE INDEX IF NOT EXISTS idx_facts_proj_status ON memory_facts(project_root, status);
        CREATE INDEX IF NOT EXISTS idx_facts_entity_status ON memory_facts(entity, status);
        """
    schema += associate.DROP + associate.SCHEMA + evidence.DROP + evidence.SCHEMA + kb.ORIGIN_DROP + kb.ORIGIN_SCHEMA
    for statement in schema.split(";"):
        if statement.strip():
            con.execute(statement)
    con.execute("INSERT OR REPLACE INTO meta VALUES('schema', ?)", (SCHEMA_VERSION,))
    con.commit()
    if row:
        con.execute("VACUUM")  # 旧表可能含脱敏前的原文，新缓存没有旧页。
    return con


_FACT_SKIP_TYPES = {"correction-candidates", "automation-log", "experience-card", "skill", "lmemory-skill"}
_FACT_DIGEST_HEAD = re.compile(r"^##\s*(?:定了什么、改了什么|现在有效的、被取代的)")
_FACT_SKIP_SECTION = re.compile(
    r"(?:待确认|待核对|摘录|Excerpt|补录原对话|相关页面|历史|Changelog|References|Pending|会话索引)", re.I
)
_FACT_HEADING_SKIP = re.compile(
    r"^(?:定了什么、改了什么|现在有效的、被取代的|摘录|Excerpt|补录原对话|相关页面|目录|索引|总览)", re.I
)
_FACT_TIME_RE = re.compile(r"[（(]\s*(\d{1,2}):(\d{2})\s*[)）]\s*$")
_FACT_NONE_RE = re.compile(r"没有定下来的事|没有改主意的事|nothing decided|no decisions", re.I)
_FACT_META_LINE = re.compile(r"^(?:出处|来源|取代仍在生效|source|replaces the corrections)\s*[:：]", re.I)
_FACT_LINE_DEAD = ("> ⚠ 已改", "> ⚠ Replaced", "⚠ 已改", "⚠ Replaced")
_FACT_OLD_ONLY = re.compile(r"^(?:原来|was)\s*[:：]\s*(.+)$", re.I)
_FACT_NOW_ONLY = re.compile(r"^(?:现在|now)\s*[:：]\s*(.+)$", re.I)
_FACT_CHANGE_EXPLICIT = re.compile(
    r"^(?P<prefix>.*?)\s*(?:原来|以前|之前|起初|最初|\bwas\b|\bformerly\b|\bpreviously\b)\s*[:：]?\s*"
    r"(?P<old>.+?)\s*(?:→|\s+->\s+)\s*"
    r"(?:改成|改为|改用|改回|换成|换用|换回|统一(?:改为|改成|使用|用|为)?|变成|现在|\bnow\b|\bback to\b|\bto\b)?\s*[:：]?\s*"
    r"(?P<new>.+)$",
    re.I,
)
_FACT_CHANGE_ARROW = re.compile(
    r"^(?P<old>.+?)\s*(?:→|\s+->\s+)\s*"
    r"(?:改成|改为|改用|改回|换成|换用|换回|统一(?:改为|改成|使用|用|为)?|变成|现在|\bnow\b|\bto\b)?\s*[:：]?\s*"
    r"(?P<new>.+)$",
    re.I,
)
_FACT_GENERIC_LABEL = {"现在", "原来", "决定", "结论", "规则", "说明", "备注", "注意", "now", "was", "note", "rule", "decision"}
_FACT_SUBJ_SPLIT = re.compile(
    r"(?:原来|以前|之前|以后(?:都|一律)?|改用|改成|改为|固定(?:为|用)?|统一(?:使用|用|为)?|必须|禁止|不再|只从|默认|采用|使用|用|"
    r"\b(?:uses?|runs?|requires?|must|should|keeps?|stores?|logs?|rotates?|ships?|writes?|needs?|is|are)\b)",
    re.I,
)
_FACT_SLOTS = (
    ("version", re.compile(r"版本|\b(?:version|release|node\s+\d|python\s+\d)\b", re.I)),
    ("port", re.compile(r"端口|\bports?\b", re.I)),
    ("timeout", re.compile(r"超时|过期|\b(?:timeout|time\s+out|ttl|expir\w*)\b", re.I)),
    ("model", re.compile(r"模型|推理档位|\b(?:model|gpt-|claude-|gemini-|reasoning)\b", re.I)),
    ("database", re.compile(r"数据库|\b(?:database|postgres\w*|sqlite|mysql|redis|mongo\w*)\b", re.I)),
    ("schedule", re.compile(r"几点|每天|每周|定时|交接|周期|备份|\b(?:cron|schedule|handover|rotat\w*|backup\w*|nightly|weekly)\b", re.I)),
    ("path", re.compile(r"路径|目录|放在|存在哪里|\b(?:folder|path|where|live|lives|store|stored|repo)\b", re.I)),
    ("naming", re.compile(r"命名|名称|格式|分支名|\b(?:naming|branch|format|prefix)\b", re.I)),
)
_FACT_TITLE_STRIP = re.compile(r"^(?:\d{4}-\d{2}-\d{2}[｜|]|纠正[:：]\s*|Correction:\s*|纠错[｜|]|主题[｜|])", re.I)
_FACT_TITLE_TAIL = re.compile(r"(?:\s*[（(](?:old|旧|[0-9a-f]{8,}(?:-[0-9a-f-]+)?)[）)])+$", re.I)
_BACKTICK_ID = re.compile(r"`([^`\n]{2,48})`")


def _clean_entity(raw: str) -> str:
    text = re.sub(r"[*_`\"'「」『』“”]+", " ", raw or "")
    text = re.sub(r"\[\[([^|\]]*\|)?([^\]]+)\]\]", r"\2", text)
    text = _FACT_TITLE_STRIP.sub("", text.strip())
    text = _FACT_TITLE_TAIL.sub("", text).strip(" :：-—·,，。;；")
    text = re.sub(r"\s+", " ", text).strip()
    return text.lower()[:64]


def _extract_headings(body: str) -> list[str]:
    out: list[str] = []
    for raw in re.findall(r"(?m)^#{1,2}\s+(.+)$", body or ""):
        cleaned = _clean_entity(raw)
        if cleaned and len(cleaned) >= 2 and not _FACT_HEADING_SKIP.match(raw.strip()) and cleaned not in out:
            out.append(cleaned)
    return out


def _infer_slot(entity: str, value: str, old_value: str) -> str:
    blob = f"{entity} {value} {old_value}"
    for slot, rx in _FACT_SLOTS:
        if rx.search(blob):
            return slot
    return "rule"


def _fact_tokens(text: str) -> set[str]:
    out: set[str] = set()
    for t in tokens(text or ""):
        if len(t) <= 1 or t in QUERY_STOP or t in EN_FUNCTION:
            continue
        if is_cjk_bigram(t) and set(t) & FUNCTION_CHARS:
            continue
        out.add(t)
    return out


def _set_overlap(a: set[str], b: set[str]) -> float:
    if not a or not b:
        return 0.0
    return len(a & b) / min(len(a), len(b))


def _clean_cand_entity(cand: str) -> str:
    cand = re.sub(r"(?:\s*(?:未|不|没|非|的|将|已|仍|都|只|还|再))+$", "", cand or "").strip()
    return cand


def _extract_entity(prefix: str, value: str, old_value: str, fallback: str, h2: str) -> str:
    p = _clean_entity(prefix)
    if len(p) >= 2 and p not in _FACT_GENERIC_LABEL:
        return p
    # Explicit "Subject: value" / "主题：值"
    m = re.match(r"^([^:：\n]{2,28})[:：]\s+\S", value)
    if m:
        cand = _clean_entity(m.group(1))
        if len(cand) >= 2 and cand not in _FACT_GENERIC_LABEL:
            return cand
    # Common leading subject between old_value and value
    if old_value and value:
        lo, ln = _clean_entity(old_value), _clean_entity(value)
        n = 0
        for a, b in zip(lo, ln):
            if a != b:
                break
            n += 1
        shared = _clean_cand_entity(lo[:n].strip(" :：-—"))
        if len(shared) >= 2 and shared not in _FACT_GENERIC_LABEL:
            return shared[:48]
    # Subject phrase before first action verb in value (or old_value)
    for src in (value, old_value):
        if not src:
            continue
        m = _FACT_SUBJ_SPLIT.search(src)
        if m and 2 <= m.start() <= 32:
            cand = _clean_cand_entity(_clean_entity(src[:m.start()]))
            if len(cand) >= 2 and cand not in _FACT_GENERIC_LABEL:
                return cand
    # Leading ASCII identifier/subject from old_value when value omits the subject (e.g., "原来 Lmemory ... → 改成提炼到最后一轮")
    if old_value:
        lead = re.match(r"^\s*([A-Za-z][A-Za-z0-9_.-]{1,31})\b", old_value)
        if lead:
            cand = _clean_entity(lead.group(1))
            if (len(cand) >= 2 and cand not in _FACT_GENERIC_LABEL and cand not in EN_FUNCTION
                    and cand not in {"set", "keep", "put", "run", "try", "let", "via", "for", "from"}):
                return cand
    # Prominent backtick identifier
    for src in (value, old_value):
        ids = _BACKTICK_ID.findall(src or "")
        if ids:
            cand = _clean_entity(ids[0])
            if len(cand) >= 2:
                return cand
    for cand in (h2, fallback):
        c = _clean_entity(cand)
        if len(c) >= 2 and c not in _FACT_GENERIC_LABEL:
            return c
    return _clean_entity(value)[:48] or "rule"


def _dedup_page_facts(rows: list[dict], unify_hm: bool = False) -> list[dict]:
    """Merge duplicate or heavily overlapping facts within the same (day, hm, rel), preferring the change row
    that carries `old_value`."""
    if len(rows) <= 1:
        return rows
    kept: list[dict] = []
    for row in rows:
        merged = False
        r_val = _fact_tokens(row["value"])
        r_full = _fact_tokens(f"{row['entity']} {row['value']}")
        r_all = _fact_tokens(f"{row['entity']} {row['old_value']} {row['value']}")
        for idx, cur in enumerate(kept):
            if cur["project_root"] != row["project_root"] or cur["day"] != row["day"] or cur["rel"] != row["rel"]:
                continue
            if not unify_hm and cur["hm"] != row["hm"]:
                continue
            c_val = _fact_tokens(cur["value"])
            c_full = _fact_tokens(f"{cur['entity']} {cur['value']}")
            c_all = _fact_tokens(f"{cur['entity']} {cur['old_value']} {cur['value']}")
            same_ent = bool(cur["entity"] and cur["entity"] == row["entity"])
            ov_val = _set_overlap(r_val, c_val)
            ov_full = _set_overlap(r_full, c_full)
            cross_change = (bool(cur["old_value"]) != bool(row["old_value"])
                            and (_set_overlap(r_full, c_all) >= 0.5 or _set_overlap(c_full, r_all) >= 0.5))
            sub_match = (cur["value"].lower() in row["value"].lower() or row["value"].lower() in cur["value"].lower())
            if (same_ent and ov_val >= 0.5) or ov_full >= 0.5 or cross_change or (same_ent and sub_match):
                # Keep one active fact preserving old_value=A, value=B.
                if row["old_value"] and not cur["old_value"]:
                    winner = {**row, "status": "superseded" if (cur["status"] == "superseded" and row["status"] == "superseded") else "active"}
                elif cur["old_value"] and not row["old_value"]:
                    winner = {**cur, "status": "superseded" if (cur["status"] == "superseded" and row["status"] == "superseded") else "active"}
                else:
                    winner = row if len(row["value"]) > len(cur["value"]) else cur
                if not winner["hm"]:
                    winner["hm"] = cur["hm"] or row["hm"]
                kept[idx] = winner
                merged = True
                break
        if not merged:
            kept.append(row)
    return kept


def _extract_facts(rel: str, canon: str, text: str, meta: dict, body: str) -> list[dict]:
    """Deterministically extract structured facts from a non-secret Markdown page (0 LLM)."""
    ptype = (meta.get("type") or "").lower()
    pstatus = (meta.get("status") or "").lower()
    if ptype in _FACT_SKIP_TYPES or pstatus == "generated" or is_secret_page(canon, meta):
        return []
    name = Path(rel).name
    is_session = ptype == "session-excerpt"
    is_daily = ptype == "daily-log"
    is_correction = (ptype == "correction" or name.startswith(("纠错｜", "纠正｜"))
                     or "｜纠正｜" in name or "｜correction｜" in name)
    page_dead = pstatus in DEAD_STATUS
    proj_root = (meta.get("project_root") or "").strip()
    day = evidence.page_day(rel, meta)
    written_at = meta.get("written_at") or ""
    m_hm = re.search(r"T(\d{2}:\d{2})", written_at)
    default_hm = m_hm.group(1) if m_hm else ""
    title = (meta.get("title") or Path(rel).stem).strip()
    fallback_title = "" if (is_session or is_daily) else title
    confidence = "medium" if (is_session and pstatus == "imported") or pstatus == "provisional" else "high"
    offset = text[: max(0, len(text) - len(body))].count("\n") if text.endswith(body) else 0
    lines = body.splitlines()

    in_code = False
    in_digest = False
    skip_section = False
    h2 = ""
    pending_old = ""
    out: list[dict] = []

    for i, raw in enumerate(lines):
        stripped = raw.strip()
        if stripped.startswith("```"):
            in_code = not in_code
            continue
        if in_code or not stripped or stripped.startswith(("|", "<!--", "![", "%%")):
            continue
        if stripped.startswith("#"):
            if stripped.startswith("## "):
                in_digest = bool(_FACT_DIGEST_HEAD.match(stripped))
                skip_section = bool(_FACT_SKIP_SECTION.search(stripped))
                h2 = "" if (in_digest or skip_section or _FACT_HEADING_SKIP.match(stripped[3:].strip())) else stripped[3:].strip()
            continue
        if stripped.startswith(_FACT_LINE_DEAD):
            continue
        if is_session or is_daily:
            if not in_digest:
                continue
            if not re.match(r"^[-*+]\s+", stripped):
                continue
        elif skip_section:
            continue

        line_no = offset + i + 1
        line_dead = (i + 1 < len(lines) and lines[i + 1].lstrip().startswith(_FACT_LINE_DEAD))
        cleaned = _clean(stripped)
        if len(cleaned) < 4 or STATUS_LINE_RE.match(cleaned) or _FACT_NONE_RE.search(cleaned) or _FACT_META_LINE.match(cleaned):
            continue
        if not is_correction and not in_digest and re.search(r"[?？]\s*$", cleaned):
            continue

        hm = default_hm
        tm = _FACT_TIME_RE.search(cleaned)
        if tm:
            hm = f"{int(tm.group(1)):02d}:{tm.group(2)}"
            cleaned = cleaned[:tm.start()].strip()
        if not cleaned:
            continue

        if is_correction:
            mo = _FACT_OLD_ONLY.match(cleaned)
            if mo:
                pending_old = mo.group(1).strip()
                continue
            mn = _FACT_NOW_ONLY.match(cleaned)
            if mn:
                val = mn.group(1).strip()
                ent = _extract_entity("", val, pending_old, meta.get("topic_terms") or fallback_title, h2)
                out.append({
                    "project_root": proj_root, "entity": ent, "slot": _infer_slot(ent, val, pending_old),
                    "value": val, "old_value": pending_old, "status": "superseded" if (page_dead or line_dead) else "active",
                    "confidence": confidence, "day": day, "hm": hm, "rel": rel, "line_no": line_no,
                })
                continue

        mc = _FACT_CHANGE_EXPLICIT.match(cleaned) or _FACT_CHANGE_ARROW.match(cleaned)
        if mc:
            prefix = (mc.groupdict().get("prefix") or "").strip(" :：-—")
            old_part = mc.group("old").strip()
            new_part = mc.group("new").strip()
            full_old = f"{prefix} {old_part}".strip() if prefix and prefix.lower() not in old_part.lower() else old_part
            full_new = f"{prefix} {new_part}".strip() if prefix and prefix.lower() not in new_part.lower() else new_part
            ent = _extract_entity(prefix, full_new, full_old, meta.get("topic_terms") or fallback_title, h2)
            out.append({
                "project_root": proj_root, "entity": ent, "slot": _infer_slot(ent, full_new, full_old),
                "value": full_new, "old_value": full_old, "status": "superseded" if (page_dead or line_dead) else "active",
                "confidence": confidence, "day": day, "hm": hm, "rel": rel, "line_no": line_no,
            })
            continue

        ent = _extract_entity("", cleaned, "", meta.get("topic_terms") or fallback_title, h2)
        out.append({
            "project_root": proj_root, "entity": ent, "slot": _infer_slot(ent, cleaned, ""),
            "value": cleaned, "old_value": "", "status": "superseded" if (page_dead or line_dead) else "active",
            "confidence": confidence, "day": day, "hm": hm, "rel": rel, "line_no": line_no,
        })

    return _dedup_page_facts(out, unify_hm=is_correction)


_SCOPE_GROUPS = (
    ("prod", re.compile(r"生产(?:环境|库|数据库|服务)?|线上|\b(?:prod|production)\b", re.I)),
    ("staging", re.compile(r"预发|灰度|\bstaging\b", re.I)),
    ("test", re.compile(r"测试(?:环境|数据库|服务|库|api|端口)|\b(?:test|testing)\s+(?:env|environment|db|database|server|api|port)\b", re.I)),
    ("local", re.compile(r"本地|\b(?:local|dev|development)\b", re.I)),
)


def _scopes_in(text: str) -> set[str]:
    t = text or ""
    return {name for name, rx in _SCOPE_GROUPS if rx.search(t)}


def _scope_clash(a: str, b: str) -> bool:
    sa, sb = _scopes_in(a), _scopes_in(b)
    return bool((sa - sb) and (sb - sa))


def _old_value_overlap(old_value: str, prev: dict) -> float:
    if _scope_clash(old_value, f"{prev['entity']} {prev['value']}"):
        return 0.0
    ot = _fact_tokens(old_value)
    if not ot:
        return 0.0
    pt = _fact_tokens(f"{prev['entity']} {prev['value']}")
    if not pt:
        return 0.0
    shared = ot & pt
    if len(ot) == 1:
        return 1.0 if shared and (_fact_tokens(prev["entity"]) & ot or prev["slot"] == _infer_slot("", old_value, "")) else 0.0
    return len(shared) / min(len(ot), len(pt))


def _resolve_memory_facts(con: sqlite3.Connection, vault: Path) -> set[str]:
    """Remove KB pages from `memory_facts`, then causally supersede older active facts in deterministic order
    `(day, hm, status=='superseded', rel, line_no)`. Returns rels whose active status changed."""
    fact_rels = [r for (r,) in con.execute("SELECT DISTINCT rel FROM memory_facts")]
    if not fact_rels:
        return set()
    kb_rels = set(kb.classify(con, vault, fact_rels))
    if kb_rels:
        for i in range(0, len(kb_rels), 400):
            chunk = list(kb_rels)[i:i + 400]
            con.execute(f"DELETE FROM memory_facts WHERE rel IN ({','.join('?' * len(chunk))})", chunk)
    rows = con.execute(
        "SELECT f.fact_id, f.project_root, f.entity, f.slot, f.value, f.old_value, f.supersedes_id, "
        "f.status, f.day, f.hm, f.rel, f.line_no, COALESCE(d.status, ''), COALESCE(d.tier, '') "
        "FROM memory_facts f LEFT JOIN files fi ON fi.rel = f.rel LEFT JOIN docs d ON d.rowid = fi.rid"
    ).fetchall()
    if not rows:
        return set()
    sup_pairs: set[tuple[str, str]] = set()
    sup_out: set[str] = set()
    for a_rel, b_rel in con.execute(
        "SELECT e.rel, n.rel FROM edges e JOIN names n ON n.key = e.key WHERE e.kind = 'supersedes' AND e.rel <> n.rel"
    ):
        sup_pairs.add((a_rel, b_rel))
        sup_out.add(a_rel)
    fm_corr = {r for (r, txt) in con.execute("SELECT rel, text FROM fm WHERE instr(text, 'type: correction') > 0")}

    items = []
    for fid, proj, ent, slot, val, old_val, cur_sup, cur_st, day, hm, rel, lno, d_st, d_tier in rows:
        page_dead = d_tier == "dead" or (d_st or "").lower() in DEAD_STATUS
        name = Path(rel).name
        is_corr = rel in fm_corr or name.startswith(("纠错｜", "纠正｜")) or "｜纠正｜" in name or "｜correction｜" in name
        items.append({
            "fact_id": fid, "project_root": proj, "entity": ent, "slot": slot, "value": val, "old_value": old_val,
            "cur_sup": cur_sup, "cur_st": cur_st, "day": day, "hm": hm, "rel": rel, "line_no": lno,
            "page_dead": page_dead, "is_corr": is_corr,
            "new_st": "superseded" if page_dead else "active", "new_sup": None,
        })

    items.sort(key=lambda x: (
        x["day"] or "9999-99-99",
        x["hm"] or ("99:99" if (x["old_value"] or x["is_corr"] or x["rel"] in sup_out) else ""),
        x["page_dead"], x["rel"], x["line_no"],
    ))

    active: dict[int, dict] = {}
    by_slot: dict[tuple[str, str], set[int]] = {}
    by_tok: dict[str, set[int]] = {}
    dead_by_rel: dict[str, list[dict]] = {}

    def _add_active(it: dict) -> None:
        fid = it["fact_id"]
        active[fid] = it
        if it["entity"] and len(it["entity"]) >= 2:
            by_slot.setdefault((it["entity"], it["slot"]), set()).add(fid)
        for tok in _fact_tokens(f"{it['entity']} {it['value']}"):
            by_tok.setdefault(tok, set()).add(fid)

    def _drop_active(fid: int) -> None:
        it = active.pop(fid, None)
        if not it:
            return
        if it["entity"] and len(it["entity"]) >= 2:
            s = by_slot.get((it["entity"], it["slot"]))
            if s:
                s.discard(fid)
        for tok in _fact_tokens(f"{it['entity']} {it['value']}"):
            s = by_tok.get(tok)
            if s:
                s.discard(fid)

    for it in items:
        if it["page_dead"]:
            dead_by_rel.setdefault(it["rel"], []).append(it)
            continue
        is_change = bool(it["old_value"]) or it["is_corr"] or (it["rel"] in sup_out)
        if is_change:
            cands: set[int] = set()
            if it["entity"] and len(it["entity"]) >= 2:
                cands |= by_slot.get((it["entity"], it["slot"]), set())
            if it["old_value"]:
                for tok in _fact_tokens(it["old_value"]):
                    cands |= by_tok.get(tok, set())
            if it["rel"] in sup_out:
                for fid, prev in active.items():
                    if (it["rel"], prev["rel"]) in sup_pairs:
                        cands.add(fid)
            matched: list[dict] = []
            for fid in sorted(cands):
                prev = active.get(fid)
                if not prev:
                    continue
                if prev["project_root"] and it["project_root"] and prev["project_root"] != it["project_root"]:
                    continue
                if prev["rel"] == it["rel"]:
                    if prev["day"] == it["day"] and (not prev["hm"] or not it["hm"]):
                        if prev["line_no"] >= it["line_no"]:
                            continue
                    elif (prev["day"] or "9999-99-99", prev["hm"] or "99:99", prev["line_no"]) >= (
                        it["day"] or "9999-99-99", it["hm"] or "99:99", it["line_no"]
                    ):
                        continue
                prev_blob = f"{prev['entity']} {prev['value']}"
                it_blob = f"{it['entity']} {it['old_value']} {it['value']}"
                if it["old_value"] and _scope_clash(it["old_value"], prev_blob):
                    continue
                edge_hit = (it["rel"], prev["rel"]) in sup_pairs and (
                    prev["slot"] == it["slot"]
                    or _set_overlap(_fact_tokens(f"{it['entity']} {it['value']}"), _fact_tokens(prev_blob)) >= 0.3
                )
                if not edge_hit and (_scopes_in(prev_blob) - _scopes_in(it_blob)):
                    continue
                old_ov = _old_value_overlap(it["old_value"], prev) if it["old_value"] else 0.0
                same_slot = bool(
                    it["entity"] and len(it["entity"]) >= 2 and prev["entity"] == it["entity"] and prev["slot"] == it["slot"]
                    and (not it["old_value"] or old_ov >= 0.4)
                )
                old_hit = bool(it["old_value"]) and old_ov >= 0.5
                if same_slot or old_hit or edge_hit:
                    matched.append(prev)
            for prev in matched:
                prev["new_st"] = "superseded"
                it["new_sup"] = prev["fact_id"]
                _drop_active(prev["fact_id"])
            if it["new_sup"] is None and it["rel"] in sup_out:
                for a_rel, b_rel in sup_pairs:
                    if a_rel == it["rel"] and b_rel in dead_by_rel:
                        for prev in dead_by_rel[b_rel]:
                            if prev["slot"] == it["slot"] or prev["entity"] == it["entity"]:
                                it["new_sup"] = prev["fact_id"]
        _add_active(it)

    updates = []
    changed_rels: set[str] = set()
    for it in items:
        if it["new_st"] != it["cur_st"] or it["new_sup"] != it["cur_sup"]:
            updates.append((it["new_st"], it["new_sup"], it["fact_id"]))
            if it["new_st"] != it["cur_st"]:
                changed_rels.add(it["rel"])
    if updates:
        con.executemany("UPDATE memory_facts SET status=?, supersedes_id=? WHERE fact_id=?", updates)
    return changed_rels


def _only_rels(vault: Path, paths) -> list[str]:
    """Vault-relative posix paths of the Markdown files among `paths` (absolute) that a full walk would index."""
    base = os.path.abspath(str(vault))
    key = os.path.normcase(base) + os.sep
    out = []
    for full in paths:
        full = os.path.abspath(str(full))
        if not os.path.normcase(full).startswith(key) or not full.endswith(".md"):
            continue
        rel = full[len(base) + 1:].replace(os.sep, "/")
        if any(part in SKIP_PARTS or part.startswith(".") for part in rel.split("/")[:-1]):
            continue
        out.append(rel)
    return out


def refresh(vault: Path, con: sqlite3.Connection, only=None) -> dict[str, int]:
    """Bring the index up to the vault's files. `only` (absolute paths a writer just changed): re-check just those,
    with no walk over the vault; the next full refresh still catches anything else (a git pull)."""
    secret_how = "(secret page: path only, never quoted)" if zones.lang(vault) == "en" else "（机密页：只给路径，不引用原文）"
    seen: dict[str, tuple[int, int, str]] = {}
    rels = None if only is None else _only_rels(vault, only)
    base = str(vault).rstrip("/")
    for full, rel in (walk_md(vault) if rels is None else ((f"{base}/{r}", r) for r in rels)):
        try:
            st = os.stat(full)
        except OSError:
            continue
        seen[rel] = (st.st_mtime_ns, st.st_size, full)

    def indexed() -> tuple[dict, str]:
        if rels is None:
            rows = {rel: (m, s, rid) for rel, m, s, rid in con.execute("SELECT rel, mtime_ns, size, rid FROM files")}
        else:
            marks = ",".join("?" * len(rels))
            rows = {rel: (m, s, rid) for rel, m, s, rid in
                    con.execute(f"SELECT rel, mtime_ns, size, rid FROM files WHERE rel IN ({marks})", rels)} if rels else {}
        return rows, (con.execute("SELECT v FROM meta WHERE k='map_sha'").fetchone() or [""])[0]

    known, old_sha = indexed()
    aliases, map_sha = alias_map(vault)
    if rels is not None and map_sha != old_sha:
        return refresh(vault, con)  # 别名变了要全部重建：交给整库的那条路
    if rels is not None and known.keys() == seen.keys() and all(known[r][:2] == seen[r][:2] for r in seen):
        return {"added": 0, "changed": 0, "removed": 0, "docs": -1}
    if rels is None and map_sha == old_sha and known.keys() == seen.keys() and all(known[r][:2] == seen[r][:2] for r in seen):
        if associate.cocite_changed(con, vault):  # 只有"一起被引用"的记录变了：只重读它
            con.execute("BEGIN IMMEDIATE")
            associate.load_cocite(con, vault)
            con.commit()
        return {"added": 0, "changed": 0, "removed": 0, "docs": len(seen)}  # 没变：不加锁、不写
    # 有变化：先拿写锁再重读一遍。几个进程（服务的常驻查询进程、同时跑的几次查询）同时发现同一批改动时，
    # 后拿到锁的看到的是前一个已经写好的索引，不会把同一页再索引一遍、留下两条
    con.execute("BEGIN IMMEDIATE")
    known, old_sha = indexed()
    cards = card_triggers(vault)
    if map_sha != old_sha:
        # 别名或触发词变了：全部重建（一次约 1–2 秒），避免被删掉的触发词残留
        known = {rel: (-1, s, rid) for rel, (_m, s, rid) in known.items()}
        con.execute("INSERT OR REPLACE INTO meta VALUES('map_sha', ?)", (map_sha,))
    changed = added = removed = 0
    vault_lang = zones.lang(vault)

    # Identical paragraphs can occur on multiple pages. Reuse only within this refresh.
    @lru_cache(maxsize=4096)
    def paragraph(chunk: str) -> tuple[str, str]:
        normalized = unicodedata.normalize("NFKC", chunk)
        cjk, latin = normalized_token_parts(normalized)
        words = " ".join(dict.fromkeys(cjk + latin))
        return words, evidence.normalized_type_tags(normalized) if words else ""

    for rel, (_m, _s, rid) in known.items():
        if rel not in seen:
            con.execute("DELETE FROM docs WHERE rowid=?", (rid,))
            con.execute("DELETE FROM files WHERE rel=?", (rel,))
            con.execute("DELETE FROM fm WHERE rel=?", (rel,))
            con.execute("DELETE FROM history_turns WHERE rid=?", (rid,))
            con.execute("DELETE FROM memory_facts WHERE rel=?", (rel,))
            associate.forget(con, rel, rid)
            evidence.forget(con, rid)
            con.execute("DELETE FROM origin WHERE rel=?", (rel,))
            removed += 1
    cards_dir = zones.real(vault, EXPERIENCE_DIR) + "/"
    skills_dir = skills_rel(vault) + "/"
    for rel, (mtime, size, path) in seen.items():
        old = known.get(rel)
        if old and old[0] == mtime and old[1] == size:
            continue
        path = Path(path)
        try:
            raw_bytes = path.read_bytes()
        except OSError:
            continue
        # 索引、how、问答卡核对用的都是脱敏后的文字：密钥值不进缓存，也不会从这里被打印或外发
        text = redact(raw_bytes.decode("utf-8", errors="replace")).replace("\r\n", "\n")
        meta, body = split_frontmatter(text)
        title = meta.get("title") or path.stem
        status = (meta.get("status") or "").lower()
        # 卡片问题只在卡片还对得上这一页当前内容、且核对得过时才算触发词：页面一改旧卡不再影响排序，
        # 答案对不上原文或问题跟这页无关的卡也不能把这页顶上来
        mine = cards.get(rel, [])
        if mine:
            page_hash = card_hashes(raw_bytes)
            mine = [c for c in mine if c.get("sha") in page_hash]
        terms = set(tokens(text)) if mine else set()
        live_cards = [c["q"] for c in mine if grounded(c, text, terms)]
        canon = zones.canon(vault, rel)
        tier = tier_of(canon, status)
        secret = is_secret_page(canon, meta)
        page_facts = [] if (secret or rel.startswith((cards_dir, skills_dir))) else _extract_facts(rel, canon, text, meta, body)
        dyn_triggers: list[str] = []
        if not secret and tier != "dead":
            # Dynamic entity triggers: title, H1/H2 headings, and (for non-log notes) active extracted fact entities.
            dyn_triggers.append(title)
            dyn_triggers.extend(_extract_headings(body))
            if tier != "log":
                dyn_triggers.extend(dict.fromkeys(f["entity"] for f in page_facts if f["status"] == "active" and f["entity"]))
        trig = ("" if tier == "dead" else " ".join(
            [meta.get("triggers") or meta.get("aliases") or ""]
            + aliases.get(rel, [])
            + live_cards
            + dyn_triggers
        ))
        how = secret_how if secret else (meta.get("how") or first_rule_line(body))
        dirs = " ".join(rel.split("/")[:-1])
        dir_cjk, dir_latin = token_parts(dirs)
        body_cjk, body_latin = token_parts(body)
        if old:
            con.execute("DELETE FROM docs WHERE rowid=?", (old[2],))
            con.execute("DELETE FROM history_turns WHERE rid=?", (old[2],))
            con.execute("DELETE FROM memory_facts WHERE rel=?", (rel,))
            associate.forget(con, rel, old[2])
            evidence.forget(con, old[2])
            changed += 1
        else:
            added += 1
        cur = con.execute(
            "INSERT INTO docs(rel, title, triggers, body, uni, tier, status, how, name) VALUES(?,?,?,?,?,?,?,?,?)",
            (
                rel,
                "" if tier == "dead" else " ".join(tokens(title + " " + path.stem + " " + meta.get("topic_terms", ""))),
                " ".join(tokens(trig)) if trig else "",
                " ".join(dir_cjk + body_cjk + dir_latin + body_latin),
                " ".join(unigrams(title + " " + trig + " " + body)),
                tier,
                status,
                how,
                "" if tier == "dead" else compact(title + "|" + path.stem + "|" + meta.get("topic_terms", "")),
            ),
        )
        rid = cur.lastrowid
        if rid is None:
            raise sqlite3.DatabaseError("FTS insert did not return a row ID")
        con.execute("INSERT OR REPLACE INTO files VALUES(?,?,?,?)", (rel, mtime, size, rid))
        if page_facts:
            con.executemany(
                "INSERT INTO memory_facts(project_root, entity, slot, value, old_value, supersedes_id, status, "
                "confidence, day, hm, rel, line_no) VALUES(?,?,?,?,?,NULL,?,?,?,?,?,?)",
                [(f["project_root"], f["entity"], f["slot"], f["value"], f["old_value"], f["status"],
                  f["confidence"], f["day"], f["hm"], f["rel"], f["line_no"]) for f in page_facts],
            )
        if not secret and tier != "dead":
            if is_dated_excerpt(meta):
                dates = (rid, meta["date"], meta.get("project", ""))
                keys = dict.fromkeys(key for key, *_ in answered_turns(meta, text))
                con.executemany("INSERT INTO history_turns VALUES(?,?,?,?)", (dates + (key,) for key in keys or ("",)))
        associate.index_page(con, sys.modules[__name__], rel, rid, text.replace("\r\n", "\n"), meta, body,
                             body_cjk + body_latin)
        evidence.index_page(con, tokens, paragraph, rid, rel, text.replace("\r\n", "\n"), meta, body,
                            title + " " + path.stem + " " + meta.get("topic_terms", "") + " " + trig)
        kb.index_origin(con, rel, canon, text.replace("\r\n", "\n"), vault_lang, False)
        head = text.replace("\r\n", "\n")
        end = head.find("\n---", 4) if head.startswith("---\n") else -1
        con.execute("INSERT OR REPLACE INTO fm VALUES(?,?)", (rel, head[:end + 4].lower() if end >= 0 else ""))
    if changed or added or removed:
        _resolve_memory_facts(con, vault)
        con.execute("INSERT OR REPLACE INTO meta VALUES('built_at', ?)", (time.strftime("%Y-%m-%dT%H:%M:%S"),))
    if rels is None:
        associate.load_cocite(con, vault)
    con.commit()
    return {"added": added, "changed": changed, "removed": removed, "docs": len(seen) if rels is None else -1}


TIER_BOOST = {"rule": 1.6, "topic": 1.4, "project": 1.0, "other": 0.9, "log": 0.8, "dead": 0.25}
# 主题档案只在问题点到这个主题时才相关；没点名就大幅降权，免得大页靠泛词抢第一
TOPIC_UNNAMED = 0.35
TOPIC_NAMED = 1.25
TITLE_HIT = 2.0
CARD_MIN = 0.5  # 问答卡至少覆盖问题一半的实词分量才输出
ANSWER_SUPPORT_MIN = 0.3  # 答案用词至少这么多在原页出现
ALIEN_MIN = 2  # 库里从没出现过的汉字达到这么多、且只对上一个实词：判为库外
# 整句问题只对上一个实词也作答时（分数够、又没有库外证据），首条页可能是对的，也可能只是借了一个词。
# 开发集上这种情况对错各半，分数分不开，所以不改答不答，只把话说清楚
PARTIAL_NOTE = ("recall_note: only one word of the question matched these pages; they may be about something else. "
                "Say what they say and that the vault may not cover the question; do not give it as the answer.")


UNSEEN_MAX = 6
# 口语里的虚词：不是「问的东西」，不拿来说「这一页没提到」
UNSEEN_SKIP = set("going wanted wants think thinking today tomorrow yesterday now maybe really actually".split())
UNSEEN_NOTE = {
    "en": ("recall_note: the top page does not mention {words}. Unless that page states the answer outright, "
           "treat the question as not covered by the memory."),
    "zh": "recall_note: 排在第一的这一页没有提到{words}。除非页面明确写了答案，否则按库里没有处理。",
}


def unseen_words(vault: Path, res: dict, query: str) -> list[str]:
    """Content words of the question that the top page never uses, when the confidence is not `high`. Only a hint
    for the receipt: it changes no ranking, no confidence and no refusal. Latin words of 3+ letters (not function
    words) count as seen when the page has the word, its plural / singular, or a word that starts the same way
    (`move` ~ `moved`); Chinese words are the two-character words the lookup itself kept (`query_tokens`)."""
    if res.get("confidence") in (None, "none", "high") or not res.get("hits"):
        return []
    try:
        body = (vault / res["hits"][0]["rel"]).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    cjk, latin = token_parts(body)
    page_latin = set(latin)
    page = set(cjk) | page_latin
    kept = set(res.get("query_tokens") or [])
    content, generic = lexicon()
    known_zh = content | generic
    out: list[str] = []
    for t in tokens(query):
        if t in out:
            continue
        if is_cjk_bigram(t):
            if t in kept and t not in page and not (set(t) & FUNCTION_CHARS) and (not known_zh or t in known_zh):
                out.append(t)
            continue
        if len(t) < 3 or t in EN_FUNCTION or t in UNSEEN_SKIP or t.isdigit():
            continue
        stem = t[: max(4, len(t) - 2)]
        if t in page or any(f in page for f in latin_forms(t)) or any(w.startswith(stem) for w in page_latin):
            continue
        out.append(t)
    return out[:UNSEEN_MAX]


def _note_lang(vault: Path, query: str) -> str:
    """The vault's own language when its zones file says (`@lang|en` / `@lang|zh`); otherwise the question's: Chinese
    characters in it mean `zh`, else `en`."""
    try:
        declared = "@lang|" in zones._file(vault).read_text(encoding="utf-8", errors="replace")
    except OSError:
        declared = False
    if declared:
        return zones.lang(vault)
    return "zh" if CJK_RE.search(query or "") else "en"


def unseen_note(vault: Path, res: dict, query: str) -> str:
    """The receipt line for `unseen_words`, in the vault's language; empty when there is nothing to say."""
    words = unseen_words(vault, res, query)
    if not words:
        return ""
    lang = _note_lang(vault, query)
    joined = "".join(f"「{w}」" for w in words) if lang == "zh" else ", ".join(f"`{w}`" for w in words)
    return UNSEEN_NOTE[lang].format(words=joined)


_REFRESHED: dict[str, float] = {}


def refresh_due(vault: Path) -> bool:
    """Whether this lookup should re-check the vault's files first. Always, unless `LMEMORY_REFRESH_EVERY` (seconds)
    is set, as a long-running server's workers set it: then at most once in that window per process, so a lookup on a
    50,000-page vault does not stat every file each time. A page changed inside the window shows up when it ends."""
    try:
        every = float(os.environ.get("LMEMORY_REFRESH_EVERY") or 0)
    except ValueError:
        every = 0.0
    if every <= 0:
        return True
    import time

    last = _REFRESHED.get(str(vault))
    return last is None or time.monotonic() - last >= every


def mark_refreshed(vault: Path) -> None:
    import time

    _REFRESHED[str(vault)] = time.monotonic()


def forget_refresh() -> None:
    """The next lookup re-checks every vault (a write just happened)."""
    _REFRESHED.clear()


_TOUCHED: set[str] = set()


def note_touched(paths) -> None:
    """A writer changed exactly these files (absolute paths): the next lookup re-reads them, without walking the vault."""
    _TOUCHED.update(str(p) for p in paths)


PAGES = 5         # 一次查询交给 agent 的页数：前 3 页是直接命中，后 2 页留给联想（没有就给后面的直接命中）
DIRECT_FIRST = 3
AGG_PAGES = 8     # 加总题、列举题（evidence.aggregate）交这么多页（第 39 套开发部分定）


def recall(vault: Path, query: str, scope: str = "", limit: int = PAGES, refresh_first: bool = True,
           gate: bool = True, assoc: bool = True, conflict: bool | None = None) -> dict:
    """Ranked pages for `query`, at most `limit` of them. `hits` are the direct hits (the question's own words); the
    first `DIRECT_FIRST` places are always theirs. The places after those go to associated pages (`assoc`, each with
    the edges it came along), and to further direct hits when there are not enough; with fewer direct hits than
    `DIRECT_FIRST`, associated pages may fill those places too. A refusal stays a refusal. `assoc=False` gives the
    direct ranking alone (the nightly tools use it). `conflict` (on unless `LMEMORY_CONFLICT=0`): when two of the top
    pages say the same thing at different dates and the newer one says it was changed, the newer one goes first."""
    con = connect(cache_path(vault))
    try:
        return _recall(con, vault, query, scope, limit, refresh_first, gate, assoc,
                       associate.conflict_enabled() if conflict is None else conflict)
    finally:
        con.close()  # 常驻的查询进程里不关就攒着：连接挂在引用环上，要等垃圾回收才放，每个约 2.7 MB


def _recall(con: sqlite3.Connection, vault: Path, query: str, scope: str, limit: int, refresh_first: bool,
            gate: bool, assoc: bool = False, conflict: bool = True) -> dict:
    stats = {}
    if refresh_first and refresh_due(vault):
        stats = refresh(vault, con)
        mark_refreshed(vault)
        _TOUCHED.clear()
    elif refresh_first and _TOUCHED:
        only = sorted(_TOUCHED)
        _TOUCHED.clear()
        stats = refresh(vault, con, only=only)
    history_miss = False
    if gate and limit > 0 and (match := historical_recall(con, vault, query, scope, limit)):
        if match.get("hits"):
            return {**match, "stats": stats}
        history_miss = True
    raw: list[str] = []
    for t in tokens(query):
        if len(t) == 1 and CJK_RE.fullmatch(t):
            continue  # 单个汉字（`的`）不是词
        if t not in QUERY_STOP and t not in raw:
            raw.append(t)
    # 英文功能词（what / is / the / do）不参与排序和拒答判断：小库里它们只会把「Error messages」这种
    # 恰好写了 what 和 do 的页顶上来。全是功能词的问句照旧用原词
    raw = [t for t in raw if t not in EN_FUNCTION] or raw
    if not raw:
        empty = {"hits": [], "stats": stats, "query_tokens": [], "confidence": "none", "margin": 0.0}
        if history_miss:
            empty["history_matches"] = 0
        return empty
    compound_cands: list[str] = []
    for t in raw:
        if not is_cjk_bigram(t) and len(t) >= 8 and t.isalpha():
            for i in range(4, len(t) - 3):
                compound_cands.extend((t[:i], t[i:]))
    df = term_df(con, raw + [c for t in raw if is_cjk_bigram(t) for c in t]
                 + [f for t in raw + compound_cands if not is_cjk_bigram(t) for f in (t, *latin_forms(t))])
    single = is_single_concept(query)
    if gate and not single:
        # Split closed compounds (e.g. timezone -> time + zone) only when both >=4-char halves exist in the vault.
        expanded: list[str] = []
        for t in raw:
            split_pair = None
            if not is_cjk_bigram(t) and len(t) >= 8 and t.isalpha() and not _known_latin(t, df):
                for i in range(4, len(t) - 3):
                    a, b = t[:i], t[i:]
                    if a not in EN_FUNCTION and b not in EN_FUNCTION and _known_latin(a, df) and _known_latin(b, df):
                        split_pair = (a, b)
                        break
            for piece in (split_pair if split_pair else (t,)):
                if piece not in expanded:
                    expanded.append(piece)
        raw = expanded
    present = [t for t in raw if df.get(t, 0) > 0]
    has_cjk = any(is_cjk_bigram(t) for t in raw)
    if gate and not single:
        # Recover indexed morphological forms (plural/singular, -ing/-ed/-er/-tion/-ly) for absent Latin terms.
        for term in raw:
            if df.get(term) or is_cjk_bigram(term) or len(term) < 4 or not term.isalpha():
                continue
            for form in latin_forms(term):
                if df.get(form) and form not in present:
                    present.append(form)
    bigrams = [t for t in present if is_cjk_bigram(t)]
    named = phrase_terms(con, bigrams)
    titled = phrase_terms(con, bigrams, ("title",))
    qtok = [t for t in present if not is_cjk_bigram(t) or t in named or wordness(t, df) >= WORDNESS_MIN] or present
    if not qtok:
        empty = {"hits": [], "stats": stats, "query_tokens": [], "confidence": "none", "margin": 0.0}
        if history_miss:
            empty["history_matches"] = 0
        return empty
    match = "{title triggers body} : (" + " OR ".join('"' + t.replace('"', "") + '"' for t in qtok) + ")"
    scope = scope.strip("/")
    identifiers = set(LITERAL_IDENTIFIER.findall(query)) if gate else set()
    ev_setting = evidence.enabled(vault, default=None)
    ev_on = ev_setting is True
    try:
        window = evidence.time_window(query, evidence.today()) if gate or ev_on else None
    except (ValueError, OverflowError):
        window = None
    current_lookup = gate and not (window or PAST_LOOKUP.search(query) or associate.requested_day(query))
    qset = set(raw) | set(present)
    qname = compact(query)
    cards_dir = zones.real(vault, EXPERIENCE_DIR) + "/"
    skills_dir = skills_rel(vault) + "/"
    own_cards = bool(scope) and (scope + "/").startswith((cards_dir, skills_dir))
    dead_sql = ",".join(f"'{s}'" for s in sorted(DEAD_STATUS))

    def _fetch_hits(exclude_dead: bool = False, dead_only: bool = False, cap_rows: int = 80) -> list[dict]:
        extra = ""
        if dead_only:
            extra = f" AND (tier = 'dead' OR status IN ({dead_sql}))"
        elif exclude_dead:
            extra = f" AND tier <> 'dead' AND status NOT IN ({dead_sql})"
        rows = con.execute(
            "SELECT rowid, rel, tier, status, how, title, name, bm25(docs, 0, 4.0, 4.0, 1.0, 0, 0, 0, 0, 0) AS s "
            f"FROM docs WHERE docs MATCH ? AND (? = '' OR rel = ? OR instr(rel, ?) = 1){extra} ORDER BY s LIMIT ?",
            (match, scope, scope, scope + "/", -1 if identifiers else cap_rows),
        )
        got: list[dict] = []
        for rid, rel, tier, status, how, title, name, s in rows:
            if not own_cards and rel.startswith((cards_dir, skills_dir)):
                continue  # 经验卡只走建议通路（experience.py），不当事实出现在召回里
            if identifiers:
                # A setting such as LMEMORY_STATE_DIR is a name, even though FTS indexes its pieces.
                try:
                    text = (vault / rel).read_text(encoding="utf-8", errors="replace")
                except OSError:
                    continue
                if not identifiers.issubset(LITERAL_IDENTIFIER.findall(text)):
                    continue
            boost = TIER_BOOST.get(tier, 1.0)
            if tier == "topic":
                # 点名的主题档案是这个主题的总入口，排在同名的零散规则页前面；没点名就大幅降权
                boost *= TOPIC_NAMED if set(title.split()) & qset else TOPIC_UNNAMED
            if qname and len(qname) >= 2 and qname in (name or ""):
                boost *= TITLE_HIT  # 问的就是这页的名字（`DSH`、`SyGJ`、`封账`）
            got.append({"rid": rid, "rel": rel, "tier": tier, "status": status, "how": how,
                        "score": round(-s * boost, 3)})
            if len(got) == cap_rows:
                break
        if len(got) > 1 and not dead_only:
            concept_forms = {
                t: ([t] if is_cjk_bigram(t) else [t, *latin_forms(t)])
                for t in raw
                if not t.isdigit() and t not in EN_FUNCTION
                and (not is_cjk_bigram(t) or (not set(t) & FUNCTION_CHARS and (soft_weight(t, df) >= STRONG_W or t in named)))
            }
            all_forms = sorted({f for fs in concept_forms.values() for f in fs})
            if len(concept_forms) >= 2 and all_forms:
                rids = [h["rid"] for h in got]
                row_terms: dict[int, set[str]] = {}
                for h_rid, term in con.execute(
                    f"SELECT doc, term FROM vinst WHERE doc IN ({','.join('?' * len(rids))}) "
                    f"AND term IN ({','.join('?' * len(all_forms))}) AND col IN ('title','triggers','body')",
                    rids + all_forms,
                ):
                    row_terms.setdefault(h_rid, set()).add(term)
                for h in got:
                    present_terms = row_terms.get(h["rid"], set())
                    matched_c = sum(1 for fs in concept_forms.values() if any(f in present_terms for f in fs))
                    if matched_c >= 2:
                        h["score"] = round(h["score"] * (1.0 + 0.10 * min(3, matched_c - 1)), 3)
        got.sort(key=lambda h: -h["score"])
        return got

    # Primary query excludes DEAD_STATUS upfront so stale pages cannot crowd out live hits.
    hits = _fetch_hits(exclude_dead=current_lookup, cap_rows=80)
    # 知识库（kb.py）：参考资料单独排、单独过门槛，不算「你定过什么」的证据，也不影响记忆这一块的置信度。
    # 没有知识库的页时，下面和以前一模一样
    lib_map = kb.classify(con, vault, [h["rel"] for h in hits]) if hits else {}
    lib = [h for h in hits if h["rel"] in lib_map]
    if lib:
        hits = [h for h in hits if h["rel"] not in lib_map]
    expired: list[dict] = []
    if current_lookup and not hits:
        expired = _fetch_hits(dead_only=True, cap_rows=10)
    study = None
    if hits:
        n_all = con.execute("SELECT count(*) FROM docs WHERE tier <> 'dead'").fetchone()[0] or con.execute("SELECT count(*) FROM files").fetchone()[0] or 1
        plan = evidence.question_plan(con, sys.modules[__name__], query, n_all, qtok)
        # 重排和拒答关着时，段落证据只给交出去的那几页（回执里标段落行号用），不必看满 20 页
        n_ev = EVIDENCE_PAGES if ev_on or os.environ.get("LMEMORY_EVIDENCE_STUDY") else max(limit, AGG_PAGES)
        if plan:
            evs = evidence.page_evidence(con, plan, [h["rid"] for h in hits[:n_ev]])
            for h in hits[:n_ev]:
                h["ev"] = evs.get(h["rid"])
        if os.environ.get("LMEMORY_EVIDENCE_STUDY"):
            study = {"plan": {k: plan[k] for k in ("type", "names", "first", "nums")} if plan else None,
                     "cands": [{"rel": h["rel"], "score": h["score"], "tier": h["tier"], "ev": h.get("ev")}
                               for h in hits[:EVIDENCE_PAGES]]}
    args = (con, vault, query, limit, stats, qtok, raw, df, present, named, titled, single, gate, scope, own_cards,
            cards_dir, skills_dir)
    # 资料页不算证据，但也不能因为把它们拿走，记忆的首条就显得领先更多：差距照旧和排在旁边的资料页比；
    # 前三名全是资料页时，沿用 2.0 对剪藏的封顶（最多 low，问题里还有整库没有的词就是库里没有）
    rival = lib[0]["score"] if lib else None
    crowded = bool(lib) and len(lib) >= min(DIRECT_FIRST, len(lib) + len(hits)) and all(
        h["rel"] in lib_map for h in sorted(lib + hits, key=lambda h: -h["score"])[:DIRECT_FIRST])
    has_evidence = any(h.get("ev") for h in hits[:EVIDENCE_PAGES])
    order = None
    if has_evidence:
        if ev_on:
            order = evidence.rerank(hits, EVIDENCE_PAGES, window)
        elif current_lookup and has_cjk and ev_setting is not False:
            order = evidence.rerank(hits, DIRECT_FIRST)
    cap = None
    if limit == PAGES and has_evidence and evidence.aggregate(query):
        args = args[:3] + (AGG_PAGES,) + args[4:]  # 加总题、列举题：答案散在好几页里，多交几页直接命中
        cap = PAGES - DIRECT_FIRST  # 联想的位置照旧两个，多出来的都给直接命中
    out = _decide(*args, hits, assoc, conflict, rival=rival, crowded=crowded, order=order, assoc_cap=cap,
                  ev_gate=ev_on)
    if current_lookup and out["confidence"] == "none" and not expired:
        expired = _fetch_hits(dead_only=True, cap_rows=10)
    if expired and out["confidence"] == "none":
        out["expired"] = [h["rel"] for h in expired]
    if current_lookup and out["confidence"] != "none" and not out.get("assoc"):
        # Keep superseded history for context only, in slots no live citation needs.
        free = limit - len(page_list(out, limit))
        if free > 0:
            dead_ctx = expired or _fetch_hits(dead_only=True, cap_rows=free)
            for h in dead_ctx[:free]:
                h.pop("rid", None)
                out["hits"].append(h)
    if lib:
        ref = _decide(*args[:3], KB_PAGES, *args[4:], lib, False, False, library=True)
        if ref["hits"] and ref["confidence"] != "none":
            out["kb"] = [kb_entry(vault, h, lib_map[h["rel"]], con) for h in ref["hits"]]
            out["kb_confidence"] = ref["confidence"]
    if identifiers and not hits:
        out["missing_identifiers"] = sorted(identifiers)
    if history_miss:
        out["history_matches"] = 0
    if study is not None:
        out["study"] = study
    return out


KB_PAGES = 3  # 知识库那一块最多列几页
EVIDENCE_PAGES = 20  # 排在前面的这么多页看段落证据


def kb_entry(vault: Path, h: dict, why: str, con: sqlite3.Connection | None = None) -> dict:
    """One knowledge-base hit for the receipt: path, why it is reference material, score, its title and source; for a
    page recognised automatically (`auto`) also the signals behind it (`signals`, e.g. `source,long,other-language`)."""
    title, source = Path(h["rel"]).stem, ""
    try:
        meta, _body = split_frontmatter((vault / h["rel"]).read_text(encoding="utf-8", errors="replace")[:8000])
    except OSError:
        meta = {}
    title = meta.get("title") or title
    for key in ("source", "url", "source_url", "link", "original", "source_file", "来源", "原文"):
        if meta.get(key):
            source = redact(meta[key])
            break
    entry = {"rel": h["rel"], "kb": why, "tier": h["tier"], "status": h["status"], "score": h["score"],
             "title": redact(title), "source": source}
    if why == "auto" and con is not None:
        row = con.execute("SELECT why FROM origin WHERE rel=?", (h["rel"],)).fetchone()
        entry["signals"] = row[0] if row else ""
    return entry


def _decide(con: sqlite3.Connection, vault: Path, query: str, limit: int, stats: dict, qtok: list[str], raw: list[str],
            df: dict[str, int], present: list[str], named: set[str], titled: set[str], single: bool, gate: bool,
            scope: str, own_cards: bool, cards_dir: str, skills_dir: str, hits: list[dict], assoc: bool,
            conflict: bool, library: bool = False, rival: float | None = None, crowded: bool = False,
            order: list[dict] | None = None, assoc_cap: int | None = None, ev_gate: bool = False) -> dict:
    """The gate, the confidence and the pages for one ranked list: your memory's (`library=False`), or the knowledge
    base's (`library=True`: no answer cards, no associated pages, no conflict tie-break, no asked-before check)."""
    qset = set(raw) | set(qtok)
    # 自己以前问过、那次没有记下答案的会话摘录：对上的只是你自己的提问，不是知识，不当证据（真实库里发现）
    asked = []
    for h in ([] if library else hits[:ASKED_CHECK]):
        if h["status"] == "imported" and asked_only(vault, h["rel"], qset):
            asked.append(h["rel"])
    asked_lead = bool(hits and hits[0]["rel"] in asked)
    asked_meta = {"asked": asked, "asked_lead": asked_lead} if asked else {}
    if asked:
        hits = [h for h in hits if h["rel"] not in asked]
    ranked = hits
    hits = hits[:limit]
    if not hits:
        return {"hits": [], "stats": stats, "query_tokens": qtok, "confidence": "none", "margin": 0.0, **asked_meta}
    n_docs = (con.execute("SELECT count(*) FROM docs WHERE tier <> 'dead'").fetchone()[0]
              or con.execute("SELECT count(*) FROM files").fetchone()[0] or 1)
    strong = strong_matches(con, hits[0]["rid"], present, df, titled, small=n_docs < SMALL_VAULT, known=named, raw=raw)
    top = hits[0]["score"]
    second = hits[1]["score"] if len(hits) > 1 else 0.0
    if rival is not None:
        second = max(second, rival)  # 最接近的对手也可能是知识库的页
    margin = top / second if second else 9.9
    # bm25 的量级随库大小对数变化：小库平滑对数缩放，千篇以上用满额
    scale = min(1.0, math.log1p(n_docs / 200.0) / math.log1p(5.0))
    # 关键词式查询（`DSH`、`SyGJ`）本身只有一个实词，命中它就够；整句问题仍要求至少两个实词
    need = min(MIN_STRONG_MATCH, query_content_terms(raw, df, titled))
    # 问题的核心词库里一次都没出现（`Kubernetes`），只靠一两个边角词凑上的，判为库外
    unknown = unknown_content_terms(raw, df)
    # 问题里有库里一次都没出现过的汉字（`咖啡`、`除垢`），而首条只对上一个实词：问的是库外的事，
    # 只是借了库里的一个词（`定时`）。字比词稳：换个说法会产生库里没有的双字，但不会凭空多出库里没有的字
    alien = alien_chars(raw, df)
    # 问题里的真词有两个以上整库都没有，而且比首条页对上的真词还多：问的主要是库外的事（`纠错之后的房贷利率`）
    absent_words, top_words = outside_words(con, hits[0]["rid"], raw, df)
    off_vault = absent_words >= 2 and absent_words > top_words
    unnamed = absent_names(query, df)
    if single:
        # 一个概念的短查询：只有一个词可比，不按"至少两个实词"拦；但仍要过（减半的）分数下限
        refuse = top < SCORE_MIN * scale * 0.5 or (unknown and strong == 0) or bool(unnamed)
    else:
        fact_or_title = _top_fact_or_title_hit(con, hits[0]["rid"], hits[0]["rel"], raw)
        abs_stems = absent_stems(con, raw, df) if unknown else []
        clash = _modifier_clash(query, abs_stems)
        # Relax the strict (unknown and strong <= 2) refusal only when matched evidence clearly outweighs
        # truly absent stems: zero absent stems, or strong >= 2 with margin >= 1.3 and fewer absent stems
        # than matched concepts, or an uncontested unique hit (margin >= 5.0) with at most 1 absent stem.
        unk_block = bool(unknown and strong <= 2)
        if unk_block and not clash:
            if not abs_stems and strong >= 1 and (margin >= 1.3 or fact_or_title):
                unk_block = False
            elif strong >= 2 and len(abs_stems) < strong and margin >= 1.3:
                unk_block = False
            elif strong == 1 and len(abs_stems) <= 1 and margin >= 5.0 and fact_or_title:
                unk_block = False
        top_cov_block = False
        if not library and gate:
            top_terms: set[str] = set()
            top_title_terms: set[str] = set()
            for col, term in con.execute(
                "SELECT col, term FROM vinst WHERE doc = ? AND col IN ('title','triggers','body')",
                (hits[0]["rid"],),
            ):
                top_terms.add(term)
                if col == "title":
                    top_title_terms.add(term)
            top_matched = top_missing = 0
            has_title_hit = False
            for t in raw:
                if is_cjk_bigram(t) or t.isdigit() or t in EN_FUNCTION:
                    continue
                forms = {t, *latin_forms(t)}
                stem = t[: max(4, len(t) - 2)] if len(t) >= 5 else ""
                on_top = (
                    bool(forms & top_terms)
                    or bool(stem and any(w.startswith(stem) for w in top_terms if not is_cjk_bigram(w)))
                    or _covered_by_query_prefix(t, raw, top_terms)
                )
                if on_top:
                    top_matched += 1
                elif len(t) >= 4:
                    top_missing += 1
                if (forms & top_title_terms) or (stem and any(w.startswith(stem) for w in top_title_terms if not is_cjk_bigram(w))):
                    has_title_hit = True
            top_cov_block = (
                top_missing >= 2 and top_missing >= top_matched and not has_title_hit
                and (unknown > 0 or strong >= 2)
            )
        refuse = (top < SCORE_MIN * scale or (strong < need and top < SINGLE_TERM_SCORE * scale) or strong == 0
                  or unk_block or top_cov_block or (strong < need and alien >= ALIEN_MIN) or off_vault or bool(unnamed))
    partial = not single and strong < need
    if gate and refuse:
        conf = "none"
    elif partial:
        conf = "low"
    elif margin >= 1.5 and hits[0]["tier"] in ("rule", "topic"):
        conf = "high"
    elif margin >= 1.15:
        conf = "medium"
    else:
        conf = "low"
    # 前几条全是网页剪藏（别人写的参考材料，不是你的笔记）：最多 low；问题里还有整库都没有的词，就是库里没有
    clipped = conf != "none" and not library and all_clippings(con, hits[:DIRECT_FIRST])
    if clipped:
        conf = "none" if gate and absent_stems(con, raw, df) else "low"
    if crowded and conf != "none":
        conf = "none" if gate and absent_stems(con, raw, df) else "low"
    if asked_lead and gate and conf == "low":
        conf = "none"  # 首位只有你以前的提问，剩下的又只是弱匹配：库里没有
    # 段落证据（evidence.py）：门槛照旧按整页排序算；交出去的页按最好的一段重排，再看证据补拒或补答
    ev_none = rescued = ""
    if order is not None and ev_gate:
        first = hits[0]
        ranked = [h for h in order if h["rel"] not in asked]
        hits = ranked[:limit]
        top3 = ranked[:DIRECT_FIRST]
        if conf != "none" and gate and ev_gate:
            ev_none = evidence.veto(top3)
            if ev_none:
                conf = "none"
        elif gate and ev_gate and refuse and not clipped and not crowded and not asked_lead and evidence.rescue(top3):
            conf, rescued = "low", "1"
        if conf == "high" and hits and hits[0] is not first:
            conf = "medium"  # 整页排第一的不是证据最好的那页：不说「直接」
    found = None
    picks: list[dict] = []
    if conf != "none":
        if conflict:
            # 没有模型、还没提炼时，同一件事的新旧两页：新页在前，并说明较早的一页说法不同（拿不准只标不排）
            found = associate.conflicts(sys.modules[__name__], con, vault, ranked, qtok, query)
            if found:
                associate.apply_conflict(ranked, found)
        # An already detected correction takes precedence over a stronger-looking passage.
        if order is not None and not ev_gate and not found and conf in ("low", "medium") and not partial:
            ranked = [h for h in order if h["rel"] not in asked]
        # 前 DIRECT_FIRST 个位置永远是直接命中；联想只填后面的位置（直接命中不够时可以往前补），
        # 用不完的位置再给后面的直接命中。拒答时（conf == none）不走这里：联想不会把"库里没有"变成"有"
        keep = min(DIRECT_FIRST, len(ranked))
        n = max(0, limit - keep) if assoc and not partial else 0
        if assoc_cap is not None:
            n = min(n, assoc_cap)
        if n:
            spread = associate.spread(con, ranked, {h["rel"] for h in ranked[:keep]} | set(asked), scope)
            # 联想也不带出经验卡和技能；也不从记忆扩散到知识库的页，占掉记忆的位置
            away = kb.classify(con, vault, [p["rel"] for p in spread]) if spread else {}
            picks = [p for p in spread if (own_cards or not p["rel"].startswith((cards_dir, skills_dir)))
                     and p["rel"] not in away][:n]
        taken = {p["rel"] for p in picks}
        hits = ranked[:keep] + [h for h in ranked[keep:] if h["rel"] not in taken][: limit - keep - len(picks)]
    for h in ranked:
        h.pop("rid", None)
    if hits and conf != "none" and not partial and not library:
        attach_answers(vault, hits, raw, df)  # 只对上一个词时不给生成的答案：那一行读起来像定论
    out = {"hits": hits, "stats": stats, "query_tokens": qtok, "margin": round(margin, 2),
           "strong": strong, "confidence": conf, "partial": partial and conf != "none"}
    if clipped and conf != "none":
        out["clipped"] = True
    if assoc_cap is not None and len(hits) + len(picks) > PAGES:
        # 加总题多交的直接命中排在联想页后面：前 PAGES 页和平常一模一样，多出来的单列在 `more`
        cut = max(DIRECT_FIRST, PAGES - len(picks))
        out["hits"], out["more"] = hits[:cut], hits[cut:]
    if ev_none:
        out["evidence_none"] = ev_none
    if rescued:
        out["evidence_rescued"] = True
    if picks:
        out["assoc"] = picks
    if found:
        out["conflict"] = found
    out.update(asked_meta)
    return out


# ---------- 只对上了你自己以前的提问 ----------

ASKED_CHECK = 10  # 只看排在前面的这么多页（读文件的只有还没提炼的会话摘录）
UNDISTILLED = re.compile(r"还没提炼|not distilled yet")
ASK_LINE = re.compile(r"^- \*\*(?:问|Q)\*\*(?:\s*[（(]([^）)\n]*)[）)])?\s*[：:]\s?(.*)$")
ANSWER_LINE = re.compile(r"^\s+\*\*(?:答|A)\*\*[：:]\s?(.*)$")
CAPTURE_HEAD = re.compile(r"^## (?:摘录(?:[（( ]|$)|Excerpt(?:[（( ]|$)|补录原对话\s*$)")
QUESTION_CUE = re.compile(r"[?？]|^\s*(what|which|how|when|where|who|why|whose|is|are|do|does|did|can|could|should|"
                          r"would|will)\b|吗|什么|怎么|怎样|哪|是否|多少|有没有|几|为何|为什么|查一下|查查|look (it )?up", re.I)
REFUSED = re.compile(r"recall:\s*none|not in (?:the |your |this )?(?:vault|memory|notes)\b|no record|nothing (?:about|on) (?:it|this|that)|"
                     r"(?:does(?:n't| not)|i\s+(?:don't|do\s+not))\s+(?:have|cover|say|know)|"
                     r"(?:(?:我的|你的|该|当前)?(?:记忆|知识)库(?:里|中)?|(?:(?<![\u4e00-\u9fff])|我的|你的|该|当前)库(?:里|中))没有|记忆里没有|没有(这方面的)?记录|没有记下|查不到|没找到|没有找到|找不到|不知道", re.I)
_EXPLICIT_VAULT_REFUSAL = re.compile(
    r"recall:\s*none|"
    r"(?:(?:the|your|this)\s+)?(?:vault|memory|notes)\s+(?:has\s+(?:nothing|no\s+(?:direct\s+answer|record|mention|info(?:rmation)?|evidence))\b|does(?:\s+not|n['’]t)\s+(?:have|cover|say|know))|"
    r"not\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|"
    r"(?:there\s+is\s+)?no\s+record\s+in\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|"
    r"(?:couldn't|could\s+not|can't|cannot)\s+find\s+[^.!?;,\n]{0,40}\bin\s+(?:the\s+|your\s+|this\s+)?(?:vault|memory|notes)\b|"
    r"(?:(?:我的|你的|该|当前)?(?:记忆|知识)库(?:里|中)?|(?:(?<![\u4e00-\u9fff])|我的|你的|该|当前)库(?:里|中))没有(?:这件事|这方面|相关|记录)?|"
    r"记忆里没有(?:这件事|记录)?",
    re.I,
)
_UNCONDITIONAL_SHORT_REFUSAL = re.compile(
    r"no record\b|nothing (?:about|on) (?:it|this|that)|i (?:don't|do not) know|"
    r"没有(?:这方面的)?记录|没有记下|查不到|不知道",
    re.I,
)
_NON_ANSWER = re.compile(
    r"^(?:ok|okay|noted|got it|sure|yes|no|thanks|thank you|好的|收到|明白|了解|好|嗯|是|不是|行|没问题|谢谢)[.!。！…]*$",
    re.I,
)
ASKED_NOTE = ("recall_note: you asked this before ({pages}), but no answer was recorded then; that page holds only your "
              "question, so it is not evidence. The vault does not know: say so.")


def _is_refusal_answer(answer: str) -> bool:
    s = answer.strip()
    if not s or _NON_ANSWER.match(s):
        return True
    if _EXPLICIT_VAULT_REFUSAL.search(s) if "recall:" in s.lower() else _EXPLICIT_VAULT_REFUSAL.search(s[:240]):
        return True
    if len(s) >= 120:
        return False
    m = REFUSED.search(s[:80])
    if not m:
        return False
    return m.start() < 12 or bool(_UNCONDITIONAL_SHORT_REFUSAL.match(m[0]))


def asked_only(vault: Path, rel: str, qset: set[str]) -> bool:
    """An undistilled session excerpt where the question's words match only your own questions, and no answer
    shares them (or every answer that does says the vault has nothing). A line where you stated something (no
    question) or asked a question that received a substantive non-refusal answer counts as evidence."""
    try:
        body = (vault / rel).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    head = body.split("\n---", 1)[0] if body.startswith("---") else ""
    if "type: session-excerpt" not in head or not UNDISTILLED.search(head):
        return False  # 只看还没提炼的会话摘录；提炼过的、别的页都不管（机密页的 how 被换掉了，所以读页头）
    seen = False
    role_lines = "excerpt_format: role-lines-v2" in head
    for ask, answer, _, _, _ in session_turns(body, role_lines, captured_only=role_lines):
        has_answer = not _is_refusal_answer(answer)
        if qset & set(tokens(answer)) and has_answer:
            return False  # 回答里有这件事：是知识
        if qset & set(tokens(ask)):
            if not QUESTION_CUE.search(ask) or (has_answer and len(answer.strip()) >= 2):
                return False  # 你自己说的一句话，或该提问已附带非拒答实质回复：是知识
            seen = True
    return seen


def session_turns(text: str, role_lines: bool = False, captured_only: bool = False, only_key: str | None = None):
    """Yield each question, reply, and the first actual reply line in a captured page."""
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
        if a or line.startswith("  ") and first:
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


HISTORY_QUOTE = re.compile(r'「([^\n]{1,512})」|『([^\n]{1,512})』|“([^\n]{1,512})”|"([^"\n]{1,512})"|`([^`\n]{1,512})`')
HISTORY_CONTEXT = re.compile(r"之前|当时|那次|历史|记录|会话|对话|上次|问的|怎么答|\b(?:asked|said|remember|record|conversation|chat|"
                             r"decide|previously|(?:how|what) (?:did|was) \w+ answer(?:ed)?)\b", re.I)
HISTORY_PROJECT = re.compile(r"(?:\b(?:in|for)\s+(?:the\s+)?(?:project\s+)?(?P<en>[A-Z][\w.-]*(?: [A-Z][\w.-]*)*)"
                             r"(?![\w.-])|(?:在|关于)?项目[：:\s]+(?P<zh>[\w.-]+))")
HISTORY_REFUSAL = re.compile(r"recall:\s*none|not in (the |your |this )?(vault|memory|notes)|"
                              r"记忆里没有|库里没有|知识库没有", re.I)


def history_key(text: str) -> str:
    clean = unicodedata.normalize("NFKC", text).casefold().replace("`", "").replace("**", "")
    clean = " ".join(clean.lstrip(" #-–>*").rstrip("。！？!?").split())
    return re.sub(r"(?<=[\u3400-\u9fff]) (?=[\u3400-\u9fff])", "", clean)


def is_dated_excerpt(meta: dict) -> bool:
    return (meta.get("type") == "session-excerpt" and meta.get("source") in IMPORTED_SOURCES
            and re.fullmatch(r"\d{4}-\d{2}-\d{2}", meta.get("date", "")) is not None)


def answered_turns(meta: dict, text: str, only_key: str | None = None):
    """Only a captured, dated question with a recorded answer can establish an exact history match."""
    if not is_dated_excerpt(meta):
        return
    role_lines = meta.get("excerpt_format") == "role-lines-v2"
    for ask, answer, ln, quote, when in session_turns(text, role_lines, captured_only=True, only_key=only_key):
        if quote and len(ask) >= 6 and not HISTORY_REFUSAL.search(answer):
            key = only_key if only_key is not None else history_key(ask.split("\n", 1)[0])
            yield key, ln, quote, ask, answer, when


@lru_cache(maxsize=4)
def _proof_file(path: Path, mtime: int, size: int) -> tuple[frozenset[str], dict]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return frozenset(), {}
    if not isinstance(data, dict):
        return frozenset(), {}
    hashes, projects = data.get("replies"), data.get("projects")
    return (frozenset(s for s in hashes if isinstance(s, str)) if isinstance(hashes, list) else frozenset(),
            {sid: p for sid, p in projects.items() if isinstance(p, str)} if isinstance(projects, dict) else {})


def history_proofs() -> tuple[frozenset[str], dict]:
    """Proofs are hashes of redacted question/answer pairs verified against actual host message roles."""
    state = Path(os.environ.get("LMEMORY_STATE_DIR") or Path.home() / ".local/state/lmemory")
    path = state / "codex-answer-proofs.json"
    try:
        st = path.stat()
    except OSError:
        return frozenset(), {}
    return _proof_file(path, st.st_mtime_ns, st.st_size)


def proof_key(meta: dict, when: str, ask: str, answer: str) -> str:
    fields = [meta.get("session"), meta.get("date"), when, " ".join(ask.split()), " ".join(answer.split())]
    return hashlib.sha256(json.dumps(fields, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()


def history_request(query: str) -> tuple[str, str, str] | None:
    m = max(HISTORY_QUOTE.finditer(query), key=lambda x: len(x[0]), default=None)
    if not m:
        return None
    context = query[:m.start()] + " " + query[m.end():]
    if not HISTORY_CONTEXT.search(context) or not (day := associate.requested_day(context)):
        return None
    key = history_key(next(x for x in m.groups() if x is not None))
    return (key, day, context) if len(compact(key)) >= 6 else None


def historical_recall(con: sqlite3.Connection, vault: Path, query: str, scope: str, limit: int) -> dict | None:
    """Resolve an explicitly quoted past question without making its words compete with unrelated notes."""
    if not (request := history_request(query)):
        return None
    key, day, context = request
    scope = scope.strip("/")
    missing = {"hits": [], "history_matches": 0, "confidence": "none", "query_tokens": []}
    rows = con.execute(
        "SELECT DISTINCT d.rel, d.tier, d.status, h.day FROM history_turns h "
        "JOIN docs d ON d.rowid=h.rid WHERE h.question=? AND substr(h.day, -length(?))=? "
        "AND (? = '' OR d.rel = ? OR instr(d.rel, ?) = 1) ORDER BY d.rel",
        (key, day, day, scope, scope, scope + "/"),
    ).fetchall()
    if not rows:
        return missing
    proofs, project_aliases = history_proofs()
    known = {p for (p,) in con.execute("SELECT DISTINCT project FROM history_turns WHERE project<>''")} | set(project_aliases.values())
    projects = {p.casefold() for p in known if re.search(r"(?<![a-z0-9])" + re.escape(p) + r"(?![a-z0-9])", context, re.I)}
    if not projects and (explicit := HISTORY_PROJECT.search(context)):
        named = (explicit["en"] or explicit["zh"]).casefold()
        if named.split()[0] not in evidence.MONTH_NUM:
            projects.add(named)
    ref = kb.classify(con, vault, [r[0] for r in rows])
    hits = {}
    for rel, tier, status, source_day in rows:
        if rel in ref or status in DEAD_STATUS:
            continue
        try:
            text = (vault / rel).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        meta, _ = split_frontmatter(text)
        aliases = {meta.get("project", "").casefold(), project_aliases.get(meta.get("session"), "").casefold()}
        if (meta.get("date") != source_day or (projects and not projects & aliases)
                or meta.get("status", "").lower() in DEAD_STATUS
                or is_secret_page(zones.canon(vault, rel), meta)):
            continue
        certified = {}
        for _, n, q, ask, answer, when in answered_turns(meta, text, only_key=key):
            if meta.get("excerpt_format") == "role-lines-v2":
                certified[n] = (n, redact(q)[:160])
            elif (digest := proof_key(meta, when, ask, answer)) in proofs:
                certified[digest] = None if digest in certified else (n, redact(q)[:160])
        quotes = [quote for quote in certified.values() if quote is not None]
        if quotes:
            hits[rel] = {"rel": rel, "tier": tier, "status": status, "how": "",
                         "score": 1.0, "turn_quotes": quotes}
    if hits:
        pages = list(hits.values())
        n_turns = sum(len(hit["turn_quotes"]) for hit in pages)
        result = {"hits": pages[:limit], "history_matches": n_turns, "confidence": "high" if n_turns == 1 else "medium",
                  "query_tokens": list(dict.fromkeys(tokens(key)))}
        if limit == PAGES and len(pages) > limit:
            result["more"] = pages[limit:EVIDENCE_PAGES]
        return result
    return missing


CLIP_PATH = kb.CLIP_PATH  # 剪藏识别挪到 kb.py：剪藏自动算知识库
CLIP_FM = kb.CLIP_FM
CLIP_NOTE = ("recall_note: every page found is a clipped web page (reference someone else wrote, not your own notes). "
             "Say what it says and where it came from, not as something decided; if it does not answer the question, "
             "say the vault does not cover it.")


def _covered_by_query_prefix(term: str, raw: list[str], available) -> bool:
    """True when a compound Latin term starts with another non-function query term present in `available`."""
    if len(term) < 6 or not term.isalpha():
        return False
    return any(
        u != term and len(u) >= 4 and u not in EN_FUNCTION and term.startswith(u)
        and any(f in available for f in (u, *latin_forms(u)))
        for u in raw
    )


def absent_stems(con: sqlite3.Connection, raw: list[str], df: dict[str, int]) -> list[str]:
    """Latin question words of 4+ letters that no word in the vault even starts like (`password` when the vault has
    no `passw…`; `move` is there when the vault has `moved`): the question asks about something the vault never
    mentions in any form."""
    known = {k for k, v in df.items() if v}
    out = []
    for t in raw:
        if is_cjk_bigram(t) or len(t) < 4 or t.isdigit() or t in EN_FUNCTION or _known_latin(t, df):
            continue
        if _covered_by_query_prefix(t, raw, known):
            continue
        stem = t[: max(4, len(t) - 2)]
        hit = con.execute("SELECT 1 FROM vrow WHERE term >= ? AND term < ? LIMIT 1", (stem, stem + "\uffff")).fetchone()
        if not hit:
            out.append(t)
    return out


def all_clippings(con: sqlite3.Connection, hits: list[dict]) -> bool:
    """Whether every one of these pages is a web clipping: under a folder named for clippings (`剪藏`, `Clippings`,
    `Web clips`), or with clipper frontmatter (a `source:` URL, a `clippings` tag, `type: clipping`)."""
    if not hits:
        return False
    for h in hits:
        if CLIP_PATH.search(h["rel"]):
            continue
        row = con.execute("SELECT text FROM fm WHERE rel=?", (h["rel"],)).fetchone()
        if not (row and CLIP_FM.search(row[0] or "")):
            return False
    return True


def page_list(res: dict, k: int = PAGES) -> list[str]:
    """The pages a reader is given, in the receipt's order: the direct hits (the first `DIRECT_FIRST` of them always
    there, then any the associative path left room for), then the associated pages; at most `k`."""
    return ([h["rel"] for h in res.get("hits", [])] + [a["rel"] for a in res.get("assoc", [])]
            + [h["rel"] for h in res.get("more", [])])[:k]


VIA_LABEL = {"words": "shares words with", "link": "linked with", "supersedes": "replaces or is replaced by",
             "session": "same session as", "day": "same day as", "cocite": "cited together with"}


def via_text(steps: list[dict]) -> str:
    parts = []
    for v in steps:
        words = f" ({', '.join(v['words'])})" if v.get("words") else ""
        parts.append(f"{VIA_LABEL.get(v['kind'], v['kind'])} {v['from']}{words}")
    return "; ".join(parts)


ASSOC_HEAD = ("associated: pages connected to the hits above that the question did not name; read one only if the "
              "hits leave part of the question open")


def print_extras(res: dict, kind: str) -> None:
    """The conflict note (before the hits) or the associated block (after them), as `recall_index` and
    `route_knowledge` print them."""
    if kind == "conflict" and res.get("clipped"):
        print(CLIP_NOTE)
    if kind == "conflict" and res.get("conflict"):
        print(associate.conflict_note(res["conflict"]))
    if kind == "assoc" and res.get("assoc"):
        print(ASSOC_HEAD)
        for a in res["assoc"]:
            flag = f" status={a['status']}" if a["status"] else ""
            print(f"- {a['rel']} tier={a['tier']}{flag} assoc={a['score']}")
            print(f"  via: {via_text(a['via'])}")
            if a["how"]:
                print(f"  how: {a['how']}")


# 知识库那一块的回执（kb.py）。只有知识库对得上、记忆里没有时，回执第一行先说「你的记忆里没有这件事」
KB_HEAD = {
    "en": ("knowledge_base: reference material in your knowledge base (articles, clippings, documents: someone else's "
           "writing, not something you decided). Cite it as a source with its path; never give it as your decision"),
    "zh": "knowledge_base: 你知识库里的参考资料（文章、剪藏、文档，是别人写的，不是你定过的事）。作为资料引用、给出处；不要说成你的决定",
}
MEMORY_NONE = {
    "en": ("memory: none (your memory has nothing on this; only reference material in your knowledge base matched, "
           "listed under knowledge_base)"),
    "zh": "memory: none（你的记忆里没有这件事；只有知识库里的参考资料对得上，列在 knowledge_base 下面）",
}


# ---------- 三态回执：记忆里有直接依据 / 只有相关的页 / 没有 ----------
# 只是把置信度说成一句话放在回执第一行，不改排序、不改交哪些页、不改置信度怎么算。
# direct：有原文的精确别名或唯一已核验的历史回答；其余用排序找线索。
SETTINGS_FILE = "lmemory-settings.psv"  # 记忆文件夹根目录，一行一个 `key|value`；目前只有 `strict|on`
RELATED_USE = {
    "en": ("Answer only if one of the pages below has a sentence that answers the question outright: quote that sentence "
           "and its page. If none does, tell the user the memory does not have it."),
    "zh": "只有当下面某一页里有一句话直接回答了问题时才作答，并引出那一句和出处；引不出这样一句，就告诉用户记忆里没有。",
}
STATE_LINE = {
    "en": {
        "direct": "memory: direct (your memory states this: answer from the page below and cite it)",
        "related": "memory: related (your memory has no direct answer to this, only related pages. " + RELATED_USE["en"] + ")",
        "none": "memory: none (your memory has nothing on this: say so instead of guessing)",
        "strict": ("memory: none (strict mode: your memory has no direct answer to this; the related pages are named on "
                   "one line below, not as evidence)"),
    },
    "zh": {
        "direct": "memory: direct（你的记忆里有直接依据：按下面这一页回答，并注明出处）",
        "related": "memory: related（你的记忆里没有这件事的直接答案，只有相关的页。" + RELATED_USE["zh"] + "）",
        "none": "memory: none（你的记忆里没有这件事：直说，不要猜）",
        "strict": "memory: none（严格模式：你的记忆里没有这件事的直接答案；相关的页在下面一行点名，不作为依据）",
    },
}
RELATED_PAGES = {"en": "related_pages: {pages} (strict mode: not evidence; say the memory does not have it)",
                 "zh": "related_pages: {pages}（严格模式：不作为依据；告诉用户记忆里没有）"}


def answer_state(res: dict | None, locked: bool = False) -> str:
    """A grounded alias or one verified historical answer is direct. Relevance alone is related."""
    if locked:
        return "direct"
    if not res or not res.get("hits") or res.get("confidence") in (None, "none"):
        return "none"
    return "direct" if res.get("history_matches") == 1 else "related"


def strict_on(vault: Path | None) -> bool:
    """Strict mode: only a direct answer counts; `related` goes to the host as `none`. `LMEMORY_STRICT` (1/on/true or
    0/off/false) wins; else a `strict|on` line in the memory folder's `lmemory-settings.psv`; else off."""
    env = (os.environ.get("LMEMORY_STRICT") or "").strip().lower()
    if env in ("1", "on", "true", "yes"):
        return True
    if env in ("0", "off", "false", "no"):
        return False
    if vault is None:
        return False
    try:
        text = (Path(vault) / SETTINGS_FILE).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    for line in text.splitlines():
        key, _, val = line.partition("|")
        if key.strip().lower() == "strict" and not line.lstrip().startswith("#"):
            return val.strip().lower() in ("on", "1", "true", "yes")
    return False


def state_line(vault: Path, res: dict | None, query: str, locked: bool = False, strict: bool = False) -> str:
    """The receipt's first line: what the memory has on the question, in the vault's language."""
    lang = _note_lang(vault, query)
    state = answer_state(res, locked)
    if state == "none":
        return MEMORY_NONE[lang] if kb_only(res) else STATE_LINE[lang]["none"]
    if state == "related" and strict:
        return STATE_LINE[lang]["strict"]
    return STATE_LINE[lang][state]


def kb_only(res: dict | None) -> bool:
    """Your memory refused, and the knowledge base has pages for the question."""
    return bool(res and res.get("kb") and (not res.get("hits") or res.get("confidence") == "none"))


def print_kb(vault: Path, res: dict, query: str, lines: int = 1) -> None:
    """The knowledge-base block: each page with why it is reference material, its title, source and best lines."""
    if not res.get("kb"):
        return
    print(KB_HEAD[_note_lang(vault, query)])
    for h in res["kb"]:
        print(f"- {h['rel']} kb={h['kb']} score={h['score']}")
        print(f"  title: {h['title']}")
        if h.get("source"):
            print(f"  source: {h['source']}")
        for ln, text in best_lines(vault / h["rel"], res.get("query_tokens") or [], max(1, lines)):
            print(f"  L{ln}: {text}")


_MODIFIER_CLASH_RE = re.compile(
    r"\b(?:for|of|in|on)\s+(?:the|our|a|an)\s+(?P<mod1>[a-z]{3,})(?:\s+(?P<mod2>[a-z]{3,}))?\s+[a-z0-9_-]{2,}\b", re.I
)


def _modifier_clash(query: str, abs_stems: list[str]) -> bool:
    """Detect a neighbour-domain qualifier such as 'for the search API' or 'for the internal admin API' where an
    absent noun explicitly scopes the target entity."""
    if not abs_stems:
        return False
    absent = set(abs_stems)
    for m in _MODIFIER_CLASH_RE.finditer(unicodedata.normalize("NFKC", query or "")):
        if m.group("mod1").lower() in absent or (m.group("mod2") and m.group("mod2").lower() in absent):
            return True
    return False


def _top_fact_or_title_hit(con: sqlite3.Connection, rid: int, rel: str, raw: list[str]) -> bool:
    """True when the top page matches an active `memory_facts` entity/value or a title stem of the query."""
    if not raw:
        return False
    q_forms: set[str] = set()
    q_stems: set[str] = set()
    for t in raw:
        if t.isdigit() or (is_cjk_bigram(t) and set(t) & FUNCTION_CHARS):
            continue
        q_forms.add(t)
        if not is_cjk_bigram(t):
            q_forms.update(latin_forms(t))
            if len(t) >= 4:
                q_stems.add(t[: max(4, len(t) - 2)])
    if not q_forms:
        return False
    title_terms = {t for (t,) in con.execute("SELECT DISTINCT term FROM vinst WHERE doc = ? AND col = 'title'", (rid,))}
    if any(t in q_forms or (not is_cjk_bigram(t) and any(t.startswith(s) for s in q_stems)) for t in title_terms):
        return True
    try:
        rows = con.execute("SELECT entity, value FROM memory_facts WHERE rel = ? AND status = 'active'", (rel,)).fetchall()
    except sqlite3.Error:
        rows = []
    for ent, val in rows:
        if _fact_tokens(ent) & q_forms or _fact_tokens(val) & q_forms:
            return True
    return False


def strong_matches(con: sqlite3.Connection, rid: int, terms: list[str], df: dict[str, int],
                   named: AbstractSet[str] = frozenset(), small: bool = False,
                   known: AbstractSet[str] = frozenset(), raw: list[str] | None = None) -> int:
    """首条命中页里出现了几个"像词"的查询词。只碰上一个泛词的，多半是巧合。"""
    if not terms:
        return 0
    marks = ",".join("?" * len(terms))
    hit = {t for (t,) in con.execute(
        f"SELECT DISTINCT term FROM vinst WHERE term IN ({marks}) AND doc = ? AND col IN ('title','triggers','body')",
        terms + [rid],
    )}
    # 纯数字（年份、日期、序号）到处都有，只参与排序，不算实词
    content, generic = lexicon() if small else (set(), set())

    def wordlike(t: str) -> bool:
        # 小库里 `天会` 这种跨词碎片看起来也"像词"；只认通用词表里的词和标题、触发词里出现过的词
        return not small or not is_cjk_bigram(t) or t in named or t in known or t in content or t in generic

    def ok(t: str) -> bool:
        return (soft_weight(t, df) >= STRONG_W or t in named) and not t.isdigit() and not set(t) & FUNCTION_CHARS and wordlike(t)

    if raw is None:
        return sum(1 for t in hit if ok(t))
    # Count at most one strong match per original query concept so expanded Latin forms never double-count.
    count = 0
    for rterm in raw:
        if rterm in hit and ok(rterm):
            count += 1
        elif not is_cjk_bigram(rterm) and any(f in hit and ok(f) for f in latin_forms(rterm)):
            count += 1
    return count


# 通用汉字频率前 1500（由 jieba 0.42.1 自带词典 dict.txt 的词频累加得出，MIT）。小库里没有「知道」「已经」
# 不说明问的是库外；没有「咖啡」「除垢」才说明。只有不在这张表里、库里也没出现过的字，才算库外证据
COMMON_CHARS = frozenset(
    "一是人了不在有大中国和为这上他个地年来我会以到时要出的生学说道民家子也成行下们于后就发自之对得主长可过天作分方用多你着部能市等业全里工公经本都而高政法面门动日进区事代那去心小同北定开产前其军还然起种所"
    "如现理机体表力好外与文当两实重新三么只山水关明从化平建又制南内西没此将员名手最东头者月间无安看见各城十相但已些正口通想度加第她合院物性战由位常点海意场武使次二向治因立数样身情入原问把路被并利石老教万知"
    "级量任江及应省资委务元美特期世湖回系比气汉总展电科金先声提品设或义王社很统处四首共马形己儿司太目基领队直计别女权话少流命至报米给打变果书清活几州华解议更称程今决张导术府才保交放管结师便走达族反再题色五"
    "京河接条规式县白它改风光运信受什组听布百济党指论强做取技黄神选记斯真却职号界件花类何眼兵传带空干农边据集联古广完质阳难增历史专官每住商即步认车台林必死游举线言皇土团收考求德叫近备研争非具李众连调感转笑"
    "革该持始英克士尔让拉思根格造较际亲单朝红型价校约器字段周亚深候则功属积快图火千准究往极育装许参半令吃观鱼精办像帝八复影告远群包整构料随划算象容示投势热值夫网望源息语股铁断派速怎需片爱律纪支早况病境证编"
    "越局推满且列觉服双未居除乐企引标确织初青志率项飞球节察龙响药站施均消客失轻存低甚般击曾防请离落显罗营足素视护副食创余照兴占巴虽洲村费易试星木黑左宝置跟央识维采六底宫房音环案批切斗富乡另倒若按查故突责严"
    "桥模仅胜杀围席态破承招杨负层须父供续状域似依银范修找九致密终血旅钱赛独细效玉冲获习医演毛尽脸弹楼艺航陆右协七攻镇检写苏宗章注阿抗弟坐验封紧劳户优财养适陈喜卫排射哥油刻留急降念云微伤例景拿绝阶座刘刚害印"
    "亿沙母酒助闻超审待压升送监策略限竟香配藏敌呢差仍兰温园树征善波哪词岛止预怕继皮执味份角草男普答益谁船惊核街夏宣掌田久著画辑奇尼剑吧谈背免孩礼材愿洋春架筑括晚乱乎讲尚良友临激刀夜室既敢邦挥昌板胡欧福港叶"
    "简苦担句岁荆贵娘守辖威宜衣帮块堂额错剧充欢够孙班呼阵销坚练脚退读测吴希宁换版异某顾曲楚典朱毒菜判救宋茶洪含顺啊鲜败货矿端兄归冷忙买险康评肉吗厂永哈沉散遗停笔假输牛洞松渐顶训录否述毕督控丰献姑忽爷互亮纳"
    "襄登咱钟伯臣雄季脑介鄂召饭暗扩祖齐短烈赶牌恩诉移诗础露届蒙静喝盘卖植授伊湾博痛减穿逐秘庭陵固禁票灵杂姓泽吸侧庆妈遇追甲馆补唐炮沿殿刺怪彩俄旧警索岸轮妇载靠附毫怀软骨探雷旁罪枪牙迎序慢盛雨墙恶谷顿危稳熟"
    "概酸操诸绿佛荣针托宽折野付午肯库厚缺罢耳屋嘴末谢巨培页瓦款犯困店智拥雪翻圣戏旗吉婚奖岩疑币圆歌廷健卡烧析讨跑烟误仙疗舞亡闭汽伸脱秋姐繁侵川莫麻秀借寻私岗卷跳丽横驻套兼您君丁束纸夺袁灯坏坦丝径购阴床瞧择"
    "墓宪峰遍鲁庙掉丹桃御舰避售怒课播拔奥延虚隐粮络遭摇潜庄混厅婆奴鼓赵访睡震予童徐韦殖抓拜吨扬址洛休纵逃染纷贸透汇灭蛋森仪塔距狐融郡缓聚盖拍迹忠释润粉涓孔岭搜紫虑促抵钢塞寺津液码虎坛珍硬梁奔累役偏迫锛凡损"
    "壁哭替税综伦冰盟挂韩竞乌尤弱铺妹秦尊竹珠迅脉泥鬼纯睛刑途隆潮幅杯握谋剂幸奉乘抱朋谓频崇壮骑紝恐享鸡虫绍铜呈泛械摆欲奶敬措爆暴签猛郭嘉障缩亦废搞胞埃曰撤暖寒订俗绩阻盐萨勒忘奏孝贴灰梅触玩默醒胸莲篇柱裁啦"
    "淡抢捕闹纺截讯朗誉雅忍梦伙勇峡徒丈尾迷唱泉泰佳残闪伍呀疾署剩贼冠倾豆申贫诺麦泪羊尖辈镜涉贡爹缘摩妻殊贝零映甘骂糖岳饮奋棉雕跃汗冒渡努赞启阁斤裂患伏池鹿洗劲晋倍圈媒箭沟锋胆凭挑抬闯隔弄曹汤苗迁叹唯振储贯"
    "彻桌祭符僧衡炸旋喊凤黎郎援肥磁忌赏辽祥董仁辛瑞询敏浪貌毁昨巧腿抽荷陷焦净腹弃乃湘亩滑狗冬宏皆番尸伟桂览恢龄绕趣晶坡魏摸伴墨浓绪舍蓝荡阅井鸿旦惯症鸟窗扎辞聘穷堰宇键荒递恨隶厉杜闲腰袭侍灾涨叔湿寨幕豪郑磨"
)


LEXICON_FILE = Path(__file__).resolve().parent / "lexicon_zh2.txt"
COUNT_CHARS = set("一二两三四五六七八九十百千几每这那哪某各")
SMALL_VAULT = 300  # 页数少于这个，库内统计判断不了一个双字是不是词，改用通用词表和标题
GENERIC_WORDS = 1000  # 词表前 1000 个（之后、以后、正常、项目……）太常见，不作库外证据
_LEX: dict[str, set[str]] = {}


def lexicon() -> tuple[set[str], set[str]]:
    """(content words, generic words) from the bundled general-Chinese two-character word list."""
    if not _LEX:
        words = []
        if LEXICON_FILE.is_file():
            words = [w for w in LEXICON_FILE.read_text(encoding="utf-8").splitlines() if w and not w.startswith("#")]
        _LEX["generic"] = set(words[:GENERIC_WORDS])
        _LEX["content"] = set(words[GENERIC_WORDS:])
    return _LEX["content"], _LEX["generic"]


def outside_words(con: sqlite3.Connection, rid: int, raw: list[str], df: dict[str, int]) -> tuple[int, int]:
    """(真词里整库都没有的个数, 真词里首条页有的个数)。真词按通用词表判断，不靠库内统计——小库的统计判断不了
    `天会` 是不是词，也说明不了 `房贷`、`报销` 不在库里意味着什么；通用词表都能。"""
    content, _generic = lexicon()
    # 「两条」「这次」「每天」是数量和指代，不是在问什么东西
    words = [t for t in dict.fromkeys(raw) if is_cjk_bigram(t) and t in content and t[0] not in COUNT_CHARS]
    if not words:
        return 0, 0
    absent = sum(1 for t in words if not df.get(t, 0))
    marks = ",".join("?" * len(words))
    on_top = {t for (t,) in con.execute(
        f"SELECT DISTINCT term FROM vinst WHERE term IN ({marks}) AND doc = ?", words + [rid])}
    return absent, len(on_top)


def alien_chars(raw: list[str], df: dict[str, int]) -> int:
    """问题里有几个汉字在整个库里一次都没出现过、且不是通用常用字（虚字不算）。"""
    chars = {c for t in raw if is_cjk_bigram(t) for c in t if c not in FUNCTION_CHARS and c not in COMMON_CHARS}
    return sum(1 for c in chars if not df.get(c, 0))


def latin_forms(t: str) -> list[str]:
    """Lightweight English morphology: plural/singular and -ing/-ed/-er/-tion/-ly stems (merging <-> merge, logging <-> log)."""
    if not t or not t.isalpha() or len(t) < 2:
        return []
    forms: list[str] = [t + "s", t + "es"]
    if len(t) >= 3:
        if t.endswith("e"):
            forms.extend([t + "d", t + "r", t[:-1] + "ing", t[:-1] + "ion"])
        else:
            forms.extend([t + "ed", t + "ing", t + "er", t + "ly"])
            if t[-1] not in "aeiouwxy" and t[-2] in "aeiou" and t[-3] not in "aeiou":
                forms.extend([t + t[-1] + "ing", t + t[-1] + "ed", t + t[-1] + "er"])
    if t.endswith("ies") and len(t) > 4:
        forms.append(t[:-3] + "y")
    if t.endswith("ied") and len(t) > 4:
        forms.append(t[:-3] + "y")
    if t.endswith("y") and len(t) > 3 and t[-2] not in "aeiou":
        forms.extend([t[:-1] + "ies", t[:-1] + "ied"])
    if t.endswith("es") and len(t) > 3:
        forms.append(t[:-2])
    if t.endswith("s") and len(t) > 3 and not t.endswith(("ss", "us", "is")):
        base = t[:-1]
        forms.append(base)
        if len(base) >= 3 and base[-1] not in "aeiouwxy" and base[-2] in "aeiou" and base[-3] not in "aeiou":
            forms.extend([base + base[-1] + "ing", base + base[-1] + "ed"])
    if t.endswith("ers") and len(t) >= 6:
        base = t[:-3]
        forms.extend([base, base + "e"])
    if t.endswith("ing") and len(t) >= 6:
        base = t[:-3]
        forms.extend([base, base + "e", base + "s", base + "es"])
        if len(base) >= 3 and base[-1] == base[-2]:
            forms.extend([base[:-1], base[:-1] + "s"])
    if t.endswith("ed") and len(t) >= 5:
        base = t[:-2]
        forms.extend([base, base + "e", base + "s"])
        if len(base) >= 3 and base[-1] == base[-2]:
            forms.extend([base[:-1], base[:-1] + "s"])
    if t.endswith("er") and len(t) >= 5:
        base = t[:-2]
        forms.extend([base, base + "e"])
        if len(base) >= 3 and base[-1] == base[-2]:
            forms.append(base[:-1])
    if t.endswith("tion") and len(t) >= 7:
        base = t[:-4]
        forms.extend([base + "te", base + "t"])
    if t.endswith("ation") and len(t) >= 8:
        base = t[:-5]
        forms.extend([base + "e", base])
    if t.endswith("ly") and len(t) >= 5:
        base = t[:-2]
        forms.append(base)
        if base.endswith("i"):
            forms.append(base[:-1] + "y")
    return [f for f in dict.fromkeys(forms) if f != t and len(f) >= 3 and f not in EN_FUNCTION]


def _known_latin(t: str, df: dict[str, int]) -> bool:
    return any(df.get(f, 0) for f in [t, *latin_forms(t)])


CALENDAR = set("""january february march april may june july august september october november december jan feb mar apr
jun jul aug sep sept oct nov dec monday tuesday wednesday thursday friday saturday sunday""".split())


def absent_names(query: str, df: dict[str, int]) -> list[str]:
    """问题点名、整库一次都没出现过的专名：不在句首却带大写的拉丁词（`Peter`、`Seattle`、`iPad`），
    以及句首的内部大写专名（`GraphQL`、`PostgreSQL`）或中文问句里的未知英文专名。

    问的是一个库里从没提过的人、地方或东西，库就答不了；借来的其他词（`museum`、`visit`）再多也一样。
    月份和星期不算：日期多半记在页面的日期里，不写成单词。句首的大写只是句首。"""
    text = unicodedata.normalize("NFKC", query or "")
    has_cjk = bool(CJK_RE.search(text))
    out = []
    for m in re.finditer(r"[A-Za-z][A-Za-z0-9]*", text):
        word = m.group(0)
        if not any(c.isupper() for c in word) or (word.isupper() and len(word) <= 2):  # `OK`、`AI` 不是在点名
            continue
        before = text[: m.start()].rstrip()
        at_start = not before or before[-1] in ".?!。？！:："
        # Sentence-initial English words (e.g. "Porsche project start?") are excluded unless CamelCase/acronym or in CJK query.
        if at_start and not has_cjk and not any(c.isupper() for c in word[1:]):
            continue
        t = word.lower()
        if len(t) < 2 or t in EN_FUNCTION or t in CALENDAR or _known_latin(t, df):
            continue
        out.append(t)
    return out


# ---------- 「记忆里没有」的近似题：确定性的覆盖信号（第 37 套研究用；规则见 near_miss_refuse） ----------

NAME_RE = re.compile(r"[A-Za-z][A-Za-z0-9]*")


def question_raw(query: str) -> list[str]:
    """The question's words as recall ranks with them (`raw` in `_recall`): no single Chinese character, no stop pair,
    English function words dropped unless nothing else is left."""
    raw: list[str] = []
    for t in tokens(query):
        if len(t) == 1 and CJK_RE.fullmatch(t):
            continue
        if t not in QUERY_STOP and t not in raw:
            raw.append(t)
    return [t for t in raw if t not in EN_FUNCTION] or raw


def _on(t: str, page: set[str], page_latin: list[str]) -> bool:
    """Whether a page (its token set) holds question word `t`: the word, a plural / singular, or for Latin words of 5+
    letters a word that starts the same way (`migrate` ~ `migration`), as `unseen_words` counts it."""
    if t in page:
        return True
    if is_cjk_bigram(t):
        return False
    if any(f in page for f in latin_forms(t)):
        return True
    if len(t) < 5:
        return False
    stem = t[: max(4, len(t) - 2)]
    return any(w.startswith(stem) for w in page_latin)


def named_words(query: str) -> list[str]:
    """Capitalised Latin words not at the start of a sentence (`Caroline`, `Seattle`), lowercased."""
    text = unicodedata.normalize("NFKC", query or "")
    out = []
    for m in NAME_RE.finditer(text):
        word = m.group(0)
        if not word[0].isupper() or (word.isupper() and len(word) <= 2):
            continue
        before = text[: m.start()].rstrip()
        if not before or before[-1] in ".?!。？！:：":
            continue
        t = word.lower()
        if t not in EN_FUNCTION and t not in CALENDAR and t not in out:
            out.append(t)
    return out


def coverage_signals(con: sqlite3.Connection, vault: Path, query: str, rels: list[str]) -> dict:
    """How much of the question the given pages (your memory's top hits, best first) hold. Deterministic, no model:

    - `cov1` / `cov3`: the share of the question's idf weight on the first page / on the first three together;
    - `rare_miss1` / `rare_miss3`: the question's rarest word that the memory holds at all is not on the first page /
      on none of the first three (the word that tells this question from its neighbours);
    - `line_cov`: the best single line's share of the idf weight (a near miss holds the words on different lines);
    - `bind_fail`: the question names someone or something (`named_words`) the memory knows, and no line of the first
      three pages holds that name together with one of the question's two rarest other words;
    - `nterms`, `nabsent`: the question's content words, and how many of them the memory never holds in any form."""
    raw = [t for t in question_raw(query) if not t.isdigit()]
    if not raw or not rels:
        return {}
    forms = {t: [t] + ([] if is_cjk_bigram(t) else latin_forms(t)) for t in raw}
    df = term_df(con, [f for fs in forms.values() for f in fs])
    n_docs = con.execute("SELECT count(*) FROM files").fetchone()[0] or 1

    def dfx(t: str) -> int:
        return max(df.get(f, 0) for f in forms[t])

    kept = [t for t in raw if dfx(t) > 0 and (not is_cjk_bigram(t) or not set(t) & FUNCTION_CHARS)]
    absent = [t for t in raw if dfx(t) == 0]
    out: dict[str, int | float | bool | str] = {"nterms": len(raw), "nabsent": len(absent)}
    if not kept:
        return {**out, "cov1": 0.0, "cov3": 0.0, "line_cov": 0.0, "rare_miss1": False, "rare_miss3": False,
                "bind_fail": False}
    idf = {t: math.log((n_docs - dfx(t) + 0.5) / (dfx(t) + 0.5) + 1) for t in kept}
    total = sum(idf.values()) or 1.0
    pages, lines = [], []
    for rel in rels[:3]:
        try:
            text = (vault / rel).read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        _meta, body = split_frontmatter(text)
        toks = set(tokens(body)) | set(tokens(Path(rel).stem))
        pages.append((toks, [w for w in toks if not is_cjk_bigram(w)]))
        for line in body.splitlines():
            lt = set(tokens(line))
            if lt:
                lines.append((lt, [w for w in lt if not is_cjk_bigram(w)]))
    on = [{t for t in kept if _on(t, pt, pl)} for pt, pl in pages]
    union = set().union(*on) if on else set()
    rarest = max(kept, key=lambda t: (idf[t], t))
    best_line = 0.0
    for lt, ll in lines:
        best_line = max(best_line, sum(idf[t] for t in kept if _on(t, lt, ll)) / total)
    names = [t for t in named_words(query) if t in idf]
    others = sorted((t for t in kept if t not in names), key=lambda t: (-idf[t], t))[:2]
    bind_fail = bool(names) and bool(others) and not any(
        _on(nm, lt, ll) and any(_on(o, lt, ll) for o in others) for nm in names for lt, ll in lines)
    out.update({"cov1": round(sum(idf[t] for t in on[0]) / total, 4) if on else 0.0,
                "cov3": round(sum(idf[t] for t in union) / total, 4), "line_cov": round(best_line, 4),
                "rare_miss1": bool(on) and rarest not in on[0], "rare_miss3": rarest not in union,
                "bind_fail": bind_fail, "rarest": rarest})
    return out


def unknown_content_terms(raw: list[str], df: dict[str, int]) -> int:
    n = 0
    for t in raw:
        if df.get(t, 0) or t in EN_FUNCTION or (not is_cjk_bigram(t) and _known_latin(t, df)):
            continue
        # 只看拉丁专名（`Kubernetes`）。中文词库里没有多半只是换了说法（`讲究`），不代表问的是库外
        if not is_cjk_bigram(t):
            n += len(t) >= 4 and not t.isdigit()
    return n


def query_content_terms(raw: list[str], df: dict[str, int], named: AbstractSet[str] = frozenset()) -> int:
    """问题里有几个实词：拉丁词、像词的双字；库里没有但由少见字组成的双字也算（说明问的是库外的东西）。"""
    n = 0
    for t in raw:
        if not is_cjk_bigram(t):
            n += len(t) >= 2 and not t.isdigit()
        elif set(t) & FUNCTION_CHARS:
            continue
        elif df.get(t, 0) > 0:
            n += soft_weight(t, df) >= STRONG_W or t in named
        else:
            n += min(df.get(t[0], 0), df.get(t[1], 0)) < 30
    return n


def broad_question(con: sqlite3.Connection, question: str) -> bool:
    """A card question with fewer than 2 content words (`logo 底用什么？`): it would pull unrelated asks onto its page.
    The same test the checkup page counts, so a card the generator keeps is never listed there as too broad."""
    raw = [t for t in tokens(question) if not (len(t) == 1 and CJK_RE.fullmatch(t))]
    df = term_df(con, raw + [c for t in raw if is_cjk_bigram(t) for c in t])
    titled = phrase_terms(con, [t for t in raw if is_cjk_bigram(t)], ("title",))
    return query_content_terms(raw, df, titled) < 2


def soft_weight(t: str, df: dict[str, int]) -> float:
    """跨词拼接的双字降权而不删除，真词（含由常用字组成的少见词）保留部分分量。"""
    if not is_cjk_bigram(t):
        return 1.0
    return max(0.2, min(1.0, wordness(t, df) / 0.3))


def phrase_terms(con: sqlite3.Connection, terms: list[str], cols: tuple[str, ...] = ("title", "triggers")) -> set[str]:
    """出现在任意标题（或触发词）里的双字：这些是完整写出来的短语，跨词拼接的垃圾双字基本不会出现。

    排序用标题+触发词；拒答只用标题——模型生成的口语触发词里有泛词（`帮我`），不能拿来撑"像词"。
    """
    if not terms:
        return set()
    marks = ",".join("?" * len(terms))
    return {t for (t,) in con.execute(
        f"SELECT DISTINCT term FROM vcol WHERE term IN ({marks}) AND col IN ({','.join('?' * len(cols))})",
        terms + list(cols))}


def compact(text: str) -> str:
    text = unicodedata.normalize("NFKC", text or "").lower()
    return re.sub(r"[\s\W_]+", "", text)


def is_single_concept(query: str) -> bool:
    """`DSH`、`发版`、`自动化`：一个英文词，或不超过 4 个汉字、没有空格。"""
    q = (query or "").strip()
    if not q or re.search(r"\s", q) or q.isdigit():
        return False  # 纯数字（年份、序号）不是一个概念
    if re.fullmatch(r"[A-Za-z0-9._+-]+", q):
        return True
    return bool(CJK_RE.fullmatch(q)) and len(q) <= 4


def load_cards(vault: Path) -> dict[str, list[dict]]:
    by: dict[str, list[dict]] = {}
    base = zones.path(vault, "90 系统文件")
    for path in sorted(base.rglob(CARD_GLOB)) if base.is_dir() else []:
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            try:
                card = json.loads(line)
            except json.JSONDecodeError:
                continue
            if card.get("rel") and card.get("q") and card.get("a"):
                by.setdefault(card["rel"], []).append(card)
    return by


SPECIFIC_BACKTICK = re.compile(r"`([^`]+)`")
# 结尾的 `_` 算标识符的一部分：`session_item_` 是控件名前缀，截成 `session_item` 就在原文里找不到整词了
SPECIFIC_TOKEN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_./:~+#-]*[A-Za-z0-9_]|\d")
# 原文排版留的空格：`1 : 3.3`、`6230 / N70 / N73`、`1.2MB / 498 行`。答案照抄时去掉空格（`1:3.3`）不算改写
SPACED_JOINER = re.compile(r"[ \t]*([/:])[ \t]*")


def card_specifics(answer: str) -> list[str]:
    """What a card claims verbatim: backticked spans, numbers, paths / versions / commands, latin words ≥ 3."""
    # 全角冒号是中文标点，不是标识符的一部分（`Opus 5.5：/opt/…` 是两个片段）
    text = unicodedata.normalize("NFKC", (answer or "").replace("：", " "))
    found = [m.strip() for m in SPECIFIC_BACKTICK.findall(text) if m.strip()]
    for tok in SPECIFIC_TOKEN.findall(SPECIFIC_BACKTICK.sub(" ", text)):
        if any(c.isdigit() for c in tok) or any(c in tok for c in "./_:~#") or len(tok) >= 3:
            found.append(tok)
    return found


def occurs(spec: str, page: str) -> bool:
    """`spec` appears in `page` as a whole token: `3` is not in `30`, `80` is not in `8080`, `3` is not in `1.3`."""
    left = right = ""
    if spec[:1].isdigit():
        left = r"(?<![0-9_])(?<![0-9]\.)"  # `v0.9.2` 前面的字母可以有
    elif spec[:1].isalpha() and spec[:1].isascii():
        left = r"(?<![a-z0-9_])"
    if spec[-1:].isascii() and spec[-1:].isalnum():
        right = r"(?![a-z0-9_])(?!\.[0-9])"
    return re.search(left + re.escape(spec) + right, page) is not None


def faithful(answer: str, page_text: str) -> bool:
    """Every specific in the answer appears verbatim in the page, as a whole token.

    This checks specifics only. An answer with no numbers / paths / latin words has nothing to check,
    and a reworded sentence that flips the page's meaning still passes; checkup counts those cards.
    """
    page = unicodedata.normalize("NFKC", page_text or "").lower()
    page = page + "\n" + SPACED_JOINER.sub(r"\1", page)  # 两种写法都留着：原样的整词边界不受影响

    def present(spec: str) -> bool:
        spec = spec.lower()
        if occurs(spec, page):
            return True
        # `utun1/utun7`、`push/release`、`llm+DeepSeek`：答案把原文里分开写的词连在一起了，逐段核对。
        # 只拆带字母的词；纯数字组合（`1:3.3`、`8/16`）常是模型自己算出来的，必须整串在原文出现
        parts = [x for x in re.split(r"[/+]", spec) if x]
        words = len(parts) > 1 and all(len(x) >= 2 and re.search(r"[a-z]", x) for x in parts)
        return bool(words) and all(occurs(x, page) for x in parts)

    return all(present(spec) for spec in card_specifics(answer))


def question_terms(question: str) -> list[str]:
    """The card question's content words: no question words (`多少`), no function-char bigrams (`了吗`)."""
    return [t for t in dict.fromkeys(tokens(question))
            if len(t) > 1 and t not in QUERY_STOP and not (is_cjk_bigram(t) and set(t) & FUNCTION_CHARS)]


def grounded(card: dict, page_text: str, page_terms: set[str] | None = None) -> bool:
    """A card may rank its page or answer only if its answer is faithful and its question is about the page.

    Real cards always share at least one content word with their page (447/447 on the reference vault);
    a card asking about something the page never mentions (`咖啡机除垢周期是多少`) shares none.
    """
    if not faithful(card.get("a", ""), page_text):
        return False
    if page_terms is None:
        page_terms = set(tokens(page_text))
    if not any(t in page_terms for t in question_terms(card.get("q", ""))):
        return False
    # 答案应当取自这一页：用词大多在原页。真卡最低 0.38（447 张），编出来的整句答案远低于此
    words = [t for t in tokens(card.get("a", "")) if len(t) > 1 and not (is_cjk_bigram(t) and set(t) & FUNCTION_CHARS)]
    return not words or sum(t in page_terms for t in words) / len(words) >= ANSWER_SUPPORT_MIN


def attach_answers(vault: Path, hits: list[dict], raw: list[str], df: dict[str, int]) -> None:
    """Pick the card on each hit page whose question/answer share most of the query's content words."""
    cards = load_cards(vault)
    if not cards:
        return
    weights = {t: (0.0 if is_cjk_bigram(t) and set(t) & FUNCTION_CHARS else soft_weight(t, df)) for t in raw}
    total = sum(weights.values()) or 1.0
    for h in hits:
        page = vault / h["rel"]
        options = cards.get(h["rel"])
        if not options or not page.is_file():
            continue
        page_bytes = page.read_bytes()
        current = card_hashes(page_bytes)
        page_text = page_bytes.decode("utf-8", errors="replace")
        if is_secret_page(zones.canon(vault, h["rel"]), split_frontmatter(page_text)[0]):
            continue  # 机密页不附答案（旧卡要到下次夜间才会被清掉）
        best, best_cov = None, 0.0
        page_terms: set[str] | None = None
        for card in options:
            if card.get("sha") not in current:
                continue  # 页面正文改过，旧卡作废，等夜间重写
            if page_terms is None:
                page_terms = set(tokens(page_text))
            if not grounded(card, page_text, page_terms):
                continue  # 答案里的数字/路径/命令在原文里找不到，或问题跟这页无关，不给
            have = set(tokens(card["q"] + " " + card["a"]))
            cov = sum(w for t, w in weights.items() if t in have) / total
            strong = any(t in have and w >= STRONG_W for t, w in weights.items())
            if strong and cov > best_cov:
                best, best_cov = card, cov
        if best and best_cov >= CARD_MIN:
            h["answer"] = best["a"]
            h["answer_q"] = best["q"]


def is_cjk_bigram(t: str) -> bool:
    return len(t) == 2 and CJK_RE.fullmatch(t) is not None


def term_df(con: sqlite3.Connection, terms: list[str]) -> dict[str, int]:
    uniq = sorted(set(terms))
    if not uniq:
        return {}
    marks = ",".join("?" * len(uniq))
    return dict(con.execute(f"SELECT term, doc FROM vrow WHERE term IN ({marks})", uniq).fetchall())


def wordness(bigram: str, df: dict[str, int]) -> float:
    pair = df.get(bigram, 0)
    base = min(df.get(bigram[0], 0), df.get(bigram[1], 0))
    return pair / base if base else 0.0


def best_lines(path: Path, qtok: list[str], k: int = 1, span: tuple[int, int] | None = None,
               preferred_line: int | None = None) -> list[tuple[int, str]]:
    """The `k` lines of a page that hold the most question words, in file order. `span` (first, last line, from 1):
    the best paragraph found by recall (`evidence.page_evidence`); lines are taken from it first."""
    scored = _scored_lines(path, qtok, span, preferred_line if k > 0 else None)
    scored.sort(key=lambda x: (-x[0], x[1]))
    return sorted((i, redact(text)[:160]) for _n, i, text in scored[:k])


_TURN_SCAN_LIMIT = 80


def _extract_answer_block(lines: list[str], ans_idx: int, max_chars: int = 320) -> str:
    """Collect the opening substantive paragraph of a `  **答**：...` block up to `max_chars`."""
    m = ANSWER_LINE.match(lines[ans_idx])
    if not m:
        return ""
    label = "**A**: " if lines[ans_idx].lstrip().startswith("**A**") else "**答**："
    parts: list[str] = []
    char_count = 0
    first = m[1].strip()
    if first and not set(first) <= {"-", "=", "*"}:
        parts.append(first)
        char_count += len(first)
    for j in range(ans_idx + 1, min(len(lines), ans_idx + 25)):
        cur = lines[j]
        if ASK_LINE.match(cur) or ANSWER_LINE.match(cur) or cur.startswith(("## ", "---")):
            break
        if cur and not cur.startswith("  "):
            break
        stripped = cur.strip()
        if not stripped:
            if char_count >= 40 and parts and not parts[-1].startswith("#"):
                break
            continue
        if set(stripped) <= {"-", "=", "*"}:
            continue
        parts.append(stripped)
        char_count += len(stripped) + 1
        if char_count >= max_chars + 40:
            break
    body = redact(" ".join(parts)).strip()
    if not body:
        return ""
    return f"{label}{body[:max_chars]}"


def _find_ask_idx(lines: list[str], idx: int) -> int | None:
    """Return the enclosing `ASK_LINE` index if `idx` is on an ask line or its continuation."""
    if ASK_LINE.match(lines[idx]):
        return idx
    if not lines[idx].startswith("  "):
        return None
    for back in range(idx - 1, max(-1, idx - _TURN_SCAN_LIMIT - 1), -1):
        cur = lines[back]
        if ASK_LINE.match(cur):
            return back
        if ANSWER_LINE.match(cur) or cur.startswith(("## ", "---")) or (cur.startswith("- ") and not ASK_LINE.match(cur)):
            return None
    return None


def _page_h1_idx(lines: list[str]) -> int | None:
    """Return the line index of the page's top-level H1 heading before any excerpt/turn block."""
    in_fm = bool(lines and lines[0].strip() == "---")
    for idx, cur in enumerate(lines):
        if in_fm:
            if idx > 0 and cur.strip() == "---":
                in_fm = False
            continue
        if ASK_LINE.match(cur) or cur.startswith("## "):
            return None
        if cur.startswith("# ") and not cur.startswith("## "):
            return idx
    return None


def _attach_session_answer(path: Path, picked: list[tuple[int, str]], max_chars: int = 320) -> list[tuple[int, str]]:
    """Pair matched `session-excerpt` question lines with their immediate `**答**` opening paragraph."""
    if not picked:
        return picked
    try:
        raw = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return picked
    meta, _ = split_frontmatter(raw)
    if meta.get("type") != "session-excerpt" or is_secret_page(path.name, meta):
        return picked
    lines = raw.replace("\r\n", "\n").split("\n")
    h1_idx = _page_h1_idx(lines)
    out: dict[int, str] = {}
    for ln, text in picked:
        idx = ln - 1
        if not (0 <= idx < len(lines)):
            out.setdefault(ln, text)
            continue
        if ANSWER_LINE.match(lines[idx]):
            expanded = _extract_answer_block(lines, idx, max_chars)
            out[ln] = expanded or text
            continue
        out.setdefault(ln, text)
        if _find_ask_idx(lines, idx) is not None:
            for j in range(idx + 1, min(len(lines), idx + _TURN_SCAN_LIMIT + 1)):
                cur = lines[j]
                if ASK_LINE.match(cur) or cur.startswith(("## ", "---")) or (cur and not cur.startswith("  ")):
                    break
                if ANSWER_LINE.match(cur):
                    expanded = _extract_answer_block(lines, j, max_chars)
                    if expanded:
                        out[j + 1] = expanded
                    break
        elif h1_idx is not None and idx == h1_idx:
            h1_tok = set(tokens(lines[idx].lstrip("# ")))
            need = 2 if len(h1_tok) >= 2 else 1
            seen_ask = False
            for j in range(idx + 1, min(len(lines), idx + 200)):
                cur = lines[j]
                m = ASK_LINE.match(cur)
                if m:
                    if seen_ask:
                        break
                    ask_tok = set(tokens(m[2]))
                    if h1_tok and len(h1_tok & ask_tok) < need:
                        break
                    seen_ask = True
                    continue
                if seen_ask and ANSWER_LINE.match(cur):
                    expanded = _extract_answer_block(lines, j, max_chars)
                    if expanded:
                        out[j + 1] = expanded
                    break
    return sorted(out.items())


def hit_lines(vault: Path, hit: dict, qtok: list[str], k: int,
              span: tuple[int, int] | None = None) -> list[tuple[int, str]]:
    if quotes := hit.get("turn_quotes"):
        return quotes[:max(0, k)]
    picked = best_lines(vault / hit["rel"], qtok, k, span, hit.get("conflict_line"))
    return _attach_session_answer(vault / hit["rel"], picked)


def _scored_lines(path: Path, qtok: list[str], span: tuple[int, int] | None,
                  preferred: int | None) -> list[tuple[int, int, str]]:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    if is_secret_page(path.name, split_frontmatter(text)[0]):
        return []  # 机密页只给路径
    lines = text.splitlines()
    checked = None

    def score(indices):
        scored = []
        for i in indices:
            if i == checked:
                continue
            line = lines[i - 1]
            lt = set(tokens(line))
            n = sum(1 for t in qtok if t in lt)
            if n:
                scored.append((n, i, line.strip()))
        return scored

    if preferred is not None and 1 <= preferred <= len(lines):
        if scored := score((preferred,)):
            return scored
        checked = preferred
    if span and 0 < span[0] <= span[1]:
        start, end = min(span[0], len(lines) + 1), min(span[1], len(lines))
        scored = score(range(start, end + 1))
        return scored or score(chain(range(1, start), range(end + 1, len(lines) + 1)))
    return score(range(1, len(lines) + 1))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--vault", default=os.environ.get("OBSIDIAN_VAULT", ""))
    ap.add_argument("--query", default="")
    ap.add_argument("--scope", default="", help="vault-relative dir or file to restrict to")
    ap.add_argument("--limit", type=int, default=PAGES)
    ap.add_argument("--lines", type=int, default=1, help="best matching lines to show per hit")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--rebuild", action="store_true")
    ap.add_argument("--stats", action="store_true")
    args = ap.parse_args()
    if not args.vault:
        print("set LMEMORY_VAULT (or OBSIDIAN_VAULT) to your memory folder, or pass --vault", file=sys.stderr)
        return 2
    vault = Path(args.vault)
    db = cache_path(vault)
    if args.rebuild and db.exists():
        db.unlink()
    if args.stats or not args.query:
        con = connect(db)
        st = refresh(vault, con)
        tiers = dict(con.execute("SELECT tier, count(*) FROM docs GROUP BY tier").fetchall())
        built = (con.execute("SELECT v FROM meta WHERE k='built_at'").fetchone() or [""])[0]
        print(json.dumps({"cache": str(db), "built_at": built, "tiers": tiers, **st}, ensure_ascii=False))
        return 0
    res = recall(vault, args.query, args.scope, args.limit)
    if args.json:
        print(json.dumps(res, ensure_ascii=False))
        return 0
    strict = strict_on(vault)
    folded = strict and answer_state(res) == "related"
    print(state_line(vault, res, args.query, strict=strict))
    print(f"recall_confidence: {res.get('confidence', 'none')}")
    print(f"recall_margin: {res.get('margin', 0)}")
    print(f"recall_strong_terms: {res.get('strong', 0)}")
    if res.get("partial"):
        print(PARTIAL_NOTE)
    if res["hits"] and (note := unseen_note(vault, res, args.query)):
        print(note)
    if folded:
        print("recall: none (no page covers enough of the question; do not guess)")
        print(RELATED_PAGES[_note_lang(vault, args.query)].format(pages="; ".join(page_list(res))))
        print_kb(vault, res, args.query, 2)
        return 0
    if not res["hits"] or res.get("confidence") == "none":
        if res.get("asked_lead"):
            print(ASKED_NOTE.format(pages=res["asked"][0]))
        print("recall: none (no page covers enough of the question; do not guess)")
        print_kb(vault, res, args.query, 2)
        return 0
    print_extras(res, "conflict")
    print("recall:")
    for h in res["hits"]:
        flag = f" status={h['status']}" if h["status"] else ""
        flag += f" conflict={h['conflict']}" if h.get("conflict") else ""
        print(f"- {h['rel']} tier={h['tier']}{flag} score={h['score']}")
        if h.get("answer"):
            print(f"  answer (generated): {redact(h['answer'])}")
        if h["how"]:
            print(f"  how: {h['how']}")
        for ln, text in hit_lines(vault, h, res["query_tokens"], args.lines):
            print(f"  L{ln}: {text}")
    print_extras(res, "assoc")
    print_kb(vault, res, args.query)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
