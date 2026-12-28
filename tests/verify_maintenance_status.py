"""Check the read-only maintenance report against an authorized local snapshot."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess


def verify(engine, vault, state):
    vault = vault.resolve()
    root = state / "vaults" / sha256(os.fsencode(vault)).hexdigest()
    assert root.is_dir()
    steps = ("guardrails", "reconsolidate", "consolidate_topics", "answer_cards", "skills", "daily_evolution")
    paths = {step: root / f"{step}-inflight.json" for step in steps}
    report = vault / "90 系统文件/自动化/夜间维护.md"
    health = report.with_name("日更健康.md")
    assert report.is_file() and health.is_file()

    def snapshot():
        return {p: (p.stat().st_mtime_ns, sha256(p.read_bytes()).digest())
                for p in [report, health, root / "reconsolidate.cursor", *paths.values()] if p.is_file()}

    initial = snapshot()
    expected = {}
    for step, p in paths.items():
        batches = []
        if p.is_file():
            batches = [v for k, v in json.loads(p.read_bytes()).items() if k != "last_batch"]
        elif step == "reconsolidate" and any(
                row.startswith("| reconsolidate |") and "outcome_unknown:" in row
                for row in report.read_text().splitlines()):
            batches = [next(line for line in report.read_text().splitlines() if line.startswith("nightly_run_id:"))]
        if batches:
            expected[step] = dict(inputs=len(batches), batches=len(set(batches)), next="verify_receipt")
    assert expected, "use a real vault with outstanding maintenance receipts"
    env = dict(os.environ, LMEMORY_STATE_DIR=str(state), LMEMORY_SHARED="0", LMEMORY_EMBED="0",
               LMEMORY_HOST_CLI="0", LMEMORY_NO_QUERY_LOG="1", LMEMORY_NO_CAPTURE="1", LMEMORY_NOTIFY="0")
    command = [engine, "--vault", vault]
    result = json.loads(subprocess.check_output(command + ["nightly", "--dry-run", "--status"],
                                                env=env, timeout=30))
    assert result["offline"] and result["open_receipts"] == expected
    for path in (report, health):
        assert "nightly_run_id: " + result["timing"]["run_id"] in path.read_text().splitlines()
        assert "nightly: " + result["timing"]["state"] in path.read_text().splitlines()
    status = subprocess.check_output(command + ["status"], text=True, env=env, timeout=30)
    line, = (row for row in status.splitlines() if row.startswith("nightly_open_receipts: "))
    assert json.loads(line.split(": ", 1)[1]) == expected and snapshot() == initial
    print("Verified unchanged receipts and maintenance records", expected, result["timing"]["state"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    parser.add_argument("vault", type=Path)
    parser.add_argument("state", type=Path)
    verify(**vars(parser.parse_args()))
