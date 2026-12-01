"""The host lane (llm.py): with no key, Lmemory borrows the agent the user already has through its official CLI,
at most so many calls a day, each one recorded where the user can see it, and off with one switch. A shell-script
stand-in plays the CLI: no test spends a subscription."""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(os.name == "nt", reason="the fake CLI is a shell script")


@pytest.fixture()
def lane(monkeypatch, tmp_path):
    import llm

    for k in list(os.environ):
        if k.endswith(("_API_KEY", "_BASE_URL", "_MODEL")) or k in ("LMEMORY_LEARN_CLI", "LMEMORY_WRITER",
                                                                       "LMEMORY_HOST_CLI", "LMEMORY_HOST_CLI_MAX"):
            monkeypatch.delenv(k, raising=False)
    monkeypatch.setenv("LMEMORY_KEYS_ENV", str(tmp_path / "none.env"))
    monkeypatch.setenv("LMEMORY_STATE_DIR", str(tmp_path / "state"))
    cli = tmp_path / "bin/claude"
    cli.parent.mkdir()
    cli.write_text("#!/bin/sh\necho \"reply from the stand-in\"\n")
    cli.chmod(0o755)
    monkeypatch.setattr(llm, "detect_candidates", lambda: [cli])
    llm._CLI.clear()
    vault = tmp_path / "vault"
    vault.mkdir()
    yield llm, vault, tmp_path
    llm._CLI.clear()


def test_no_key_borrows_the_logged_in_cli_and_records_every_call(lane):
    llm, vault, tmp = lane
    assert llm.plan(vault)[0][0] == "cli"
    assert llm.complete("secret prompt text", vault).strip() == "reply from the stand-in"
    row = json.loads((tmp / "state/host-calls.jsonl").read_text().splitlines()[0])
    assert row["cli"] == "claude" and row["ok"] is True and row["chars_in"] == len("secret prompt text")
    page = (vault / llm.HOST_LOG_PAGE).read_text(encoding="utf-8")
    assert "| claude |" in page and "订阅额度" in page and "secret prompt text" not in page  # 只记元数据
    assert llm.host_calls_today() == 1


def test_daily_cap_stops_the_borrowing_quietly(lane, monkeypatch):
    llm, vault, tmp = lane
    keys = tmp / "none.env"
    keys.write_text("LMEMORY_HOST_CLI_MAX=1\n", encoding="utf-8")
    assert llm.host_cli_max() == 1
    orig_read = type(keys).read_text
    monkeypatch.setattr(type(keys), "read_text", lambda *_a, **_k: (_ for _ in ()).throw(PermissionError("denied")))
    assert llm.host_cli_max() == llm.HOST_CLI_MAX_DEFAULT
    monkeypatch.setattr(type(keys), "read_text", orig_read)
    monkeypatch.setenv("LMEMORY_HOST_CLI_MAX", "60")  # environment overrides keys file
    assert llm.host_cli_max() == 60
    monkeypatch.delenv("LMEMORY_HOST_CLI_MAX")
    llm.complete("one", vault)
    with pytest.raises(llm.HostCapReached) as e:  # a NoModel: callers skip the step, as with no model
        llm.complete("two", vault)
    assert isinstance(e.value, llm.NoModel) and "LMEMORY_HOST_CLI_MAX" in str(e.value)


def test_one_switch_turns_it_off_and_says_what_is_off(lane, monkeypatch):
    llm, vault, _ = lane
    monkeypatch.setenv("LMEMORY_HOST_CLI", "0")
    assert llm.plan(vault) == []
    with pytest.raises(llm.NoModel):
        llm.complete("x", vault)
    rep = llm.channel_report(vault)
    assert rep["lane"] == "none" and rep["host_cli"].startswith("off") and "问答卡" in rep["off_without_model"]
    monkeypatch.setenv("LMEMORY_LEARN_CLI", str(llm.detect_candidates()[0]))  # 点名的 CLI 也一样关
    assert llm.plan(vault) == []


def test_a_key_the_user_set_still_goes_before_the_borrowed_cli(lane, monkeypatch):
    llm, vault, _ = lane
    monkeypatch.setenv("DEEPSEEK_API_KEY", "k")
    assert [k for k, _ in llm.plan(vault)] == ["api:DEEPSEEK_API_KEY", "cli"]


def test_nightly_report_says_what_is_off_without_a_lane(lane, monkeypatch):
    llm, vault, _ = lane
    import nightly

    monkeypatch.setenv("LMEMORY_HOST_CLI", "0")
    text = "\n".join(nightly.channel_lines(vault))
    assert "off" in text and "这些功能没开" in text and "会话提炼" in text


def test_failures_do_not_spend_daily_cap_and_trip_circuit_breaker(lane, monkeypatch):
    llm, vault, tmp = lane
    monkeypatch.setenv("LMEMORY_HOST_CLI_MAX", "1")
    cli = tmp / "bin/claude"
    cli.write_text("#!/bin/sh\ncase \"$1\" in auth) exit 0 ;; esac\necho \"cli failed\" >&2\nexit 1\n")
    cli.chmod(0o755)

    with pytest.raises(RuntimeError):
        llm.complete("first fail", vault)
    assert llm.host_calls_today() == 0
    assert llm.circuit_open_until(str(cli)) == 0.0

    with pytest.raises(RuntimeError):
        llm.complete("second fail", vault)
    assert llm.host_calls_today() == 0
    assert llm.circuit_open_until(str(cli)) > 0

    with pytest.raises(llm.HostCircuitOpen) as exc:
        llm.complete("while open", vault)
    assert isinstance(exc.value, llm.NoModel) and exc.value.state == "deferred"
    rows = [json.loads(line) for line in (tmp / "state/host-calls.jsonl").read_text(encoding="utf-8").splitlines()]
    assert len(rows) == 2 and all(r["ok"] is False for r in rows)

    # Clear circuit to prove `"ok": false` rows left the 1-call daily cap available
    (tmp / "state/cli-circuit.json").unlink()
    cli.write_text("#!/bin/sh\necho \"ok now\"\n")
    cli.chmod(0o755)
    assert llm.complete("succeeds now", vault).strip() == "ok now"
    assert llm.host_calls_today() == 1
