"""Opt-in local reconciliation of a real legacy queue backup. Never resume it."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def snapshot(root):
    return {p.relative_to(root): (p.stat().st_mtime_ns, digest(p.read_bytes()))
            for p in root.rglob("*") if p.is_file() and not p.is_symlink()}


def verify(engine, backup, require_compressed=False):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        vault, state = root / "vault", root / "state"
        scope = digest(os.fsencode(vault))
        local = state / "vaults" / scope
        local.mkdir(parents=True)
        config = json.loads((backup / "import.json").read_text())
        plan = backup / f"history-queue-{digest(config['queue_id'].encode())}.json"
        assert config["consent"] and config["distill"] and "revision_version" not in json.loads(plan.read_text())
        config["history_scope"] = scope[:16]
        (state / "import.json").write_text(json.dumps(config))
        shutil.copy2(plan, local)
        receipts = local / "history-receipts"
        shutil.copytree(backup / "history-receipts", receipts, symlinks=True)
        shutil.copytree(backup / "会话摘录", vault / "05 时间日志/会话摘录", symlinks=True)
        env = dict(os.environ, LMEMORY_STATE_DIR=str(state), LMEMORY_CACHE_DIR=str(root / "cache"),
                   LMEMORY_KEYS="0", LMEMORY_HOST_CLI="0", LMEMORY_EMBED="0", LMEMORY_NO_CAPTURE="1",
                   LMEMORY_NO_QUERY_LOG="1", LMEMORY_AUTO_SKILL_SYNC="0", LMEMORY_SHARED="0")

        def reconcile(*args):
            result = subprocess.check_output([engine, "--vault", vault, "import", "--reconcile-queue", *args],
                                             env=env, text=True)
            return json.loads(result)["reconciled"]

        before = snapshot(root)
        preview = reconcile("--dry-run")
        assert snapshot(root) == before
        assert reconcile() == preview
        after = snapshot(root)
        assert before.keys() <= after.keys()
        changed = [p for p in after if before.get(p) != after[p]
                   and (root / p).parent != state / "locks"]
        assert changed, "use a pre-reconciliation backup with available original sources"
        decisions = {}
        for p in changed:
            assert (root / p).parent == receipts
            if p in before:
                old = json.loads((backup / "history-receipts" / p.name).read_text())
                assert old["status"] == "changed" and old["review_offset"] == 0
            row = json.loads((root / p).read_text())
            assert row["status"] in ("covered", "deferred") or row.get("needs_review") is True
            assert not row.get("model_received") and row["new_items"] == 0
            decisions[p.name] = {k: v for k, v in row.items() if k != "at"}
        reconcile()
        assert snapshot(root) == after
        assert not (state / "host-calls.jsonl").exists()
        if require_compressed:
            sessions = Path(env.get("LMEMORY_CODEX_SESSIONS") or Path.home()/".codex/sessions").expanduser()
            old_paths = {digest(os.fsencode(p.with_suffix("")))
                         for folder in (sessions, sessions.with_name("archived_sessions"))
                         for p in folder.rglob("*.jsonl.zst")
                         if p.is_file() and not p.is_symlink() and not os.path.lexists(p.with_suffix(""))}
            matched = [job for job in json.loads(plan.read_text())["jobs"]
                       if job["agent"] == "codex" and old_paths.intersection(job["sources"])
                       and job["id"] + ".json" in decisions]
            assert matched, "no original Codex manifest entry recovered from an in-place archive"
            print("Verified compressed Codex sources for", len(matched), "decisions")
        print("Verified unchanged excerpts, protected receipts and repeat reconciliation", preview)
        return preview, decisions


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    parser.add_argument("backup", type=Path)
    parser.add_argument("--baseline", type=Path, help="also check each decision against a previous offline engine")
    parser.add_argument("--require-compressed", action="store_true",
                        help="require at least one Codex transcript compressed after enqueue")
    args = parser.parse_args()
    result = verify(args.engine, args.backup, args.require_compressed)
    if args.baseline:
        assert result == verify(args.baseline, args.backup), "legacy reconciliation decisions changed"
        print("Matched all legacy decisions with the previous engine")
