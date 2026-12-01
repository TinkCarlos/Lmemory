"""What a session starts with (`lmemory_capture.start_text`): this project's decisions, the experience digest, the skills
list, the standing index and one tools line, in that order, under one length cap, each tool explained once."""

from __future__ import annotations

import shutil
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]


@pytest.fixture()
def hook(monkeypatch):
    import lmemory_capture

    for k in ("LMEMORY_RECALL_INDEX", "LMEMORY_EXPERIENCE", "LMEMORY_SKILLS", "LMEMORY_INJECT", "LMEMORY_FULL_START"):
        monkeypatch.delenv(k, raising=False)
    return lmemory_capture


def _vault(tmp_path: Path, cards: int = 14, skills: int = 3, en_cards: bool = False) -> Path:
    """The Chinese template with experience cards (set 13's), a few skills and the template's alias table."""
    import experience
    import skills as sk

    vault = tmp_path / "vault"
    shutil.copytree(REPO / "template-zh", vault)
    folder = vault / experience.FOLDER
    folder.mkdir(parents=True, exist_ok=True)
    src = sorted((REPO / ("bench/transfer/cards_en" if en_cards else "bench/transfer/cards")).glob("*.md"))
    src += sorted((REPO / "bench/transfer/distractors").glob("*.md"))
    for card in src[:cards]:
        shutil.copy(card, folder / card.name)
    folder = vault / sk.FOLDER
    folder.mkdir(parents=True, exist_ok=True)
    for i in range(skills):
        (folder / f"技能｜检查第 {i} 步.md").write_text(
            f"---\ntitle: \"技能｜检查第 {i} 步\"\ntype: {sk.TYPE}\nstatus: active\nskill_id: S{i:02d}\n"
            f"use_when: \"改完配置却不生效、需要逐项核对第 {i} 类设置时\"\ncards: C01\ndrafted: 2026-10-01\n---\n\n"
            f"# 技能｜检查第 {i} 步\n\n**什么时候用**：改完配置却不生效时\n\n## 做法\n\n1. 先看读的是哪一份\n\n## 出处\n\n- 测试\n",
            encoding="utf-8")
    own_row(vault)
    return vault


def own_row(vault: Path) -> None:
    """One alias row of the user's own: a vault in use, not one that still holds only the template's examples."""
    for rel in ("90 系统文件/canonical_sources.psv", "90 System/canonical_sources.psv"):
        table = vault / rel
        if table.is_file():
            line = next(ln for ln in table.read_text(encoding="utf-8").splitlines() if ln.startswith("Q01|"))
            with table.open("a", encoding="utf-8") as fh:
                fh.write("Q98|my own entrance|" + line.split("|", 2)[2] + "\n")
            return
    raise AssertionError("no alias table")


def _decisions(monkeypatch, hook, text: str) -> None:
    monkeypatch.setattr(hook, "decisions_text", lambda payload, vault, mode, tail=True: text)


def test_order_and_each_tool_said_once(hook, tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_FULL_START", "1")
    vault = _vault(tmp_path)
    _decisions(monkeypatch, hook, "Lmemory：这个仓库（demo）最近 30 天在你的库里记下的决定：\n- 数据库用 SQLite 〔05 时间日志/x.md〕")
    text = hook.start_text({}, vault)
    parts = text.split(hook.SEP)
    assert parts[0].startswith("Lmemory：这个仓库")
    assert parts[1].startswith(("经验卡", "Lmemory")) and "〔C" in parts[1]  # the experience digest
    assert "lmemory_skill" in parts[2]  # the skills list
    assert parts[3].startswith("Lmemory 下意识索引")
    assert parts[-1].startswith("Lmemory 的两个写入工具") and len(parts) == 5
    for tool in ("lmemory_ask", "lmemory_correct", "lmemory_learn", "lmemory_skill"):
        assert text.count(tool) == 1, (tool, text.count(tool))  # how to call each one: said once
    assert text.count("recall: none") == 1
    assert "其他问题先用 lmemory_ask" not in text  # the decisions' old closing line is not repeated
    assert len(text) <= hook.START_MAX


def test_without_the_index_the_tools_line_names_lmemory_ask(hook, tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_FULL_START", "1")
    monkeypatch.setenv("LMEMORY_RECALL_INDEX", "0")
    vault = _vault(tmp_path)
    text = hook.start_text({}, vault)
    assert "下意识索引" not in text
    assert text.split(hook.SEP)[-1].startswith("Lmemory 工具（MCP 服务 lmemory")
    assert text.count("lmemory_ask") == 1 and text.count("recall: none") == 1


def test_budgets_hold_and_the_index_gives_way_first(hook, tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_FULL_START", "1")
    vault = _vault(tmp_path, cards=54, skills=20, en_cards=True)
    full = hook.start_text({}, vault)
    index_alone = hook.index_text(vault, hook.START_MAX)
    _decisions(monkeypatch, hook, "D" * hook.MAX_CHARS)
    text = hook.start_text({}, vault)
    assert len(text) <= hook.START_MAX
    parts = text.split(hook.SEP)
    exp, skl = hook.experience_text(vault), hook.skills_text(vault)
    assert len(exp) <= hook.EXPERIENCE_MAX and len(skl) <= hook.SKILLS_MAX
    assert parts[0] == "D" * hook.MAX_CHARS and parts[1] == exp and parts[2] == skl  # higher parts are never cut for the index
    if len(index_alone) > len(parts[3]):  # the index took what was left
        assert len(full) > len(text) - hook.MAX_CHARS


def test_each_part_stays_under_its_own_cap(hook, tmp_path, monkeypatch):
    vault = _vault(tmp_path, cards=54, skills=20, en_cards=True)
    monkeypatch.setattr(hook, "EXPERIENCE_MAX", 600)
    monkeypatch.setattr(hook, "SKILLS_MAX", 300)
    exp = hook.experience_text(vault, hook.EXPERIENCE_MAX)
    skl = hook.skills_text(vault, hook.SKILLS_MAX)
    assert 0 < len(exp) <= 600 and exp.rstrip().endswith((".", "。", "）", ")"))  # fewer card lines, the usage line kept
    assert 0 < len(skl) <= 300 and "lmemory_skill" in skl


def test_no_room_for_the_index_drops_it_and_says_lmemory_ask_in_the_tools_line(hook, tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_FULL_START", "1")
    vault = _vault(tmp_path)
    head = len(hook.experience_text(vault)) + len(hook.skills_text(vault)) + 2 * len(hook.SEP)
    tools = max(len(hook.TOOLS["zh"]), len(hook.TOOLS_WRITE["zh"])) + len(hook.NONE_LINE["zh"]) + 1 + len(hook.SEP)
    cap = head + tools + hook.INDEX_MIN - 1  # one character short of room for the index
    monkeypatch.setattr(hook, "START_MAX", cap)
    text = hook.start_text({}, vault)
    assert "下意识索引" not in text and "lmemory_ask" in text.split(hook.SEP)[-1]
    assert len(text) <= cap


def test_a_vault_with_nothing_to_say_starts_with_nothing(hook, tmp_path, monkeypatch):
    monkeypatch.setenv("LMEMORY_RECALL_INDEX", "0")
    vault = tmp_path / "empty"
    shutil.copytree(REPO / "template", vault)
    assert hook.start_text({}, vault) == ""



def test_a_vault_with_only_the_templates_examples_lists_no_index(hook, tmp_path):
    """A fresh install's alias table names only the template's example pages: they are not things the user decided."""
    import compile_subconscious
    import zones

    zh = tmp_path / "zh"
    shutil.copytree(REPO / "template-zh", zh)
    en = tmp_path / "en"
    zones.lay_out(REPO / "template", en, alias_sample=REPO / "skill/lmemory/scripts/canonical_sources.psv")
    for vault in (zh, en):
        assert compile_subconscious.standing_index(vault) == "" and hook.start_text({}, vault) == ""
        own_row(vault)
        assert "Q98" not in compile_subconscious.standing_index(vault) and compile_subconscious.standing_index(vault)


def test_the_template_table_fingerprint_matches_the_template(tmp_path):
    import compile_subconscious

    text = (REPO / "template-zh/90 系统文件/canonical_sources.psv").read_text(encoding="utf-8")
    assert compile_subconscious._norm_sha(text) == compile_subconscious.TEMPLATE_ZH_TABLE_SHA256
    # 旧版已发布中文模板升级后仍识别为示例表，不误判为用户自定义规则
    old_zh = tmp_path / "old-zh"
    shutil.copytree(REPO / "template-zh", old_zh)
    old_psv = old_zh / "90 系统文件/canonical_sources.psv"
    old_psv.write_text(text.replace("，复制到正式位置再用", ""), encoding="utf-8")
    assert compile_subconscious.table_state(old_zh) == "sample"
    linked = tmp_path / "linked-sample.psv"
    linked.symlink_to(old_psv)
    orig = compile_subconscious.sample_path
    try:
        compile_subconscious.sample_path = lambda: linked
        assert compile_subconscious.table_state(old_zh) == "sample"
    finally:
        compile_subconscious.sample_path = orig


def test_compact_start_is_default_and_dedupes_and_prefers_memory_facts(hook, tmp_path, monkeypatch):
    import json
    from datetime import date
    import recall_index as ri

    vault = _vault(tmp_path, cards=30, skills=5)
    repo = tmp_path / "work/KRouter"
    repo.mkdir(parents=True)
    state = tmp_path / "state"
    state.mkdir()
    (state / "import.json").write_text(json.dumps({"consent": True}), encoding="utf-8")
    monkeypatch.setenv("LMEMORY_STATE_DIR", str(state))
    monkeypatch.setenv("LMEMORY_CACHE_DIR", str(tmp_path / "cache"))
    day = date.today().isoformat()
    folder = vault / "05 时间日志/会话摘录"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / f"{day}｜长会话提取规则（01a22763）.md").write_text(
        f"---\ntype: session-excerpt\nsource: lmemory-import\nstatus: imported\ndate: {day}\nproject: KRouter\nproject_root: {repo}\n---\n\n"
        "# 长会话提取\n\n## 定了什么、改了什么（模型提炼）\n\n"
        "- 原来 Lmemory 提炼超长会话时会漏掉末轮 → 改成提炼到最后一轮（22:28）\n"
        "- Lmemory 提炼长会话时必须覆盖到最后一轮（22:28）\n"
        "- 原来 Lmemory 提炼未固定模型（用 gpt-5.4） → 改成统一使用 `gpt-6.2-sol / medium`（22:28）\n"
        "- Lmemory 的提炼模型固定为 `gpt-6.2-sol / medium`（22:28）\n",
        encoding="utf-8",
    )

    # 1. Fallback to deduplicated project_lines (before index exists): 0 duplicate pairs, 0 card/skill/index dump
    compact = hook.start_text({"cwd": str(repo)}, vault)
    assert 0 < len(compact) <= 400
    assert "Lmemory 经验摘要" not in compact and "Lmemory 下意识索引" not in compact and "〔C" not in compact
    assert "必须覆盖到最后一轮" not in compact and "的提炼模型固定为" not in compact
    assert "提炼到最后一轮" in compact and "gpt-6.2-sol" in compact and "lmemory_ask" in compact

    # 2. Once recall_index builds memory_facts, compact SessionStart prefers active memory_facts with subject preserved
    ri.recall(vault, "warm")
    compact_facts = hook.start_text({"cwd": str(repo)}, vault)
    assert 0 < len(compact_facts) <= 400
    assert "Lmemory 经验摘要" not in compact_facts and "Lmemory 下意识索引" not in compact_facts
    body_facts = "\n".join(compact_facts.splitlines()[1:])
    assert "lmemory" in body_facts.lower() and "提炼到最后一轮" in body_facts and "提炼未" not in body_facts and "lmemory_ask" in compact_facts

    # 3. A newer correction page written after the cache must trigger fallback to fresh disk decisions
    import time
    time.sleep(0.02)
    (folder / f"{day}｜纠正｜模型改为 gpt-6.3.md").write_text(
        f"---\ntype: correction\nsource: lmemory-correct\ndate: {day}\nproject_root: {repo}\n---\n\n"
        "- 原来 Lmemory 的提炼模型固定为 gpt-6.2-sol / medium → 改成统一使用 gpt-6.3（23:10）\n",
        encoding="utf-8",
    )
    refreshed = hook.start_text({"cwd": str(repo)}, vault)
    assert "gpt-6.3" in refreshed and "改成统一使用 `gpt-6.2-sol / medium`" not in refreshed
