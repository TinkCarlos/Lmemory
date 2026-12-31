"""Exercise the real subprocess and shared lock without making a model request."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def test_concurrent_processes_spend_the_last_cli_slot_once(tmp_path):
    env = {
        **os.environ,
        "LMEMORY_STATE_DIR": str(tmp_path),
        "LMEMORY_KEYS_ENV": str(tmp_path / "keys.env"),
        "LMEMORY_HOST_CLI": "1",
        "LMEMORY_HOST_CLI_MAX": "1",
        "LMEMORY_BUDGET_TEST_EXECUTABLE": sys.executable,
    }
    built = subprocess.run(["cargo", "test", "--locked", "--bin", "lmemory", "--no-run",
                            "--message-format=json"], cwd=ROOT, check=True, capture_output=True, text=True)
    binary, = [msg["executable"] for msg in map(json.loads, built.stdout.splitlines())
               if msg.get("executable") and msg["target"]["name"] == "lmemory" and msg["profile"]["test"]]
    command = [binary, "--exact", "llm::tests::cli_budget_probe"]
    with ThreadPoolExecutor(max_workers=4) as pool:
        codes = list(pool.map(lambda _: subprocess.run(command, env=env, timeout=30).returncode, range(4)))

    assert sorted(codes) == [0, 10, 10, 10]
    rows = (tmp_path / "host-calls.jsonl").read_text(encoding="utf-8").splitlines()
    assert len(rows) == 1 and json.loads(rows[0])["ok"] is True
