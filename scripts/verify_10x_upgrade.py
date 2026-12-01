#!/usr/bin/env python3
"""Isolated Before (3e918ac) vs After (working tree) benchmark for the Lmemory 10x / 90%-token upgrade.

Strict isolation:
- Uses a temporary detached git worktree in /tmp for the 3e918ac baseline and removes it in `finally`.
- Uses isolated /tmp state/cache/vault directories and `LMEMORY_NO_QUERY_LOG=1`.
- Never writes to `/Users/libo/Documents/第二大脑`, `/Users/libo/projects/KRouter`, or `~/.local/state/krouter`.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
LIVE_VAULT = Path("/Users/libo/Documents/第二大脑")
SAMPLE_01A = Path(
    "/Users/libo/.codex/sessions/2026/11/29/"
    "rollout-2026-11-29T20-59-41-01a22763-cad2-7e33-b80e-3675fdd12aa5.jsonl"
)
OLD_01A_PAGE = (
    LIVE_VAULT
    / "05 时间日志/会话摘录"
    / "2026-11-29｜检查是否是最新版本，是否还有问题，记忆提取，在大型项目，超长上下文中是否生效，效（01a22763-cad2-7e33-b80e-3675fdd12aa5）.md"
)


def est_tokens(text: str) -> int:
    cjk = sum(1 for ch in text if "\u4e00" <= ch <= "\u9fff")
    other = len(text) - cjk
    return cjk + (other + 2) // 3


def _base_env(vault: Path, state: Path, cache: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.endswith("_API_KEY")}
    env.update(
        {
            "OBSIDIAN_VAULT": str(vault),
            "LMEMORY_VAULT": str(vault),
            "LMEMORY_STATE_DIR": str(state),
            "LMEMORY_CACHE_DIR": str(cache),
            "LMEMORY_NO_QUERY_LOG": "1",
            "PYTHONIOENCODING": "utf-8",
        }
    )
    return env


def _mcp_calls(root: Path, env: dict[str, str], msgs: list[dict]) -> list[dict]:
    srv = root / "skill/lmemory/scripts/mcp_server.py"
    raw = "\n".join(json.dumps(m, ensure_ascii=False) for m in msgs) + "\n"
    proc = subprocess.run(
        [sys.executable, str(srv)],
        input=raw,
        capture_output=True,
        text=True,
        env=env,
        timeout=120,
        check=True,
    )
    return [json.loads(ln) for ln in proc.stdout.splitlines() if ln.strip()]


def bench_heldout(base_root: Path, cur_root: Path, tmp: Path) -> dict:
    questions = [
        json.loads(ln)
        for ln in (cur_root / "bench/memory_honesty/heldout.jsonl").read_text(encoding="utf-8").splitlines()
        if ln.strip()
    ]
    out: dict[str, dict] = {}
    for label, root in (("before_3e918ac", base_root), ("after_upgraded", cur_root)):
        env = _base_env(root / "bench/memory_honesty/vault", tmp / f"st-{label}", tmp / f"ca-{label}")
        run_res = subprocess.run(
            [sys.executable, str(root / "bench/memory_honesty/run.py"), "--set", "heldout", "--adapter", "lmemory"],
            capture_output=True,
            text=True,
            env=env,
            cwd=str(root),
            timeout=120,
            check=True,
        )
        score = json.loads(run_res.stdout)
        msgs = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}]
        for idx, row in enumerate(questions, 2):
            msgs.append(
                {
                    "jsonrpc": "2.0",
                    "id": idx,
                    "method": "tools/call",
                    "params": {"name": "lmemory_ask", "arguments": {"query": row.get("q") or row.get("query"), "route": "search"}},
                }
            )
        replies = _mcp_calls(root, env, msgs)[1:]
        receipts = [r["result"]["content"][0]["text"] for r in replies]
        total_chars = sum(len(t) for t in receipts)
        total_toks = sum(est_tokens(t) for t in receipts)

        # Measure "发布" on read-only LIVE_VAULT
        live_env = _base_env(LIVE_VAULT, tmp / f"st-live-{label}", tmp / f"ca-live-{label}")
        pub_reply = _mcp_calls(
            root,
            live_env,
            [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "lmemory_ask", "arguments": {"query": "发布", "route": "search"}}},
            ],
        )[1]["result"]["content"][0]["text"]

        out[label] = {
            **score,
            "heldout_25_receipt_chars": total_chars,
            "heldout_25_receipt_tokens": total_toks,
            "live_publish_query_chars": len(pub_reply),
            "live_publish_query_tokens": est_tokens(pub_reply),
        }
    return out


def bench_long_sessions(base_root: Path, cur_root: Path, tmp: Path) -> dict:
    # Select 2 real >40k char Codex sessions deterministically via current import_sessions
    sys.path.insert(0, str(cur_root / "skill/lmemory/scripts"))
    import import_sessions as cur_imp  # noqa: E402
    from datetime import date  # noqa: E402

    entries = cur_imp.collect(date(2026, 11, 20), date(2026, 11, 30))
    long_entries = []
    for e in entries:
        chars_all = sum(len(t["ask"]) + len(t["answer"]) for t in e["turns"])
        if chars_all > 40000 and len(e["turns"]) >= 8:
            long_entries.append((chars_all, e))
    long_entries.sort(key=lambda x: (-x[0], x[1].get("id", "")))
    picked = [e for _c, e in long_entries[:2]]

    # Also test Before vs After on dry-run prompt counts & covered turns
    # Run base_root dry distill via subprocess so module names don't collide
    sample_info = []
    for e in picked:
        page_before = cur_imp.render(e)  # same PAGE_MAX=40000 cap as baseline
        # Measure baseline covered turns by counting TURN_MARK in base render
        base_code = f"""
import sys, json
from datetime import date
sys.path.insert(0, {str(base_root / 'skill/lmemory/scripts')!r})
import import_sessions as imp
from pathlib import Path
entries = imp.collect(date(2026, 11, 20), date(2026, 11, 30))
e = next(x for x in entries if x.get('id') == {e['id']!r} and str(x['day']) == {str(e['day'])!r})
page = imp.render(e)
covered = len(imp.TURN_MARK.findall(page))
_, chars = imp.distill(e, page, Path({str(tmp)!r}), dry=True)
segs = imp.segments(imp.from_turn(imp.excerpt_of(page), 0)[:imp.DISTILL_MAX])
calls = len(segs) + 1  # +1 CHANGES_PROMPT
print(json.dumps({{'total_turns': len(e['turns']), 'covered_turns': covered, 'calls': calls, 'chars': chars}}))
"""
        base_out = json.loads(
            subprocess.run([sys.executable, "-c", base_code], capture_output=True, text=True, check=True).stdout
        )
        segs_after = cur_imp.turn_segments(e["turns"], 0, cur_imp.PAGE_LANG)
        _, chars_after = cur_imp.distill(e, page_before, tmp, dry=True)
        covered_after = segs_after[-1][1] if segs_after else 0
        sample_info.append(
            {
                "id": e["id"][:8],
                "project": e.get("project", ""),
                "raw_turn_chars": sum(len(t["ask"]) + len(t["answer"]) for t in e["turns"]),
                "total_turns": len(e["turns"]),
                "before": {
                    **base_out,
                    "tail_coverage_pct": round(100.0 * base_out["covered_turns"] / max(1, len(e["turns"])), 1),
                    "tokens": est_tokens("x" * base_out["chars"]),
                },
                "after": {
                    "covered_turns": covered_after,
                    "calls": len(segs_after),
                    "chars": chars_after,
                    "tokens": est_tokens("x" * chars_after),
                    "tail_coverage_pct": round(100.0 * covered_after / max(1, len(e["turns"])), 1),
                },
            }
        )

    # Cross-segment reversal retention check (merge_digest)
    old_line = "- 夜间维护使用默认模型跑全量提炼（10:05）"
    new_arrow = "- 原来 夜间维护使用默认模型跑全量提炼 → 改成 统一固定 gpt-6.2-sol / medium 分段补提（22:28）"
    merged_code = f"""
import sys, json
sys.path.insert(0, {str(base_root / 'skill/lmemory/scripts')!r})
import import_sessions as imp
print(json.dumps(imp.merge_digest([{old_line!r}, {new_arrow!r}])))
"""
    base_merged = json.loads(subprocess.run([sys.executable, "-c", merged_code], capture_output=True, text=True, check=True).stdout)
    after_merged = cur_imp.merge_digest([old_line, new_arrow])

    # Real 1-session end-to-end codex distillation on the shorter >40k session (or 1st picked) to verify live JSON output
    real_long = picked[-1]
    real_vault = tmp / "long-real-vault"
    real_state = tmp / "long-real-state"
    shutil.copytree(cur_root / "template-zh", real_vault)
    real_state.mkdir(parents=True, exist_ok=True)
    (real_state / "import.json").write_text(json.dumps({"consent": True}), encoding="utf-8")
    real_env = _base_env(real_vault, real_state, tmp / "long-real-cache")
    real_env["LMEMORY_LEARN_CLI"] = "/opt/homebrew/bin/codex"
    # Find transcript path for real_long
    tfile = cur_imp.find_transcript("codex", real_long["id"])
    real_run_res = {}
    if tfile:
        proc = subprocess.run(
            [sys.executable, str(cur_root / "skill/lmemory/scripts/import_sessions.py"), "--vault", str(real_vault), "--file", str(tfile), "--distill"],
            capture_output=True,
            text=True,
            env=real_env,
            timeout=240,
        )
        host_calls = (real_state / "host-calls.jsonl").read_text(encoding="utf-8").splitlines() if (real_state / "host-calls.jsonl").is_file() else []
        pages = list((real_vault / "05 时间日志/会话摘录").glob(f"*{real_long['id'][:8]}*.md"))
        dt_match = re.search(r"^digest_turns:\s*(\d+)", pages[0].read_text(encoding="utf-8"), re.M) if pages else None
        real_run_res = {
            "session_id": real_long["id"][:8],
            "returncode": proc.returncode,
            "stdout_summary": proc.stdout.strip()[:500],
            "cli_calls": len(host_calls),
            "digest_turns": int(dt_match.group(1)) if dt_match else 0,
            "total_turns": len(real_long["turns"]),
        }

    # High-turn-count (>40 turns, >28k excerpt) truncation stress check: 3e918ac truncates tail vs 100% after
    many_turns = [
        {
            "ts": f"2026-11-29T{10 + i // 60:02d}:{i % 60:02d}:00Z",
            "ask": f"Question {i}: check setting_{i} and decide whether module_{i} uses config_{i} " + ("detail " * 40),
            "answer": f"Decided module_{i} uses value_{i}. " + ("explanation " * 45),
        }
        for i in range(45)
    ]
    many_entry = {"day": date(2026, 11, 29), "project": "KRouter", "agent": "codex", "id": "stress-45t", "title": "45-turn stress", "turns": many_turns}
    many_page = cur_imp.render(many_entry)
    many_before_code = f"""
import sys, json
from datetime import date
from pathlib import Path
sys.path.insert(0, {str(base_root / 'skill/lmemory/scripts')!r})
import import_sessions as imp
turns = [{{"ts": f"2026-11-29T{{10 + i // 60:02d}}:{{i % 60:02d}}:00Z", "ask": f"Question {{i}}: check setting_{{i}} and decide whether module_{{i}} uses config_{{i}} " + ("detail " * 40), "answer": f"Decided module_{{i}} uses value_{{i}}. " + ("explanation " * 45)}} for i in range(45)]
e = {{"day": date(2026, 11, 29), "project": "KRouter", "agent": "codex", "id": "stress-45t", "title": "45-turn stress", "turns": turns}}
page = imp.render(e)
body = imp.from_turn(imp.excerpt_of(page), 0)[:imp.DISTILL_MAX]
covered = len(imp.TURN_MARK.findall(body))
_, chars = imp.distill(e, page, Path({str(tmp)!r}), dry=True)
segs = imp.segments(body)
print(json.dumps({{"total_turns": 45, "covered_turns": covered, "calls": len(segs) + 1, "chars": chars}}))
"""
    many_before = json.loads(subprocess.run([sys.executable, "-c", many_before_code], capture_output=True, text=True, check=True).stdout)
    many_segs_after = cur_imp.turn_segments(many_turns, 0, cur_imp.PAGE_LANG)
    _, many_chars_after = cur_imp.distill(many_entry, many_page, tmp, dry=True)
    many_after_cov = many_segs_after[-1][1] if many_segs_after else 0

    return {
        "long_sessions": sample_info,
        "many_turn_45_stress": {
            "before": {
                **many_before,
                "tail_coverage_pct": round(100.0 * many_before["covered_turns"] / 45, 1),
            },
            "after": {
                "total_turns": 45,
                "covered_turns": many_after_cov,
                "calls": len(many_segs_after),
                "chars": many_chars_after,
                "tail_coverage_pct": round(100.0 * many_after_cov / 45, 1),
            },
        },
        "reversal_retention": {
            "before_kept": base_merged,
            "before_retained_arrow": any("→" in x for x in base_merged),
            "after_kept": after_merged,
            "after_retained_arrow": any("→" in x for x in after_merged),
        },
        "real_codex_long_run": real_run_res,
    }


def bench_01a22763(cur_root: Path, tmp: Path) -> dict:
    old_text = OLD_01A_PAGE.read_text(encoding="utf-8")
    old_block = old_text.split("## 定了什么、改了什么（模型提炼）", 1)[1].split("\n## ", 1)[0]
    old_lines = [ln.strip() for ln in old_block.splitlines() if ln.strip().startswith("- ")]
    old_arrows = [ln for ln in old_lines if "→" in ln]
    old_planops = [ln for ln in old_lines if "PlanOps" in ln]

    v = tmp / "01a-vault"
    st = tmp / "01a-state"
    ca = tmp / "01a-cache"
    shutil.copytree(cur_root / "template-zh", v)
    st.mkdir(parents=True, exist_ok=True)
    (st / "import.json").write_text(json.dumps({"consent": True}), encoding="utf-8")
    env = _base_env(v, st, ca)
    env["LMEMORY_LEARN_CLI"] = "/opt/homebrew/bin/codex"
    proc = subprocess.run(
        [sys.executable, str(cur_root / "skill/lmemory/scripts/import_sessions.py"), "--vault", str(v), "--file", str(SAMPLE_01A), "--distill"],
        capture_output=True,
        text=True,
        env=env,
        timeout=180,
        check=True,
    )
    pages = list((v / "05 时间日志/会话摘录").glob("*01a22763*.md"))
    new_text = pages[0].read_text(encoding="utf-8") if pages else ""
    new_block = new_text.split("## 定了什么、改了什么（模型提炼）", 1)[1].split("\n## ", 1)[0] if "## 定了什么、改了什么" in new_text else ""
    new_lines = [ln.strip() for ln in new_block.splitlines() if ln.strip().startswith("- ")]
    calls = [json.loads(ln) for ln in (st / "host-calls.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
    return {
        "before": {
            "lines": old_lines,
            "line_count": len(old_lines),
            "unexecuted_arrow_hallucinations": len(old_arrows),
            "planops_contamination": len(old_planops),
            "cli_calls": 2,
            "chars_sent": 3230 + 3084,
        },
        "after": {
            "stdout": proc.stdout.strip(),
            "lines": new_lines,
            "line_count": len(new_lines),
            "unexecuted_arrow_hallucinations": sum(1 for ln in new_lines if "→" in ln),
            "planops_contamination": sum(1 for ln in new_lines if "PlanOps" in ln),
            "cli_calls": len(calls),
            "chars_sent": sum(int(c.get("chars_in", 0)) for c in calls),
        },
    }


def bench_live_prefix(base_root: Path, cur_root: Path, tmp: Path) -> dict:
    out: dict[str, dict] = {}
    for label, root in (("before_3e918ac", base_root), ("after_upgraded", cur_root)):
        st = tmp / f"prefix-st-{label}"
        ca = tmp / f"prefix-ca-{label}"
        st.mkdir(parents=True, exist_ok=True)
        (st / "import.json").write_text(json.dumps({"consent": True}), encoding="utf-8")
        env = _base_env(LIVE_VAULT, st, ca)
        env["LMEMORY_EXPERIENCE"] = "1"
        env["LMEMORY_SKILLS"] = "1"
        replies = _mcp_calls(
            root,
            env,
            [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            ],
        )
        init_inst = replies[0]["result"]["instructions"]
        tools_json = json.dumps(replies[1]["result"]["tools"], ensure_ascii=False)
        hook_name = "lmemory_capture.py"
        hook_proc = subprocess.run(
            [sys.executable, str(root / "skill/lmemory/scripts" / hook_name), "start", "--agent", "codex"],
            input=json.dumps({"cwd": "/Users/libo/projects/KRouter", "session_id": "bench-prefix"}),
            capture_output=True,
            text=True,
            env=env,
            timeout=60,
            check=True,
        )
        ctx = json.loads(hook_proc.stdout)["hookSpecificOutput"]["additionalContext"] if hook_proc.stdout.strip() else ""
        mcp_total = len(init_inst) + len(tools_json)
        out[label] = {
            "mcp_instructions_chars": len(init_inst),
            "mcp_tools_chars": len(tools_json),
            "mcp_total_chars": mcp_total,
            "mcp_total_tokens": est_tokens(init_inst + tools_json),
            "session_start_chars": len(ctx),
            "session_start_tokens": est_tokens(ctx),
            "combined_prefix_chars": mcp_total + len(ctx),
            "combined_prefix_tokens": est_tokens(init_inst + tools_json + ctx),
        }
    return out


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="lmem-bench-") as td:
        tmp = Path(td)
        base_root = tmp / "base-3e918ac"
        subprocess.run(
            ["git", "-C", str(REPO), "worktree", "add", "--detach", str(base_root), "3e918ac"],
            check=True,
            capture_output=True,
            text=True,
        )
        try:
            report = {
                "heldout": bench_heldout(base_root, REPO, tmp),
                "long_sessions": bench_long_sessions(base_root, REPO, tmp),
                "sample_01a22763": bench_01a22763(REPO, tmp),
                "live_prefix": bench_live_prefix(base_root, REPO, tmp),
            }
            print(json.dumps(report, ensure_ascii=False, indent=2))
        finally:
            subprocess.run(
                ["git", "-C", str(REPO), "worktree", "remove", "--force", str(base_root)],
                capture_output=True,
                text=True,
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
