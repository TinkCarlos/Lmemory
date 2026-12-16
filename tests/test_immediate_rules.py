"""Real Rust CLI + stdio MCP; no shared cache, user vault, model or Git writes."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

BIN = Path(os.environ.get("LMEMORY_TEST_BIN", Path(__file__).resolve().parents[1] / "target/debug/lmemory")).resolve()
# 2026-12-14 Pi 7556a7e5:179, then the next session's request and the user's clarification.
ORIGINAL = "本地完整启动，我要可以处理图片的，记住了"
SHORT = "本地启动项目"
RULE = ORIGINAL + "。knowledgeBase 必须能出图。"
LESSON = "本地启动要验证核心流程"


class ImmediateRules(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.vault = root / "vault"
        (self.vault / "02 经验与方法").mkdir(parents=True)
        self.env = dict(PATH=os.environ["PATH"], HOME=str(root), LMEMORY_CACHE_DIR=str(root / "cache"),
                        LMEMORY_STATE_DIR=str(root / "state"), LMEMORY_NO_QUERY_LOG="1",
                        LMEMORY_AUTO_SKILL_SYNC="0", LMEMORY_NO_CAPTURE="1", LMEMORY_EMBED="0", LMEMORY_EXPERIENCE="1",
                        LMEMORY_VAULT=str(self.vault), OBSIDIAN_VAULT=str(self.vault))
        self.project = root / "knowledgeBase"
        subprocess.run(["git", "init", "-q", self.project], env=self.env, check=True)
        self.args = dict(new=RULE, project=str(self.project), scope="project", when=SHORT, lesson=LESSON)

    def cli(self, *args):
        return subprocess.check_output([BIN, "--vault", self.vault, *args], cwd=self.project,
                                       env=self.env, timeout=20, text=True)

    def start(self):
        proc = subprocess.Popen([BIN, "--vault", self.vault, "mcp"], cwd=self.project,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=self.env, text=True)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait, 10)
        self.addCleanup(proc.stdin.close)
        return proc

    def call(self, tool, args, proc=None, error=False):
        proc = proc or self.start()
        request = dict(jsonrpc="2.0", id=1, method="tools/call", params=dict(name=tool, arguments=args))
        print(json.dumps(request, ensure_ascii=False), file=proc.stdin, flush=True)
        result = json.loads(proc.stdout.readline())["result"]
        text = result["content"][0]["text"]
        self.assertEqual(bool(result.get("isError")), error, text)
        return text

    def test_new_session_and_project_isolation(self):
        reader = self.start()
        self.assertNotIn("必须能出图", self.call("lmemory_ask", {"query": SHORT}, reader))
        receipt = self.call("lmemory_correct", self.args)
        self.assertIn("readback: verified", receipt)
        self.assertIn("experience: learned", receipt)
        for proc in (reader, None):
            text = self.call("lmemory_ask", {"query": SHORT}, proc)
            self.assertIn("必须能出图", text)
            self.assertNotIn(LESSON, text)
        for route in ("search", "project", "correction", "evidence"):
            answer = self.call("lmemory_ask", dict(query=SHORT, route=route, project=str(self.project)))
            self.assertIn("必须能出图", answer.split("\nrecall:\n- ")[-1].split("\n- ")[0], answer)
            other = self.call("lmemory_ask", dict(query=SHORT, route=route, project="OtherRepo"))
            self.assertNotIn("出图", other)
        self.assertNotIn("出图", self.cli("ask", "--project", str(self.project.parent / "other/knowledgeBase"), SHORT))
        self.assertNotIn("出图", self.cli("ask", "--project", str(self.project), "优化登录页面"))
        self.assertNotIn("出图", self.cli("ask", "--project", "OtherRepo", "knowledgeBase " + SHORT))
        self.assertIn(LESSON, self.cli("experience", "suggest", SHORT))
        cards = list(self.vault.rglob("*经验卡/*.md"))
        self.assertEqual(len(cards), 1)
        card = cards[0].read_text()
        for private in ("知识库", "knowledgeBase", "图片", "出图", str(self.project)):
            self.assertNotIn(private, card)
        self.assertIn("status: provisional", card)
        self.assertNotIn("经验卡/", self.cli("ask", "--compact", "--project", "OtherRepo", LESSON))
        diag = json.loads(self.cli("why", "--json", "--project", "OtherRepo", "本地启动"))
        self.assertGreater(diag["excluded"]["experience_directory"], 0)
        self.assertGreater(diag["excluded"]["project_scope"], 0)
        self.assertNotIn("必须能出图", json.dumps(diag, ensure_ascii=False))

    def test_focused_start_keeps_rules_and_defers_lessons_across_hosts(self):
        self.call("lmemory_correct", self.args)
        for host in ("codex", "claude", "cursor", "antigravity"):
            def start(mode):
                argv = ["agy-hook", "start"] if host == "antigravity" else ["capture", "start", "--agent", host]
                env = self.env if mode is None else dict(self.env, LMEMORY_INJECT=mode)
                return subprocess.check_output([BIN, "--vault", self.vault, *argv], env=env, text=True,
                                               input=json.dumps({"cwd": str(self.project)}), timeout=20)
            default = start(None)
            self.assertIn(RULE, default)
            self.assertNotIn(LESSON, default)
            self.assertEqual(default, start("focused"))
            self.assertIn(LESSON, start("full"))
            self.assertIn(start("0").strip(), ("", "{}"))

    def test_wrong_tool_no_auto_write_and_unsafe_lesson(self):
        self.call("lmemory_ask", {"query": "这次必须优化图片，改进一下"})
        self.assertFalse(list(self.vault.rglob("*.md")))
        rejected = self.call("lmemory_learn", dict(situation=ORIGINAL, action="按要求启动",
                             result="用户可自行验证", lesson=LESSON, subject=["knowledgeBase"]), error=True)
        self.assertIn("lmemory_correct", rejected)
        self.assertFalse(list(self.vault.rglob("*.md")))
        rejected = self.call("lmemory_correct", dict(self.args, lesson=RULE), error=True)
        self.assertIn("lesson", rejected)
        self.assertFalse(list(self.vault.rglob("*.md")))

    def test_trigger_variants_and_non_binding_experience(self):
        receipt = self.call("lmemory_correct", dict(self.args, when=SHORT + "|本地重启|本地启动"))
        self.assertIn("readback: verified", receipt)
        for q in ("帮我本地重启", "knowledgeBase 本地启动 素材处理 图片 MPS COS 启用条件 真实处理"):
            answer = self.call("lmemory_ask", {"query":q})
            self.assertIn("必须能出图", answer.split("\nrecall:\n- ")[-1].split("\n- ")[0])
        receipt = self.call("lmemory_learn", dict(situation="每次都重复读取缓存，优化查询时对比成本", action="记录真实输入",
                          result="识别了重复读取", lesson="比较查询开销时，保持测量条件一致。"))
        self.assertIn("learned:", receipt)

    def test_correction_and_richer_aliases_are_not_merged_away(self):
        self.call("lmemory_correct", self.args)
        enriched = dict(self.args, when=SHORT + "|本地重启")
        self.call("lmemory_correct", enriched)
        self.assertIn("必须能出图", self.call("lmemory_ask", dict(query="本地重启")))
        changed = dict(enriched, old=RULE, new=RULE.replace("必须能出图", "不再要求出图"))
        self.assertIn("readback: verified", self.call("lmemory_correct", changed))
        answer = self.call("lmemory_ask", dict(query=SHORT))
        self.assertIn("不再要求出图", answer)
        self.assertNotIn("必须能出图", answer)

    def test_strict_readback_and_bad_lesson(self):
        for lesson in ("直接读取 /Users/employee/projects/shared.env", "从 https://private.example 恢复",
                       "本地启动必须能出图"):
            self.call("lmemory_correct", dict(self.args, lesson=lesson), error=True)
        self.assertFalse(list(self.vault.rglob("*.md")))
        self.env["LMEMORY_STRICT"] = "1"
        receipt = self.call("lmemory_correct", self.args)
        self.assertIn("corrected:", receipt)
        self.assertIn("readback: not verified", receipt)
        self.assertNotIn("readback: verified", receipt)

    def test_scope_keys_and_private_diagnostics(self):
        other = self.project.parent / "other" / "knowledgeBase"
        subprocess.run(["git", "init", "-q", other], env=self.env, check=True)
        self.call("lmemory_correct", self.args)
        second = dict(self.args, project=str(other), new="本地启动前只检查索引完整性。")
        self.assertIn("readback: verified", self.call("lmemory_correct", second))
        own = self.call("lmemory_ask", dict(query=SHORT, project=str(self.project)))
        self.assertIn("必须能出图", own)
        self.assertNotIn("检查索引完整性", own)
        named = self.call("lmemory_ask", dict(query=SHORT, project="knowledgeBase"))
        self.assertNotIn("必须能出图", named)
        self.assertNotIn("检查索引完整性", named)
        target = next(p for p in self.vault.rglob("*.md") if p.name.endswith("本地启动前只检查索引完整性。.md"))
        self.call("lmemory_correct", dict(project=str(self.project), scope="project",
                  page=target.relative_to(self.vault).as_posix(), old=second["new"], new=RULE), error=True)
        self.env["LMEMORY_REDACT"] = "1"
        result = self.cli("correct", "apply", "--project", str(other),
                          "--new", "新会话先核对凭据状态", "--when", "核对凭据")
        self.assertIn("not verified", json.loads(result)["readback"])
        diag = json.loads(self.cli("why", "--project", str(other), "--json", "核对凭据"))
        self.assertGreater(diag["excluded"]["access_policy"], 0)
        self.assertNotIn("新会话先核对", json.dumps(diag, ensure_ascii=False))

    def test_unrelated_old_with_prefix_does_not_retract(self):
        self.call("lmemory_correct", self.args)
        changed = dict(self.args, old="不相关的部署要求", new=RULE+"另须检查数据库连接。")
        receipt = self.call("lmemory_correct", changed)
        self.assertEqual("superseded: ", next(l for l in receipt.splitlines() if l.startswith("superseded:")))
        self.assertEqual(2, sum("status: active" in p.read_text()
                                for p in self.vault.rglob("*/knowledgeBase/*.md")))

    def test_shared_prompt_is_not_a_retraction(self):
        self.call("lmemory_correct", self.args)
        second = dict(self.args, new="启动项目必须检查数据库。", when=SHORT+"|本地开发",
                      lesson="本地启动要核实依赖是否就绪")
        self.call("lmemory_correct", second)
        answer = self.call("lmemory_ask", dict(query=SHORT))
        self.assertIn("必须能出图", answer)
        self.assertIn("检查数据库", answer)
        self.assertNotIn("status: superseded", answer)

    def test_disabled_experience_does_not_direct_host_to_dual_write(self):
        self.env["LMEMORY_EXPERIENCE"] = "0"
        hint = self.call("lmemory_ask", {"query": ORIGINAL})
        self.assertIn("lmemory_correct", hint)
        self.assertNotIn("lesson=", hint)
        fields = {k:v for k,v in self.args.items() if k != "lesson"}
        self.assertIn("readback: verified", self.call("lmemory_correct", fields))
        self.assertFalse(list(self.vault.rglob("*经验卡/*.md")))

    def test_expired_rule_not_returned_or_counted_as_active(self):
        self.call("lmemory_correct", self.args)
        page = next(self.vault.rglob("*/knowledgeBase/*.md"))
        page.write_text(page.read_text().replace("status: active", "status: active\ninvalid_at: 2000-01-01"))
        self.assertNotIn("必须能出图", self.cli("ask", SHORT))
        diag = json.loads(self.cli("why", "--json", SHORT))
        self.assertGreater(diag["excluded"]["inactive_status"], 0)

    def test_signals_are_read_only(self):
        for cue in ("不对", "改进", "优化", "记住", "必须", "要求"):
            reply = self.call("lmemory_ask", {"query": cue + "，今后本地启动要验证核心流程"})
            self.assertIn("lmemory_correct", reply)
        self.assertFalse(list(self.vault.rglob("*.md")))

    def test_cli_readback_and_replacement(self):
        def save(rule, *extra):
            return json.loads(self.cli("correct", "apply", "--project", str(self.project),
                              "--new", rule, "--when", SHORT, "--lesson", LESSON, *extra))
        first = save(RULE)
        self.assertEqual("verified", first["readback"])
        second = save("以后本地启动项目需要先确认运行模式，取消此前的图片要求。", "--old", RULE)
        self.assertIn(first["written"], second["superseded_all"])
        answer = self.cli("ask", "--compact", "--project", str(self.project), SHORT)
        self.assertIn("确认运行模式", answer)
        self.assertNotIn("必须能出图", answer)
        diag = json.loads(self.cli("why", "--project", str(self.project), "--json", SHORT))
        self.assertGreater(diag["excluded"]["inactive_status"], 0)
        self.assertEqual(len(list(self.vault.rglob("*经验卡/*.md"))), 1)


if __name__ == "__main__":
    unittest.main()
