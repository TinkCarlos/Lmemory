"""Check diagnostics and idempotence on an authorized, isolated history snapshot."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from verify_history_compat import digest, snapshot


def verify(engine, source):
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        vault = root / "vault"
        state = root / "state"
        shutil.copytree(source / "vault", vault, symlinks=True)
        shutil.copytree(source / "state", state, symlinks=True)
        assert not any(p.is_symlink() for p in root.rglob("*"))
        config = state / "import.json"
        policy = json.loads(config.read_bytes())
        assert policy["history_scope"] == digest(os.fsencode((source / "vault").resolve()))[:16]
        policy.update(history_scope=digest(os.fsencode(vault))[:16], distill=False)
        config.write_text(json.dumps(policy))
        env = dict(HOME=str(root), USERPROFILE=str(root), LMEMORY_STATE_DIR=str(state),
                   LMEMORY_CACHE_DIR=str(root / "cache"), LMEMORY_HOST_CLI="0", LMEMORY_KEYS="0",
                   LMEMORY_NO_CAPTURE="1", LMEMORY_NO_QUERY_LOG="1", LMEMORY_AUTO_SKILL_SYNC="0",
                   LMEMORY_EMBED="0", LMEMORY_NOTIFY="0", LMEMORY_SHARED="0")

        def run(trace, *args):
            res = subprocess.run([engine, "--vault", vault, "import", "--review-history", *args],
                                 env=dict(env, LMEMORY_PROGRESS=str(int(trace))), cwd=root,
                                 capture_output=True, text=True, check=True, timeout=180)
            return json.loads(res.stdout), res.stderr.splitlines()

        before = snapshot(root)
        plain, quiet = run(False, "--dry-run")
        detailed, messages = run(True, "--dry-run")
        assert not quiet and plain == detailed and snapshot(root) == before
        assert messages and len(messages) == detailed["excerpts"]["unverifiable"]
        pages = {digest(p.read_bytes()): p for p in vault.rglob("*.md")}
        seen = set()
        locations = 0
        for message in messages:
            assert message.startswith("[progress] ")
            row = json.loads(message.removeprefix("[progress] "))
            assert set(row) == {"page_sha256", "claim_line", "hint"}
            key = row["page_sha256"], row["claim_line"]
            assert key not in seen
            seen.add(key)
            # Match the Markdown parser's LF lines, including embedded Unicode separators.
            lines = pages[key[0]].read_bytes().decode().split("\n")
            assert "lmemory-item:" in lines[key[1] - 1]
            hint = row["hint"]
            assert set(hint) <= {"reason", "match", "role", "turn", "source_line"}
            if "source_line" in hint:
                locations += 1
                line = lines[hint["source_line"] - 1]
                assert hint["role"] in ("user", "assistant")
                user = hint["role"] == "user"
                markers = ("问", "Q", "User", "質問", "질문") if user else ("答", "A", "Assistant", "回答", "답변")
                assert any(line.startswith("- **" + m + "**") if user else
                           line.lstrip().startswith("**" + m + "**") for m in markers)
        assert locations
        applied, logs = run(True)
        assert not logs and applied["excerpts"] == plain["excerpts"]
        once = snapshot(root)
        again, _ = run(False)
        assert again["excerpts"]["changed"] == 0 and snapshot(root) == once
        assert not (state / "host-calls.jsonl").exists()
        print("Verified", len(seen), "diagnostics and", locations, "source locations")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    parser.add_argument("source", type=Path, help="Disposable snapshot containing vault/ and state/import.json")
    args = parser.parse_args()
    verify(args.engine.resolve(), args.source.resolve())
