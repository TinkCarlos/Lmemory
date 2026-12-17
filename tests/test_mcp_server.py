"""The MCP server speaks JSON-RPC over stdio/HTTP and finds the vault the installer recorded."""

from __future__ import annotations

import contextlib
import hashlib
import http.client
import json
import os
import shutil
import subprocess
import sys
import threading
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "skill/lmemory/scripts"


def _isolated_env(cache_dir: Path, **extra: str) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in ("OBSIDIAN_VAULT", "LMEMORY_VAULT")}
    env.update({"LMEMORY_NO_QUERY_LOG": "1", "LMEMORY_CACHE_DIR": str(cache_dir), **extra})
    return env


def _talk(env: dict, *msgs: dict) -> list[dict]:
    data = "\n".join(json.dumps(m, ensure_ascii=False) for m in msgs) + "\n"
    res = subprocess.run([sys.executable, str(SCRIPTS / "mcp_server.py")], input=data, env=env,
                         capture_output=True, text=True, timeout=120)
    assert res.returncode == 0, res.stderr
    return [json.loads(line) for line in res.stdout.splitlines() if line.strip()]


@contextlib.contextmanager
def _http_mcp(vault: Path, *extra_args: str, env: dict | None = None):
    run_env = dict(env) if env is not None else _isolated_env(vault.parent / "_http_cache")
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPTS / "mcp_server.py"), "--vault", str(vault), "--http", "127.0.0.1:0", *extra_args],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, env=run_env,
    )
    try:
        port = None
        seen: list[str] = []
        assert proc.stderr is not None
        timer = threading.Timer(15.0, proc.kill)
        timer.start()
        try:
            for line in proc.stderr:
                seen.append(line.rstrip())
                try:
                    banner = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if "listening" in banner:
                    port = int(banner["listening"].rsplit(":", 1)[1].split("/")[0])
                    break
        finally:
            timer.cancel()
        assert port is not None, "mcp --http did not emit listening banner:\n" + "\n".join(seen)

        def post(msg: dict, token: str | None = None) -> tuple[int, dict]:
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = f"Bearer {token}"
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
            try:
                conn.request("POST", "/mcp", body=json.dumps(msg, ensure_ascii=False).encode("utf-8"), headers=headers)
                resp = conn.getresponse()
                return resp.status, json.loads(resp.read().decode("utf-8"))
            finally:
                conn.close()

        yield post
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
        if proc.stderr is not None:
            proc.stderr.close()


def test_initialize_list_and_ask(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    vault_file = tmp_path / "config/lmemory/vault"
    vault_file.parent.mkdir(parents=True)
    vault_file.write_text(str(vault) + "\n", encoding="utf-8")
    env = _isolated_env(tmp_path / "c", LMEMORY_VAULT_FILE=str(vault_file))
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
    assert replies[0]["result"]["protocolVersion"] == "2025-06-18" and "direct|related|none" in replies[0]["result"]["instructions"]
    assert {t["name"] for t in replies[1]["result"]["tools"]} == {"lmemory_ask", "lmemory_status", "lmemory_note", "lmemory_correct", "lmemory_learn"}
    compact_len = len(replies[0]["result"]["instructions"]) + len(json.dumps(replies[1]["result"]["tools"]))
    assert compact_len <= 1500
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
    full_len = len(legacy[0]["result"]["instructions"]) + len(json.dumps(legacy[1]["result"]["tools"]))
    assert full_len > compact_len and full_len > 2000
    assert "receipt_version:" in legacy[2]["result"]["content"][0]["text"]


def test_local_delta_roundtrip_reset_and_http_isolation(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(REPO / "sdk"))
    from lmemory.delta import CitationView, DeltaSession

    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    env = _isolated_env(tmp_path / "cache", LMEMORY_VAULT=str(vault), LMEMORY_EMBED="0")
    query = "Agent second brain"
    args = {"name": "lmemory_ask", "arguments": {"route": "search", "query": query}}
    req = {"jsonrpc": "2.0", "id": 1, "method": "tools/call"}
    with subprocess.Popen([sys.executable, str(SCRIPTS / "mcp_server.py")], env=env, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        calls = []

        def send(params):
            calls.append(params)
            proc.stdin.write(json.dumps(dict(req, params=params)) + "\n")
            proc.stdin.flush()
            result = json.loads(proc.stdout.readline())["result"]
            assert not result["isError"]
            return result["content"][0]["text"]

        plain = send(args)
        client = DeltaSession(vault)
        assert client.ask(send, query, route="search") == plain
        assert client.stats["paths"] and not client.stats["fallbacks"]
        assert client.ask(send, query, route="search") == plain
        assert client.stats["reused"] and not client.stats["fallbacks"]
        assert CitationView(plain).restore() == plain
        # Only caller utterances may seed a follow-up. Neither the conversation key nor the reply goes on the wire.
        client.ask(send, query + " 2026-11-01", conversation_id="dated", project="PlanOps")
        client.ask(send, "What about that?", conversation_id="dated")
        assert calls[-1]["_meta"]["lmemory/day"] == "2026-11-01"
        client.reset_dialogue()
        client.ask(send, "What about that?", conversation_id="dated")
        assert "lmemory/day" not in calls[-1]["_meta"] and "lmemory/after" not in calls[-1]["_meta"]
        client.ask(send, query, conversation_id="first", project="PlanOps")
        client.ask(send, "What about it?", conversation_id="first")
        assert calls[-1]["arguments"] == {"route": "evidence", "query": "What about it?", "project": "PlanOps"}
        assert calls[-1]["_meta"] == {"lmemory/delta": 1, "lmemory/after": hashlib.sha256(query.encode()).hexdigest()}
        client.ask(send, query, conversation_id="first", project="PlanOps")
        client.ask(send, "What about it?", conversation_id="second")
        assert "project" not in calls[-1]["arguments"] and "lmemory/after" not in calls[-1]["_meta"]
        client.ask(send, query, conversation_id="second", project="PlanOps")
        client.ask(send, "What about it?", conversation_id="second", project="ZeroGrok")
        assert "lmemory/after" not in calls[-1]["_meta"]
        client.ask(send, query, conversation_id="second", project="PlanOps")
        client.ask(send, "How about it today?", conversation_id="second")
        assert "lmemory/after" not in calls[-1]["_meta"]
        # A relative day is anchored to a user date, not the timestamp of a retrieved page.
        client.ask(send, query + " 2024-02-28", conversation_id="days", project="PlanOps")
        client.ask(send, "The following day?", conversation_id="days")
        assert calls[-1]["_meta"]["lmemory/day"] == "2024-02-29"
        client.ask(send, query + " 2024-02-28", conversation_id="new", project="PlanOps")
        client.ask(send, "换个话题，那天呢？", conversation_id="new")
        assert calls[-1]["_meta"] == {"lmemory/delta": 1}
        named = f"「{query}」"
        assert not client.ask(send, named, conversation_id="entities", project="PlanOps").startswith("memory: none")
        client.ask(send, named + "?", conversation_id="entities")
        assert calls[-1]["_meta"]["lmemory/after"] == hashlib.sha256(named.encode()).hexdigest()
        for prompt in ("What about " + query + "?", "Check " + query, "And " + query + "?"):
            assert not client.ask(send, prompt, conversation_id="entities").startswith("memory: none")
        assert len(calls[-1]["_meta"]["lmemory/earlier"]) == 2
        client.ask(send, "What about ZeroGrok?", conversation_id="entities")
        assert calls[-1]["_meta"] == {"lmemory/delta": 1}
        # A different local root cannot resolve the server's path IDs. It must fetch a full reply.
        other = DeltaSession(tmp_path)
        assert other.ask(send, query, route="search") == plain
        assert other.stats["fallbacks"] == 1
        assert DeltaSession(vault).ask(send, query, route="search") == plain
    with _http_mcp(vault, env=env) as post:
        status, reply = post(dict(req, params=dict(args, _meta={"lmemory/delta": 0})))
        assert status == 200 and reply["result"]["content"][0]["text"] == plain


def test_dialogue_date_boundaries(monkeypatch):
    monkeypatch.syspath_prepend(str(REPO / "sdk"))
    from datetime import date, timedelta
    from lmemory.delta import _dated

    assert _dated("昨天") == (date.today() - timedelta(days=1)).isoformat()
    assert _dated("上一天", "2026-01-01") == "2025-12-31"
    assert _dated("le lendemain", "2024-02-28") == "2024-02-29"
    assert _dated("el día siguiente", "2025-02-28") == "2025-03-01"
    assert _dated("次日") is None
    assert _dated("次日", "9999-12-31") is None
    assert _dated("昨天和今天", "2025-01-01") is None
    assert _dated("2025-02-29") is None


def test_no_vault_is_said_plainly(tmp_path):
    env = _isolated_env(tmp_path / "c", LMEMORY_VAULT_FILE=str(tmp_path / "missing"))
    replies = _talk(env, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": "lmemory_status", "arguments": {}}})
    res = replies[0]["result"]
    assert res["isError"] is True and "one-line install" in res["content"][0]["text"]


def test_router_scripts_find_the_recorded_vault(tmp_path):
    vault = tmp_path / "v"
    shutil.copytree(REPO / "template", vault)
    vf = tmp_path / "vault-file"
    vf.write_text(str(vault) + "\n", encoding="utf-8")
    env = _isolated_env(tmp_path / "c", LMEMORY_VAULT_FILE=str(vf))
    for argv in ([sys.executable, str(SCRIPTS / "route_knowledge.py"), "status"],
                 *([["/bin/sh", str(SCRIPTS / "route_knowledge.sh"), "status"]] if os.name != "nt" else [])):
        res = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=120)
        assert res.returncode == 0 and "receipt_version: knowledge-route-v2" in res.stdout and f"vault: {vault}" in res.stdout and "status: active" in res.stdout, res.stderr


def test_note_writes_a_line_the_ledger_and_one_commit(tmp_path):
    if not shutil.which("git"):
        import pytest
        pytest.skip("git not installed")
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    for args in (["init", "-q"], ["add", "-A"], ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]):
        subprocess.run(["git", "-C", str(vault), *args], check=True, capture_output=True)
    env = _isolated_env(tmp_path / "c", OBSIDIAN_VAULT=str(vault), LMEMORY_REDACT="1")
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
    assert "[决定] 发版只从 main 打 tag" in page and "来自 test-client" in page and key not in page
    assert "status: provisional" in page  # 线索，不是规则页
    ledger = (vault / "90 系统文件/自动化/记忆变更记录.md").read_text(encoding="utf-8")
    assert "记下（test-client）" in ledger
    log = subprocess.run(["git", "-C", str(vault), "log", "--format=%s"], capture_output=True, text=True).stdout
    assert "记下 1 条" in log
    assert replies[3]["result"]["isError"] is True and replies[4]["result"]["isError"] is True


def test_http_server_is_read_only_unless_asked(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    with _http_mcp(vault) as post:
        st1, list_rep = post({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        assert st1 == 200
        assert {t["name"] for t in list_rep["result"]["tools"]} == {"lmemory_ask", "lmemory_status"}
        st2, call_rep = post({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                              "params": {"name": "lmemory_note", "arguments": {"text": "x"}}})
        assert st2 == 200 and call_rep["result"]["isError"] is True
        assert "unknown tool" in call_rep["result"]["content"][0]["text"]


def test_serve_stdio_survives_internal_error_and_non_dict_arguments(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    vf = tmp_path / "vault-file"
    vf.write_text(str(vault) + "\n", encoding="utf-8")
    env = _isolated_env(tmp_path / "c", LMEMORY_VAULT_FILE=str(vf))
    payload = "\n".join([
        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "lmemory_ask", "arguments": "not-a-dict"}}),
        "{not-valid-json",
        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "boom", "arguments": {}}}),
        json.dumps({"jsonrpc": "2.0", "id": 3, "method": "ping"}),
    ]) + "\n"
    res = subprocess.run([sys.executable, str(SCRIPTS / "mcp_server.py")], input=payload, env=env,
                         capture_output=True, text=True, timeout=120)
    assert res.returncode == 0, res.stderr
    replies = [json.loads(line) for line in res.stdout.splitlines() if line.strip()]
    assert len(replies) == 4
    assert replies[0]["id"] == 1 and replies[0]["result"]["isError"] is True
    assert replies[1]["error"]["code"] == -32700
    assert replies[2]["id"] == 2 and replies[2]["result"]["isError"] is True and "unknown tool" in replies[2]["result"]["content"][0]["text"]
    assert replies[3]["id"] == 3 and replies[3]["result"] == {}


def test_compact_ask_refuses_without_md_search_and_dated_history_falls_back(tmp_path):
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
    (vault / "05 时间日志/杂记.md").write_text(
        "---\ntitle: 杂记\nstatus: superseded\n---\n\n归档内容 咖啡机除垢滤芯 供回退校验。\n",
        encoding="utf-8",
    )
    (vault / "05 时间日志/设备台账.md").write_text(
        "---\ntitle: 设备台账\nstatus: active\n---\n\n设备序列号 KAF998123456 供回退校验。\n",
        encoding="utf-8",
    )
    env = _isolated_env(tmp_path / "c", OBSIDIAN_VAULT=str(vault))
    res = subprocess.run([sys.executable, str(SCRIPTS / "route_knowledge.py"), "--compact", "search", "咖啡机怎么除垢"],
                         env=env, capture_output=True, text=True, timeout=120)
    assert res.returncode == 0
    assert res.stdout.strip() == "memory: none\nrecall: none"

    # Full mode exercises bounded_literal_fallback on in-force substring misses while still filtering superseded pages;
    # compact mode must refuse without literal scan.
    lit_sup = subprocess.run([sys.executable, str(SCRIPTS / "route_knowledge.py"), "--full", "search", "咖啡机除垢滤芯"],
                             env=env, capture_output=True, text=True, timeout=120)
    assert lit_sup.returncode == 0 and "05 时间日志/杂记.md" not in lit_sup.stdout
    lit_full = subprocess.run([sys.executable, str(SCRIPTS / "route_knowledge.py"), "--full", "search", "998123456"],
                              env=env, capture_output=True, text=True, timeout=120)
    assert lit_full.returncode == 0 and "05 时间日志/设备台账.md:6:" in lit_full.stdout
    lit_cmp = subprocess.run([sys.executable, str(SCRIPTS / "route_knowledge.py"), "--compact", "search", "998123456"],
                             env=env, capture_output=True, text=True, timeout=120)
    assert lit_cmp.returncode == 0 and lit_cmp.stdout.strip() == "memory: none\nrecall: none"

    # Dated-history-not-found must still fall back to normal recall instead of dead-ending
    hist = subprocess.run(
        [sys.executable, str(SCRIPTS / "route_knowledge.py"), "--compact", "search", "2026-11-01 发版怎么说「不存在的原话引号」"],
        env=env, capture_output=True, text=True, timeout=120,
    )
    assert hist.returncode == 0 and "发版流程.md" in hist.stdout


def test_skill_enforces_may_write_and_learn_includes_help_on_validation_error(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    folder = vault / "02 经验与方法/技能"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "技能｜核对配置.md").write_text(
        "---\ntitle: \"技能｜核对配置\"\ntype: lmemory-skill\nstatus: active\nskill_id: S99\n"
        "use_when: \"配置不生效时\"\ncards: C01\ndrafted: 2026-10-01\n---\n\n# 技能｜核对配置\n\n## 做法\n\n1. 先看配置路径\n",
        encoding="utf-8",
    )
    carol_tok, alice_tok = "carol-read-token-1234", "alice-write-token-5678"
    users_file = tmp_path / "users.psv"
    users_file.write_text(
        f"carol | sha256:{hashlib.sha256(carol_tok.encode()).hexdigest()} | read | *\n"
        f"alice | sha256:{hashlib.sha256(alice_tok.encode()).hexdigest()} | write | *\n",
        encoding="utf-8",
    )
    uses_log = vault / "90 系统文件/自动化/经验卡使用记录.jsonl"
    log_env = _isolated_env(
        tmp_path / "_http_cache",
        LMEMORY_NO_QUERY_LOG="0",
        LMEMORY_NO_CAPTURE="0",
        ZEROGROK_CHILD_RUN="0",
    )
    with _http_mcp(vault, "--allow-write", "--log-queries", "--users", str(users_file), env=log_env) as post:
        st_c, r_carol = post({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                              "params": {"name": "lmemory_skill", "arguments": {"id": "S99"}}}, token=carol_tok)
        assert st_c == 200 and r_carol["result"]["isError"] is False
        assert "先看配置路径" in r_carol["result"]["content"][0]["text"]
        assert not uses_log.exists()

        st_a, r_alice = post({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                              "params": {"name": "lmemory_skill", "arguments": {"id": "S99"}}}, token=alice_tok)
        assert st_a == 200 and r_alice["result"]["isError"] is False
        assert "先看配置路径" in r_alice["result"]["content"][0]["text"]
        uses_txt = uses_log.read_text(encoding="utf-8")
        assert '"fetched"' in uses_txt and "S99" in uses_txt

        st_l, r_learn = post({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                              "params": {"name": "lmemory_learn", "arguments": {"situation": "something broke"}}}, token=alice_tok)
        assert st_l == 200 and r_learn["result"]["isError"] is True
        assert "fill situation, action, result and lesson" in r_learn["result"]["content"][0]["text"]


def test_pool_mark_stale_and_worker_ask_atomic_snapshot(tmp_path):
    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template", vault)
    env = _isolated_env(tmp_path / "c", OBSIDIAN_VAULT=str(vault))
    replies = _talk(env,
                    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                    {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                     "params": {"name": "lmemory_ask", "arguments": {"query": "蓝鲸部署窗口"}}},
                    {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                     "params": {"name": "lmemory_note", "arguments": {"text": "蓝鲸部署窗口固定在每周四晚九点。", "kind": "decision"}}},
                    {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                     "params": {"name": "lmemory_ask", "arguments": {"query": "蓝鲸部署窗口"}}})
    assert replies[1]["result"]["isError"] is False and "recall: none" in replies[1]["result"]["content"][0]["text"]
    assert replies[2]["result"]["isError"] is False and "noted:" in replies[2]["result"]["content"][0]["text"]
    ask2 = replies[3]["result"]
    assert ask2["isError"] is False
    assert "agent 记下.md" in ask2["content"][0]["text"] and "每周四晚九点" in ask2["content"][0]["text"]
