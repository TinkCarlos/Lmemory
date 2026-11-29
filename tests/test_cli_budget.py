"""Exercise the real subprocess and shared lock without making a model request."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1] / "skill/lmemory/scripts"


def test_concurrent_processes_spend_the_last_cli_slot_once(tmp_path):
    env = {
        **os.environ,
        "LMEMORY_STATE_DIR": str(tmp_path),
        "LMEMORY_KEYS_ENV": str(tmp_path / "keys.env"),
        "LMEMORY_HOST_CLI": "1",
        "LMEMORY_HOST_CLI_MAX": "1",
        "PYTHONPATH": str(SCRIPTS),
    }
    command = [sys.executable, "-c", """
import sys
import llm

try:
    llm.run_host_cli(None, sys.executable, [sys.executable, "--version"], 0, capture_output=True, check=True)
except llm.HostCapReached:
    sys.exit(10)
"""]
    with ThreadPoolExecutor(max_workers=4) as pool:
        codes = list(pool.map(lambda _: subprocess.run(command, env=env, timeout=30).returncode, range(4)))

    assert sorted(codes) == [0, 10, 10, 10]
    rows = (tmp_path / "host-calls.jsonl").read_text(encoding="utf-8").splitlines()
    assert len(rows) == 1 and json.loads(rows[0])["ok"] is True
