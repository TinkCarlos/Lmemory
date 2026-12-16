"""Targeted regression tests (REG-43) for extras/host-daily-evolution/intraday_capture.py."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "extras" / "host-daily-evolution" / "intraday_capture.py"


def _rust_bin() -> str:
    cand = os.environ.get("LMEMORY_RUST_BIN") or str(REPO / "target" / "debug" / "lmemory")
    if Path(cand).is_file():
        return cand
    rel = REPO / "target" / "release" / "lmemory"
    if rel.is_file():
        return str(rel)
    raise unittest.SkipTest("lmemory Rust binary not built")


class TestIntradayWrapper(unittest.TestCase):
    def _env(self, root: Path, vault: Path) -> dict[str, str]:
        return {
            **{k: v for k, v in os.environ.items() if not k.startswith(("LMEMORY_", "OBSIDIAN_"))},
            "HOME": str(root),
            "LMEMORY_RUST_BIN": _rust_bin(),
            "LMEMORY_VAULT": str(vault),
            "OBSIDIAN_VAULT": str(vault),
            "LMEMORY_STATE_DIR": str(root / "state"),
            "LMEMORY_CACHE_DIR": str(root / "cache"),
            "LMEMORY_NO_QUERY_LOG": "1",
            "LMEMORY_EMBED": "0",
            "LMEMORY_AUTO_SKILL_SYNC": "0",
        }

    def test_refuses_without_consent_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vault = root / "vault"
            vault.mkdir()
            res = subprocess.run(
                [sys.executable, str(SCRIPT), "--vault", str(vault)],
                env=self._env(root, vault),
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            payload = json.loads(res.stdout.strip().splitlines()[-1])
            self.assertEqual(payload.get("import"), "off")
            self.assertEqual(payload.get("reason"), "no consent recorded")
            self.assertEqual(list(vault.rglob("*.md")), [])

    def test_with_consent_dry_run_enforces_intraday_and_does_not_duplicate_flag(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            vault = root / "vault"
            vault.mkdir()
            state = root / "state"
            state.mkdir()
            (state / "import.json").write_text(json.dumps({"consent": True, "distill": False}), encoding="utf-8")

            # Verify exact forwarded argv (single --intraday, never duplicated) via in-process exec_rust mock.
            import runpy
            from unittest import mock

            sys.path.insert(0, str(REPO / "skill" / "lmemory" / "scripts"))
            import _rust_shim

            captured: list[tuple[str, list[str] | None]] = []

            def fake_exec(subcmd: str, args: list[str] | None = None) -> int:
                captured.append((subcmd, args))
                return 0

            with mock.patch.object(_rust_shim, "exec_rust", side_effect=fake_exec):
                with mock.patch.object(sys, "argv", [str(SCRIPT), "--vault", str(vault), "--dry-run"]):
                    with self.assertRaises(SystemExit) as cm1:
                        runpy.run_path(str(SCRIPT), run_name="__main__")
                    self.assertEqual(cm1.exception.code, 0)
                with mock.patch.object(sys, "argv", [str(SCRIPT), "--intraday", "--vault", str(vault), "--dry-run"]):
                    with self.assertRaises(SystemExit) as cm2:
                        runpy.run_path(str(SCRIPT), run_name="__main__")
                    self.assertEqual(cm2.exception.code, 0)
            self.assertEqual(captured[0], ("import", ["--intraday", "--vault", str(vault), "--dry-run"]))
            self.assertEqual(captured[1][0], "import")
            self.assertEqual(captured[1][1].count("--intraday"), 1)

            # Real engine dry-run with consent enforces the 2-day --intraday window (excludes 5-day-old session) and writes zero files.
            from datetime import datetime, timedelta, timezone

            cdir = root / ".claude" / "projects" / "demo-intraday"
            cdir.mkdir(parents=True)
            now = datetime.now(timezone.utc)
            old = now - timedelta(days=5)
            for fname, ts, ask in [
                ("today-sess.jsonl", now.strftime("%Y-%m-%dT%H:%M:%SZ"), "今天要检查 intraday 窗口"),
                ("old-sess.jsonl", old.strftime("%Y-%m-%dT%H:%M:%SZ"), "五天前的旧会话不应进 intraday"),
            ]:
                lines = [
                    json.dumps({"type": "user", "timestamp": ts, "cwd": "/opt/demo", "message": {"role": "user", "content": ask}}),
                    json.dumps({"type": "assistant", "timestamp": ts, "message": {"role": "assistant", "content": [{"type": "text", "text": "已记录。"}]}}),
                ]
                (cdir / fname).write_text("\n".join(lines) + "\n", encoding="utf-8")

            r_real = subprocess.run(
                [sys.executable, str(SCRIPT), "--vault", str(vault), "--dry-run"],
                env=self._env(root, vault), capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r_real.returncode, 0, r_real.stderr)
            real_out = json.loads(r_real.stdout.strip().splitlines()[-1])
            self.assertEqual(real_out.get("import"), "dry-run")
            self.assertEqual(real_out.get("sessions"), 1, real_out)
            self.assertEqual(list(vault.rglob("*.md")), [])


if __name__ == "__main__":
    unittest.main()
