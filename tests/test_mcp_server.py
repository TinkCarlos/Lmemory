"""The MCP server speaks JSON-RPC over stdio and finds the vault the installer recorded, with no env var."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "skill/lmemory/scripts"


def _talk(env: dict, *msgs: dict) -> list[dict]:
    data = "\n".join(json.dumps(m, ensure_ascii=False) for m in msgs) + "\n"
    res = subprocess.run([sys.executable, str(SCRIPTS / "mcp_server.py")], input=data, env=env,
                         capture_output=True, text=True, timeout=120)
    assert res.returncode == 0, res.stderr
    return [json.loads(line) for line in res.stdout.splitlines() if line.strip()]


def test_initialize_list_and_ask(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    vault_file = tmp_path / "config/lmemory/vault"
    vault_file.parent.mkdir(parents=True)
    vault_file.write_text(str(vault) + "\n", encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if k != "OBSIDIAN_VAULT"}
    env.update({"LMEMORY_VAULT_FILE": str(vault_file), "LMEMORY_NO_QUERY_LOG": "1", "LMEMORY_CACHE_DIR": str(tmp_path / "c")})
    replies = _talk(env,
                    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                    {"jsonrpc": "2.0", "method": "notifications/initialized"},
                    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
                    {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                     "params": {"name": "lmemory_ask", "arguments": {"query": "Agent second brain"}}},
                    {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                     "params": {"name": "lmemory_ask", "arguments": {"query": "x", "route": "rm -rf"}}},
                    {"jsonrpc": "2.0", "id": 5, "method": "nope"})
    assert [r["id"] for r in replies] == [1, 2, 3, 4, 5]  # 通知不回
    assert replies[0]["result"]["protocolVersion"] == "2025-06-18" and "recall: none" in replies[0]["result"]["instructions"]
    assert {t["name"] for t in replies[1]["result"]["tools"]} == {"lmemory_ask", "lmemory_status", "lmemory_note", "lmemory_correct", "lmemory_learn"}
    assert len(replies[0]["result"]["instructions"]) + len(json.dumps(replies[1]["result"]["tools"])) <= 1500
    ask = replies[2]["result"]
    assert ask["isError"] is False and "memory:" in ask["content"][0]["text"]
    assert "Agent第二大脑.md" in ask["content"][0]["text"] and "receipt_version:" not in ask["content"][0]["text"]
    assert replies[3]["result"]["isError"] is True
    assert replies[4]["error"]["code"] == -32601

    legacy = _talk({**env, "LMEMORY_COMPACT": "0", "LMEMORY_FULL_SCHEMA": "1"},
                   {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                   {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
                   {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                    "params": {"name": "lmemory_ask", "arguments": {"query": "Agent second brain"}}})
    assert len(legacy[0]["result"]["instructions"]) + len(json.dumps(legacy[1]["result"]["tools"])) > 5000
    assert "receipt_version:" in legacy[2]["result"]["content"][0]["text"]


def test_no_vault_is_said_plainly(tmp_path):
    env = {k: v for k, v in os.environ.items() if k != "OBSIDIAN_VAULT"}
    env["LMEMORY_VAULT_FILE"] = str(tmp_path / "missing")
    replies = _talk(env, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": "lmemory_status", "arguments": {}}})
    res = replies[0]["result"]
    assert res["isError"] is True and "one-line install" in res["content"][0]["text"]


def test_router_scripts_find_the_recorded_vault(tmp_path):
    vault = tmp_path / "v"
    shutil.copytree(REPO / "template", vault)
    vf = tmp_path / "vault-file"
    vf.write_text(str(vault) + "\n", encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if k != "OBSIDIAN_VAULT"}
    env.update({"LMEMORY_VAULT_FILE": str(vf), "LMEMORY_NO_QUERY_LOG": "1"})
    for argv in ([sys.executable, str(SCRIPTS / "route_knowledge.py"), "status"],
                 *([["/bin/sh", str(SCRIPTS / "route_knowledge.sh"), "status"]] if os.name != "nt" else [])):
        res = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=120)
        assert res.returncode == 0 and "route: status" in res.stdout, res.stderr


def test_note_writes_a_line_the_ledger_and_one_commit(tmp_path):
    if not shutil.which("git"):
        import pytest
        pytest.skip("git not installed")
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    for args in (["init", "-q"], ["add", "-A"], ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]):
        subprocess.run(["git", "-C", str(vault), *args], check=True, capture_output=True)
    env = {k: v for k, v in os.environ.items() if k != "OBSIDIAN_VAULT"}
    env.update({"OBSIDIAN_VAULT": str(vault), "LMEMORY_NO_QUERY_LOG": "1", "LMEMORY_CACHE_DIR": str(tmp_path / "c")})
    key = "sk-" + "Abc123XyZ" * 4
    replies = _talk(env,
                    {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                     "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "test-client"}}},
                    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
                    {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                     "params": {"name": "lmemory_note", "arguments": {"text": f"发版只从 main 打 tag，密钥 {key} 不进库",
                                                                       "kind": "decision"}}},
                    {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                     "params": {"name": "lmemory_note", "arguments": {"text": "x" * 501}}},
                    {"jsonrpc": "2.0", "id": 5, "method": "tools/call",
                     "params": {"name": "lmemory_note", "arguments": {"text": "ok", "kind": "rule"}}})
    assert "lmemory_note" in {t["name"] for t in replies[1]["result"]["tools"]}
    done = replies[2]["result"]
    assert done["isError"] is False and "noted: 05 时间日志/会话摘录/" in done["content"][0]["text"]
    assert "undo: " in done["content"][0]["text"] and "--undo " in done["content"][0]["text"]
    page = next((vault / "05 时间日志/会话摘录").glob("*｜agent 记下.md")).read_text(encoding="utf-8")
    assert "[决定] 发版只从 main 打 tag" in page and "来自 MCP（test-client）" in page and key not in page
    assert "status: provisional" in page  # 线索，不是规则页
    ledger = (vault / "90 系统文件/自动化/记忆变更记录.md").read_text(encoding="utf-8")
    assert "MCP 记下（test-client）" in ledger
    log = subprocess.run(["git", "-C", str(vault), "log", "--format=%s"], capture_output=True, text=True).stdout
    assert "MCP 记下 1 条" in log
    assert replies[3]["result"]["isError"] is True and replies[4]["result"]["isError"] is True


def test_http_server_is_read_only_unless_asked(tmp_path):
    sys.path.insert(0, str(SCRIPTS))
    import mcp_server as m
    saved = m.WRITE
    try:
        m.WRITE = False  # what main() sets for --http without --allow-write
        names = {t["name"] for t in m.handle({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})["result"]["tools"]}
        assert names == {"lmemory_ask", "lmemory_status"}
        res = m.call("lmemory_note", {"text": "x"})
        assert res["isError"] is True and "unknown tool" in res["content"][0]["text"]
    finally:
        m.WRITE = saved


def test_serve_stdio_survives_internal_error_and_non_dict_arguments(monkeypatch):
    import io

    sys.path.insert(0, str(SCRIPTS))
    import mcp_server as m

    orig_call = m.call

    def flaky_call(name, args):
        if name == "boom":
            raise RuntimeError("transient lock failure")
        return orig_call(name, args)

    monkeypatch.setattr(m, "call", flaky_call)
    msgs = [
        {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "lmemory_ask", "arguments": "not-a-dict"}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "boom", "arguments": {}}},
        {"jsonrpc": "2.0", "id": 3, "method": "ping"},
    ]
    stdin = io.StringIO("\n".join(json.dumps(x) for x in msgs) + "\n")
    stdout = io.StringIO()
    monkeypatch.setattr(sys, "stdin", stdin)
    monkeypatch.setattr(sys, "stdout", stdout)
    assert m.serve_stdio() == 0
    replies = [json.loads(line) for line in stdout.getvalue().splitlines() if line.strip()]
    assert len(replies) == 3
    assert replies[0]["id"] == 1 and replies[0]["result"]["isError"] is True
    assert replies[1]["id"] == 2 and replies[1]["error"]["code"] == -32603
    assert replies[2]["id"] == 3 and replies[2]["result"] == {}


def test_compact_ask_refuses_without_md_search_and_dated_history_falls_back(tmp_path, monkeypatch):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    (vault / "02 经验与方法/发版流程.md").write_text(
        "---\ntitle: 发版流程\nstatus: active\nhow: 发版只从 main 打 tag。\n---\n\n# 发版流程\n\n- 发版只从 main 打 tag。\n",
        encoding="utf-8",
    )
    (vault / "05 时间日志/每日待办.md").write_text(
        "\n".join(f"- [ ] 待办事项 {i}：量子火锅的记录" for i in range(30)) + "\n",
        encoding="utf-8",
    )
    env = {**os.environ, "OBSIDIAN_VAULT": str(vault), "LMEMORY_NO_QUERY_LOG": "1", "LMEMORY_CACHE_DIR": str(tmp_path / "c")}
    res = subprocess.run([sys.executable, str(SCRIPTS / "route_knowledge.py"), "--compact", "search", "咖啡机怎么除垢"],
                         env=env, capture_output=True, text=True, timeout=120)
    assert res.returncode == 0
    assert res.stdout.strip() == "memory: none\nrecall: none"

    # Prove md_search is never invoked in compact mode even when recall refuses
    sys.path.insert(0, str(SCRIPTS))
    import route_knowledge as rk
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "c"))
    monkeypatch.setenv("LMEMORY_NO_QUERY_LOG", "1")
    monkeypatch.setattr(rk, "md_search", lambda *a, **k: (_ for _ in ()).throw(AssertionError("md_search ran in compact mode")))
    rk.bounded_search(vault, vault, vault / "90 系统文件/canonical_sources.psv", "search", "咖啡机怎么除垢", compact=True)

    # Dated-history-not-found must still fall back to normal recall instead of dead-ending
    hist = subprocess.run(
        [sys.executable, str(SCRIPTS / "route_knowledge.py"), "--compact", "search", "2026-11-01 发版怎么说「不存在的原话引号」"],
        env=env, capture_output=True, text=True, timeout=120,
    )
    assert hist.returncode == 0 and "发版流程.md" in hist.stdout


def test_skill_enforces_may_write_and_learn_includes_help_on_validation_error(tmp_path, monkeypatch):
    import experience
    import skills as sk

    sys.path.insert(0, str(SCRIPTS))
    import mcp_server as m

    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    folder = vault / sk.FOLDER
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "技能｜核对配置.md").write_text(
        f"---\ntitle: \"技能｜核对配置\"\ntype: {sk.TYPE}\nstatus: active\nskill_id: S99\n"
        "use_when: \"配置不生效时\"\ncards: C01\ndrafted: 2026-10-01\n---\n\n# 技能｜核对配置\n\n## 做法\n\n1. 先看配置路径\n",
        encoding="utf-8",
    )
    monkeypatch.setenv("OBSIDIAN_VAULT", str(vault))
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "c"))
    monkeypatch.setattr(m, "WRITE", True)
    # read role must NOT record fetched into experience.USES
    m._ctx.role, m._ctx.who, m._ctx.auth = "read", "carol", "user"
    try:
        text, err = m.skill({"id": "S99"})
        assert not err and "先看配置路径" in text
        assert not (vault / experience.USES).exists()
        # write role records fetched with actor()
        m._ctx.role, m._ctx.who = "write", "alice"
        text, err = m.skill({"id": "S99"})
        assert not err
        uses = (vault / experience.USES).read_text(encoding="utf-8")
        assert '"kind": "fetched"' in uses and "alice" in uses
    finally:
        m._ctx.role = m._ctx.who = m._ctx.auth = None

    # validation error on lmemory_learn includes experience.LEARN_HELP
    msg, err = m.learn({"situation": "something broke"})
    assert err and experience.LEARN_HELP in msg


def test_pool_mark_stale_and_worker_ask_atomic_snapshot(monkeypatch):
    import threading
    sys.path.insert(0, str(SCRIPTS))
    import mcp_server as m

    pool = m.Pool("/tmp/fake-vault", 1)

    class FakeWorker:
        def __init__(self, _v):
            self.stale = False
            self.touched = set()
            self.reqs = []

        def alive(self):
            return True

        def ask(self, argv, env, timeout, stale=None, touched=None):
            # Simulate mark_stale racing AFTER Pool.ask cleared w.stale/w.touched under lock
            pool.mark_stale(["/tmp/fake-vault/new.md"])
            self.reqs.append((stale, touched))
            return {"code": 0, "out": "ok", "err": ""}

    monkeypatch.setattr(m, "Worker", FakeWorker)
    res1 = pool.ask(["search", "q1"], {})
    assert res1["out"] == "ok"
    w = pool.started[0]
    assert w.reqs[0] == (False, [])
    # The racing mark_stale MUST NOT be lost by Worker.ask overwriting self.stale/self.touched
    assert w.stale is True and w.touched == {"/tmp/fake-vault/new.md"}
    res2 = pool.ask(["search", "q2"], {})
    assert res2["out"] == "ok" and w.reqs[1] == (True, ["/tmp/fake-vault/new.md"])
