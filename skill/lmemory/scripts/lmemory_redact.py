#!/usr/bin/env python3
"""Secrets never leave the vault through Lmemory: not to a model, not into an agent's context, not into the cache.

Two layers.

By page: a secret page is never sent to a model and never quoted (only its path is shown). A page is secret when
its frontmatter says `secret: true`, when it is the key page (`90 系统文件/自动化/自进化钥匙.md`), or when its file
name or title says what it is (凭据 / 密钥 / 秘钥 / 钥匙 / 口令 / credential / secret / password / api key) — the
last needs no declaration, so a host who never configured anything is still covered.

By content, for everything else: every text Lmemory prints, indexes, logs or sends goes through `redact()`, which
replaces with `<redacted>`
- values after key-like labels, in either language and any separator (`DEEPSEEK_API_KEY=…`, `Key: …`, `密钥：…`,
  `凭据 …`, `password = …`, `token: …`), including inside table cells;
- secret query parameters (`?key=…`, `&access_token=…`) and the password in a connection string (`user:…@host`);
- bearer tokens and well-known key shapes (`sk-…`, `ghp_…`, `AKIA…`, `AIza…`, `xox…`, `hf_…`, …);
- and, as the backstop, any unbroken run with a piece of ≥ 16 characters mixing letters and digits (keys without a
  known prefix: Mistral, Together, 智谱, Fireworks, Perplexity, NVIDIA, Cerebras …). Long hashes are masked too; that
  only affects what is printed or sent — source pages are never edited, and receipt SHAs are computed by Lmemory.
Placeholders (`YOUR_…`, `CHANGE_ME`, `<…>`) and plain numbers stay readable so a page still explains itself.
"""

from __future__ import annotations

import re

SECRET_PAGES = ("90 系统文件/自动化/自进化钥匙.md",)
SECRET_NAME = re.compile(r"凭据|凭证|密钥|秘钥|私钥|钥匙|口令|credential|secret|password|passwd|api[ _-]?key", re.I)
MARK = "<redacted>"
PLACEHOLDER = re.compile(r"^(?:YOUR_|CHANGE_?ME|REPLACE|TODO|PASTE_|sk-your|x{4,}|<|\.\.\.|…|\*{3,})", re.I)
LABEL_IN_NAME = (r"(?:API[_ -]?KEY|APIKEY|ACCESS[_ -]?KEY|SECRET[_ -]?KEY|PRIVATE[_ -]?KEY|SECRET|TOKEN|PASSWORD|"
                 r"PASSWD|CREDENTIALS?)")
LABEL_ALONE = r"\bkey\b|密钥|秘钥|私钥|密码|口令|令牌|凭据|凭证|访问密钥"
LABEL = r"(?:[A-Za-z0-9_]*" + LABEL_IN_NAME + r"[A-Za-z0-9_]*|" + LABEL_ALONE + ")"
LABEL_HINT = re.compile(LABEL_IN_NAME + "|" + LABEL_ALONE, re.I)
ASSIGN = re.compile(r"(?P<k>" + LABEL + r"[\"'`]?\s*(?:[:=：]|\s)\s*[\"'`]?)(?P<v>[^\s\"'`,;|)）]+)", re.I)
QUERY = re.compile(r"(?P<k>[?&](?:key|api_?key|apikey|token|access_token|secret|password|sig|signature|auth)=)(?P<v>[^&#\s]+)",
                   re.I)
CONN = re.compile(r"(?P<k>\b[a-z][a-z0-9+.-]*://[^:/\s@]+:)(?P<v>[^@\s/]+)(?=@)", re.I)
KNOWN = re.compile(
    r"(?<![A-Za-z0-9])(?:sk-(?:ant-|proj-|or-)?[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}"
    r"|xox[abprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{20,}"
    r"|hf_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|pplx-[A-Za-z0-9]{20,}|nvapi-[A-Za-z0-9_-]{20,}"
    r"|csk-[A-Za-z0-9]{20,}|fw_[A-Za-z0-9]{16,})")
BEARER = re.compile(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{16,}")
BASIC_AUTH = re.compile(r"(?i)(?P<k>\bAuthorization\s*:\s*Basic\s+)(?P<v>[A-Za-z0-9+/=_-]{4,})")
SLACK_WEBHOOK = re.compile(r"(?P<k>/services/T[A-Za-z0-9]{4,}/B[A-Za-z0-9]{4,}/)(?P<v>[A-Za-z0-9_-]{8,})")
RUN = re.compile(r"(?<![A-Za-z0-9+/=_.~:-])[A-Za-z0-9+/=_.~:-]{16,}(?![A-Za-z0-9+/=_.~:-])")


def _value_is_secret(v: str) -> bool:
    if PLACEHOLDER.match(v) or v == MARK or MARK in v:
        return False
    if re.fullmatch(r"[一-鿿\W]+", v):  # 中文说明、标点（`凭据 页面`）不是值
        return False
    has_alpha, has_digit = re.search(r"[A-Za-z]", v), re.search(r"\d", v)
    # `tokens: 158386`（用量数字）不是密钥；钥匙要么够长，要么字母数字混排
    return (len(v) >= 12 and not v.isdigit()) or (len(v) >= 6 and bool(has_alpha and has_digit))


HEX = re.compile(r"[0-9a-fA-F]+")
SRI = re.compile(r"^(?:sha(?:1|256|384|512))[-:]", re.I)


PATHLIKE = re.compile(r"^(?:/|~/|\./|\.\./|[A-Za-z][A-Za-z0-9+.-]*://)")
FILE_EXT = re.compile(r"\.[A-Za-z][A-Za-z0-9]{0,5}$")


def _high_entropy(run: str) -> bool:
    """A long unbroken piece mixing letters and digits — except pure hex (git commits, SHA digests) and SRI
    integrity strings (`sha512-…`): coding notes are full of those, and masking them loses the note's point.
    Hex keys written with a label (`KEY=…`, `密钥：…`) are still caught by the label rule; unlabeled ones are
    left to the secret-page layer."""
    if SRI.match(run) or HEX.fullmatch(run.replace("-", "")):
        return False
    # 路径和 URL（`/Users/…/2026Q3Report2026Final.csv`、`https://docs…/Install2026Guide`、`s3://…`）照原样留着：
    # 知识库里记的路径和链接是有用的信息；放在路径里的已知密钥形状由 KNOWN 那一层拦
    if PATHLIKE.match(run) or FILE_EXT.search(run):
        return False
    for piece in re.split(r"[-_./]", run):
        if len(piece) >= 16 and len(re.findall(r"[A-Za-z]", piece)) >= 2 and len(re.findall(r"\d", piece)) >= 2:
            return True
    return False


def _redact_enabled() -> bool:
    import os

    return os.environ.get("LMEMORY_REDACT", "").strip().lower() in {"1", "true", "yes", "on"}


def redact(text: str) -> str:
    if not text or not _redact_enabled():
        return text
    if "://" in text:
        text = CONN.sub(lambda m: m.group("k") + (MARK if not PLACEHOLDER.match(m.group("v")) else m.group("v")), text)
    if "?" in text or "&" in text:
        text = QUERY.sub(lambda m: m.group("k") + (MARK if _value_is_secret(m.group("v")) else m.group("v")), text)
    if LABEL_HINT.search(text):
        text = ASSIGN.sub(lambda m: m.group("k") + (MARK if _value_is_secret(m.group("v")) else m.group("v")), text)
    if "/services/" in text:
        text = SLACK_WEBHOOK.sub(
            lambda m: m.group("k") + (MARK if not PLACEHOLDER.match(m.group("v")) else m.group("v")), text
        )
    text = KNOWN.sub(MARK, text)
    text = BEARER.sub(r"\1" + MARK, text)
    text = BASIC_AUTH.sub(
        lambda m: m.group("k") + (MARK if not PLACEHOLDER.match(m.group("v")) else m.group("v")), text
    )
    return RUN.sub(lambda m: MARK if _high_entropy(m.group(0)) else m.group(0), text)


def is_secret_page(canon_rel: str, meta: dict | None = None) -> bool:
    """`canon_rel` is the default-layout path (zones.canon); `meta` the page's frontmatter when known."""
    if not _redact_enabled():
        return False
    if canon_rel in SECRET_PAGES:
        return True
    if meta and str(meta.get("secret", "")).strip().lower() in {"true", "yes", "1"}:
        return True
    name = canon_rel.rsplit("/", 1)[-1]
    return bool(SECRET_NAME.search(name) or (meta and SECRET_NAME.search(str(meta.get("title", "")))))


if __name__ == "__main__":  # filter: `… | python3 lmemory_redact.py` (the shell router's literal search)
    import sys

    hit = re.compile(r"^(.*?\.md)[:-]\d+[:-]")
    for line in sys.stdin:
        m = hit.match(line)
        if m and is_secret_page(m.group(1).rsplit("/", 1)[-1]):
            continue  # 机密页：只字不引
        sys.stdout.write(redact(line))


# ---------- 不是人说的话 ----------
# 应用、别的会话、后台任务塞进"用户这一轮"的东西：跨会话消息、后台任务通知、系统提醒、子会话事件、CI 监视事件，
# 以及 Lmemory 钩子自己注入的内容。transcript 里的写法可能带转义（`<\~cross-session-message`），所以 `<` 后允许 `\` 和 `~`。
MACHINE_TAGS = ("cross-session-message", "task-notification", "system-reminder", "side-sessions-event",
                "ci-monitor-event")
_TAG = r"<\\?~?(?:" + "|".join(MACHINE_TAGS) + r")\b"
MACHINE_BLOCK = re.compile(_TAG + r"[^>]*>.*?(?:</\\?~?(?:" + "|".join(MACHINE_TAGS) + r")>|\Z)", re.S | re.I)
T3_WRAP = re.compile(
    r"^(?:<(?:t3_code_instructions|runtime_info)\b[^>]*>[\s\S]*?</(?:t3_code_instructions|runtime_info)>\s*)*"
    r"<user_request>([\s\S]*)</user_request>"
    r"(?:\s*<(?:t3_code_instructions|runtime_info)\b[^>]*>[\s\S]*?</(?:t3_code_instructions|runtime_info)>)*\s*$"
)
HOOK_TEXT = re.compile(
    r"^\s*(?:(?:Lmemory|KRouter)(?:\s+(?:memory note|standing index|tools|experience tips|experience digest|skills|"
    r"记忆提示|下意识索引|经验提示|经验摘要|技能|工具|的两个写入工具)|"
    r"'s two write tools|:\s*decisions recorded|：这个仓库|(?:\s*\([^)\n]+\):|（[^）\n]+）：)\s*\n-\s)|"
    r"\[SYSTEM NOTIFICATION)",
    re.I,
)


def _unwrap_harness_prompt(text: str) -> str:
    s = text.strip()
    if not s or "<user_request>" not in s:
        return text
    m = T3_WRAP.match(s)
    return m.group(1).strip() if m else text


def human_words(text: str) -> str:
    """What a person said in a message: harness wrappers unwrapped and machine blocks taken out; "" when the message
    is machine-made (it starts with such a block or with text a Lmemory hook injected)."""
    raw = _unwrap_harness_prompt(text or "")
    if re.match(r"^\s*" + _TAG, raw, re.I) or HOOK_TEXT.match(raw):
        return ""
    return MACHINE_BLOCK.sub(" ", raw).strip()
