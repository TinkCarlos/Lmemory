"""`import lmemory`: ask, status and note from Python, the same receipts as the router."""

from __future__ import annotations

import os
import re
import shutil
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "sdk"))
import lmemory  # noqa: E402


@pytest.fixture()
def vault(tmp_path, monkeypatch):
    v = tmp_path / "vault"
    shutil.copytree(REPO / "template", v)
    monkeypatch.setenv("LMEMORY_NO_QUERY_LOG", "1")
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "cache"))
    monkeypatch.delenv("OBSIDIAN_VAULT", raising=False)
    return v


def test_router_found_in_the_repository():
    assert (lmemory.router_dir() / "route_knowledge.py").exists()


def test_an_echoed_receipt_cannot_change_the_result(tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "cache"))
    monkeypatch.setenv("LMEMORY_STATE_DIR", str(tmp_path / "state"))
    for name in ("LMEMORY_NO_QUERY_LOG", "LMEMORY_NO_CAPTURE"):
        monkeypatch.setenv(name, "1")
    for name in ("LMEMORY_EMBED", "LMEMORY_COMPACT", "LMEMORY_STRICT"):
        monkeypatch.setenv(name, "0")
    docs = REPO / "docs"
    # Paste the existing canonical-match receipt exactly as shown in the guide.
    excerpt = (docs / "DETAILS.zh.md").read_text(encoding="utf-8")
    question = next(block.strip() for block in excerpt.split("```") if "\ncanonical_match: true" in block)
    answer = lmemory.ask(question, vault=docs)
    assert answer.fields["canonical_match"] == "false"
    assert answer.page != str(docs)
    assert answer.text.count("\ncanonical_match:") == 1


def test_invalid_vault_is_not_an_empty_answer(monkeypatch):
    monkeypatch.syspath_prepend(str(lmemory.router_dir()))
    import recall_index

    with pytest.raises(RuntimeError, match="directory not found"):
        lmemory.status(vault=Path(__file__))
    with pytest.raises(RuntimeError, match="folder not found"):
        recall_index.recall(Path(__file__), "lmemory")


def test_ask_parses_the_receipt_and_says_when_the_memory_does_not_know(vault):
    a = lmemory.ask("量子火锅的配方是什么", vault=vault)
    assert a.refused and "receipt_version:" in a.text and a.fields["requested_route"] == "search"
    with pytest.raises(ValueError):
        lmemory.ask("x", route="rm -rf", vault=vault)


def test_status_and_note(vault, monkeypatch):
    assert "receipt_version:" in lmemory.status(vault=vault).text
    msg = lmemory.note("发版只从 main 打 tag", kind="decision", vault=vault)
    assert msg.startswith("noted: 05 时间日志/会话摘录/")
    with pytest.raises(ValueError):
        lmemory.note("", vault=vault)
    assert "OBSIDIAN_VAULT" not in os.environ  # note() 不留下环境变量


def test_cli(vault, capsys):
    from lmemory import cli

    assert cli.main(["--vault", str(vault), "ask", "量子火锅的配方是什么"]) == 0
    assert "recall: none" in capsys.readouterr().out


def test_page_and_how_come_from_recall_and_a_replaced_page_is_never_the_answer(capsys):
    from lmemory import demo

    assert demo.run("en") == 0
    out = capsys.readouterr().out
    assert "from: 02 Methods/Release day, changed.md" in out
    assert "replaced, shown but not the answer: 02 Methods/Release day.md" in out
    assert out.count("recall: none") == 1 and "Deleted the demo memory" in out
    assert not re.search(r"[\u4e00-\u9fff]", out)  # the English demo has English folder names too
    assert demo.run("zh") == 0 and "出处：02 经验与方法/发版日（改）.md" in capsys.readouterr().out


def test_answer_fields_on_a_recall_hit(tmp_path, monkeypatch):
    from lmemory import demo

    monkeypatch.setenv("LMEMORY_NO_QUERY_LOG", "1")
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "cache"))
    vault = demo.build(tmp_path, "en")
    a = lmemory.ask("when do we ship releases", vault=vault)
    assert a.page == "02 Methods/Release day, changed.md" and "Tuesday" in a.how and not a.refused
    assert [h["status"] for h in a.hits][:2] == ["active", "superseded"]
    b = lmemory.ask("what is our on-call rotation", vault=vault)
    assert b.refused and b.page == "" and b.how == "" and b.hits == []
