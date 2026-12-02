"""A question you asked before, recorded with no answer, is not evidence the next time you ask it.

Found on the maintainer's own vault (not a registered set): asked once, the session was imported as an excerpt page
whose only matching line was the question itself; asked again, that page came back `medium`. Now such a page is left
out, and when nothing else covers the question the receipt says `recall: none` and that it was asked before. A page
where you stated something, or where the answer has the content, still counts."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "skill/lmemory/scripts"
IMPORT = SCRIPTS / "import_sessions.py"
ROUTE = SCRIPTS / "route_knowledge.py"


def _ts(days_ago: int, hour: int) -> str:
    day = datetime.now().astimezone() - timedelta(days=days_ago)
    return day.replace(hour=hour, minute=5, second=0, microsecond=0).astimezone(timezone.utc).isoformat()


def _session(root: Path, sid: str, turns: list[tuple[str, str]]) -> None:
    rows = []
    for n, (ask, answer) in enumerate(turns):
        ts = _ts(2, 10 + n)
        rows.append({"type": "user", "cwd": "/work/demo", "timestamp": ts, "origin": {"kind": "human"},
                     "message": {"role": "user", "content": ask}})
        rows.append({"type": "assistant", "timestamp": ts, "message": {"content": [{"type": "text", "text": answer}]}})
    path = root / "-work-demo" / f"{sid}.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")


def _vault(tmp_path: Path, template: str, sessions: dict[str, list[tuple[str, str]]]) -> tuple[Path, dict]:
    vault = tmp_path / "vault"
    if template == "en":
        sys.path.insert(0, str(SCRIPTS))
        import zones

        zones.lay_out(REPO / "template", vault, alias_sample=SCRIPTS / "canonical_sources.psv")
    else:
        shutil.copytree(REPO / "template-zh", vault)
    claude = tmp_path / "claude"
    for sid, turns in sessions.items():
        _session(claude, sid, turns)
    env = {**os.environ, "OBSIDIAN_VAULT": str(vault), "LMEMORY_CLAUDE_PROJECTS": str(claude),
           "LMEMORY_CODEX_SESSIONS": str(tmp_path / "codex"), "LMEMORY_CURSOR_PROJECTS": str(tmp_path / "cursor"),
           "LMEMORY_STATE_DIR": str(tmp_path / "state"), "LMEMORY_CACHE_DIR": str(tmp_path / "cache"),
           "LMEMORY_NO_QUERY_LOG": "1"}
    for k in [k for k in env if k.endswith("_API_KEY")]:
        env.pop(k)
    res = subprocess.run([sys.executable, str(IMPORT), "--days", "7"], env=env, capture_output=True, text=True,
                         timeout=120)
    assert res.returncode == 0, res.stderr
    return vault, env


def _ask(env: dict, q: str) -> str:
    return subprocess.run([sys.executable, str(ROUTE), "search", q], env=env, capture_output=True, text=True,
                          timeout=60).stdout


@pytest.mark.parametrize("lang,q,answer", [
    ("en", "What is the production database password of the billing service?",
     "The vault has nothing on that; recall: none."),
    ("zh", "账单服务的生产数据库密码是什么？", "库里没有这方面的记录。"),
])
def test_your_own_earlier_question_is_not_an_answer(tmp_path, lang, q, answer):
    vault, env = _vault(tmp_path, lang, {"aaaa1111-asked": [(f"look it up: {q}" if lang == "en" else f"用 lmemory 查一下：{q}",
                                                              answer)]})
    out = _ask(env, q)
    assert "recall: none" in out, out
    assert "recall_note: you asked this before" in out and "aaaa1111" in out, out
    assert "\nrecall:\n" not in out  # no page offered as an answer


def test_an_answer_that_has_the_content_still_counts(tmp_path):
    q = "Which port does the billing service listen on?"
    vault, env = _vault(tmp_path, "en", {"bbbb2222-answered": [(q, "The billing service listens on port 8443, set in deploy/billing.yaml.")]})
    out = _ask(env, q)
    assert "\nrecall:\n" in out and "bbbb2222" in out.split("\nrecall:\n", 1)[1], out
    assert "you asked this before" not in out


def test_substantive_answer_without_question_tokens_not_misclassified(tmp_path):
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "skill/lmemory/scripts"))
    import recall_index as r

    # Regression for Q0711 / Q1612 / Q0994: screenshot asks or prompt-distillation outputs often have
    # zero token overlap with the question while still containing a full non-refusal reply.
    q_shot = "线上点击确认并上传为什么报错？"
    ans_shot = (
        "德远首页的新闻链接和配图已经更新，静态快照版本不一致导致拦截，请在任务管理重新执行即可恢复正常。"
    )
    assert not (set(r.tokens(q_shot)) & set(r.tokens(ans_shot)))
    q_prompt = "请帮我优化这段提示词规则让效果更稳"
    ans_prompt = (
        "- 生成 Markdown 时保留官网公开视频播放地址。\n"
        "  - 分镜时长控制在四秒以内并避免画面闪烁。"
    )
    assert not (set(r.tokens(q_prompt)) & set(r.tokens(ans_prompt)))
    vault, env = _vault(tmp_path, "zh", {
        "01a20660-q0711": [(q_shot, ans_shot)],
        "01a22a3f-q1612": [(q_prompt, ans_prompt)],
        "dddd4444-short": [("生产数据库用什么引擎？", "PostgreSQL 16")],
    })
    out_shot = _ask(env, q_shot)
    assert "\nrecall:\n" in out_shot and "01a20660" in out_shot.split("\nrecall:\n", 1)[1], out_shot
    assert "you asked this before" not in out_shot
    assert "**答**：德远首页" in out_shot, out_shot

    out_prompt = _ask(env, q_prompt)
    assert "\nrecall:\n" in out_prompt and "01a22a3f" in out_prompt.split("\nrecall:\n", 1)[1], out_prompt
    assert "you asked this before" not in out_prompt
    assert "**答**：- 生成 Markdown" in out_prompt, out_prompt

    out_short = _ask(env, "生产数据库用什么引擎？")
    assert "\nrecall:\n" in out_short and "dddd4444" in out_short.split("\nrecall:\n", 1)[1], out_short
    assert "you asked this before" not in out_short


def test_long_technical_answer_mentioning_not_found_or_does_not_have_still_counts(tmp_path):
    q = "Why did the deployment cache rebuild fail on staging?"
    ans = (
        "Because the worker skipped symlinks when scanning `/var/cache/builds`: it logged找不到旧索引分片 "
        "on cold start and fell back to rebuilding from `/etc/service/manifest.json`, which fixed the "
        "manifest checksum mismatch across all three staging nodes without manual intervention."
    )
    q_short_tech = "Why does billing proxy listen on port 8080?"
    ans_short_tech = "Because config.json does not have a port field, it defaults to 8080."
    vault, env = _vault(tmp_path, "en", {
        "cccc3333-tech": [(q, ans)],
        "eeee5555-shorttech": [(q_short_tech, ans_short_tech)],
    })
    out = _ask(env, q)
    assert "\nrecall:\n" in out and "cccc3333" in out.split("\nrecall:\n", 1)[1], out
    assert "you asked this before" not in out

    out2 = _ask(env, q_short_tech)
    assert "\nrecall:\n" in out2 and "eeee5555" in out2.split("\nrecall:\n", 1)[1], out2
    assert "you asked this before" not in out2


def test_compound_db_and_cross_clause_in_memory_not_rejected(tmp_path):
    q_db = "为什么生产订单写入一直锁表？"
    ans_db = (
        "因为当前版本的数据库没有开启 WAL 模式，高并发写入会阻塞读请求，"
        "建议执行 PRAGMA journal_mode=WAL 并把 busy_timeout 调成 5000ms。"
    )
    q_mem = "Why did the worker fail to spot the stale gateway token?"
    ans_mem = (
        "We could not find the stale token in Redis at first because the gateway only cached "
        "session state in memory on each worker pod; switching to Redis cluster fixed it."
    )
    vault, env = _vault(tmp_path, "zh", {
        "gggg7777-dbwal": [(q_db, ans_db)],
        "hhhh8888-inmem": [(q_mem, ans_mem)],
    })
    out_db = _ask(env, q_db)
    assert "\nrecall:\n" in out_db and "gggg7777" in out_db.split("\nrecall:\n", 1)[1], out_db
    assert "you asked this before" not in out_db

    out_mem = _ask(env, q_mem)
    assert "\nrecall:\n" in out_mem and "hhhh8888" in out_mem.split("\nrecall:\n", 1)[1], out_mem
    assert "you asked this before" not in out_mem


@pytest.mark.parametrize("refusal", [
    "记忆里没有这件事。",
    "记忆里没有这件事：`团队手册/权限申请.md` 讲的是申请流程，所以这个问题我这边答不了。",
    "Your memory does not have anything about the billing production database password. I checked the recent session excerpts and config pages, and none of them mention credentials for billing.",
    "I checked your Lmemory vault for the billing service production database password, and there is no record in the vault or recent logs. Please check your secret manager instead.",
    "Your memory has no direct answer to this; I checked the related deployment pages and none of them mention the billing production database password.",
    "I don't know the billing production database password.",
    "I checked the deployment notes, billing service docs, system runbooks, environment manifests, and all recent session excerpts across every workspace folder, and nothing anywhere mentions the billing service production database password at all. recall: none.",
])
def test_real_lmemory_refusal_variants_still_rejected(tmp_path, refusal):
    q = "What is the billing production database password?"
    vault, env = _vault(tmp_path, "en", {"ffff6666-refuse": [(q, refusal)]})
    out = _ask(env, q)
    assert "recall: none" in out, out
    assert "recall_note: you asked this before" in out and "ffff6666" in out, out


def test_what_you_stated_yourself_still_counts(tmp_path):
    vault, env = _vault(tmp_path, "en", {"cccc3333-stated": [
        ("From now on the billing service deploys from the release branch only.", "Noted.")]})
    out = _ask(env, "Which branch does the billing service deploy from?")
    assert "\nrecall:\n" in out and "cccc3333" in out.split("\nrecall:\n", 1)[1], out
    assert "you asked this before" not in out


def test_a_manual_distill_with_no_model_lane_says_so_and_exits_normally(tmp_path):
    """The backfill's third step on a machine with no key and no logged-in CLI: one clear line, the excerpts written,
    exit 0 (it used to fail once per session)."""
    vault, env = _vault(tmp_path, "en", {"eeee5555-port": [("Which port does the api use?", "Port 8443."),
                                                           ("And the health check?", "GET /health returns 200.")]})
    env = {k: v for k, v in env.items() if not k.endswith("_API_KEY")}
    env.update({"PATH": "/usr/bin:/bin", "LMEMORY_KEYS_ENV": str(tmp_path / "no-keys.env"), "HOME": str(tmp_path / "h"),
                "USERPROFILE": str(tmp_path / "h")})
    env.pop("LMEMORY_LEARN_CLI", None)
    res = subprocess.run([sys.executable, str(IMPORT), "--days", "3650", "--distill", "--distill-max", "40"], env=env,
                         capture_output=True, text=True, timeout=120)
    assert res.returncode == 0, res.stderr
    assert res.stderr.count("distill skipped: no model lane") == 1, res.stderr
    row = json.loads([ln for ln in res.stdout.splitlines() if ln.startswith("{")][-1])
    assert row["pages"] == 1 and row["distilled"] == 0 and row["distill_failed"] == 0 and row["distill_skipped"]
