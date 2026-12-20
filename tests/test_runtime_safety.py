"""Native entry-point regressions, with no real vault, credentials, or host configuration."""
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import socket
import subprocess
import sys
import threading
import unittest
import urllib.error
import urllib.request
from tempfile import TemporaryDirectory


REPO = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("LMEMORY_RUST_BIN", REPO / "target/debug/lmemory")).resolve()


class RuntimeSafety(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory(prefix="lmemory-safety-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.vault = self.root / "vault"
        shutil.copytree(REPO / "template-zh", self.vault)
        home = self.root / "home"
        home.mkdir()
        self.env = {name: os.environ[name] for name in ("PATH", "SystemRoot", "WINDIR") if name in os.environ}
        self.env.update(HOME=str(home), USERPROFILE=str(home), LMEMORY_VAULT=str(self.vault),
                        LMEMORY_STATE_DIR=str(self.root / "state"), LMEMORY_CACHE_DIR=str(self.root / "cache"),
                        LMEMORY_KEYS_ENV=str(self.root / "keys"), LMEMORY_HOST_CLI="0", LMEMORY_EMBED="0",
                        LMEMORY_NOTIFY="0", LMEMORY_NO_QUERY_LOG="1", LMEMORY_NO_CAPTURE="1")

    def run_cli(self, *args):
        return subprocess.run([BIN, *args], cwd=self.root, env=self.env, check=True, encoding="utf-8",
                              capture_output=True, timeout=20)

    def snapshot(self):
        return {str(p.relative_to(self.root)): None if p.is_dir() else hashlib.sha256(p.read_bytes()).digest()
                for p in self.root.rglob("*")}

    def test_user_file_reload_never_opens_http(self):
        users, token_file = self.root / "users", self.root / "personal.token"
        self.run_cli("team", "add-user", "--users", users, "reviewer", "--token-out", token_file)
        process = subprocess.Popen([BIN, "mcp", "--http", "127.0.0.1:0", "--users", users, "--allow-write"],
                                   cwd=self.root, env=self.env, stderr=subprocess.PIPE, text=True)
        def stop():
            process.terminate()
            process.wait(timeout=10)
            process.stderr.close()
        self.addCleanup(stop)
        ready = queue.Queue()
        def find_listener():
            for line in process.stderr:
                if line.startswith("{") and "listening" in line:
                    ready.put(json.loads(line)["listening"])
                    return
        threading.Thread(target=find_listener, daemon=True).start()
        url = ready.get(timeout=15)
        def request(path, token=None):
            body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).encode() if path == "/mcp" else None
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = f"Bearer {token}"
            req = urllib.request.Request(url.removesuffix("/mcp") + path, data=body, headers=headers)
            try:
                with urllib.request.urlopen(req, timeout=5) as res:
                    return res.status
            except urllib.error.HTTPError as err:
                return err.code
        token = token_file.read_text().strip()
        original = users.read_bytes()
        self.assertEqual(request("/mcp", token), 200)
        self.assertEqual(request("/mcp"), 401)
        for invalid in (None, b"", b"not a valid users record\n"):
            if invalid is None:
                users.unlink()
            else:
                users.write_bytes(invalid)
            with self.subTest(invalid=invalid):
                self.assertEqual(request("/mcp"), 401)
                self.assertEqual(request("/mcp", token), 401)
                self.assertEqual(request("/metrics"), 401)
                self.assertEqual(request("/healthz"), 200)
        users.write_bytes(original)
        self.assertEqual(request("/mcp", token), 200)

    def test_native_previews_leave_key_page_state_and_cache_untouched(self):
        key_page = self.vault / "90 系统文件/自动化/自进化钥匙.md"
        with key_page.open("a", encoding="utf-8") as f:
            f.write("\nOPENAI_API_KEY=sk-" + "0" * 36 + "\n")
        before = self.snapshot()
        for command in ("nightly", "daily-evolution"):
            with self.subTest(command=command):
                lines = self.run_cli(command, "--dry-run").stdout.splitlines()
                report = json.loads("\n".join(lines if command == "nightly" else lines[1:]))
                self.assertEqual(len(report["steps"]), 12)
                self.assertTrue(all(step["state"] == "dry-run" for step in report["steps"]))
                cards = next(step for step in report["steps"] if step["step"] == "answer_cards")
                self.assertGreater(cards["chars"], 0, "preview should still plan against the sample vault")
                self.assertEqual(report["lane"], "api:OPENAI_API_KEY (not probed)")
                self.assertTrue(self.snapshot() == before, f"{command} --dry-run changed files")

    def test_nightly_does_not_send_vault_text_to_configured_embedding_endpoint(self):
        with socket.socket() as endpoint:
            endpoint.bind(("127.0.0.1", 0))
            endpoint.listen()
            endpoint.settimeout(0.2)
            url = f"http://127.0.0.1:{endpoint.getsockname()[1]}"
            self.env.update(LMEMORY_EMBED="1", LMEMORY_EMBED_URL=url, LMEMORY_EMBED_KEY="test-only")
            steps = ("--steps", "reconsolidate,answer_cards,checkup")
            self.run_cli("nightly", *steps, "--dry-run")
            self.run_cli("nightly", *steps)
            self.run_cli("import", "--consent", "--distill", "--agents", "pi")
            consent = json.loads((self.root / "state" / "import.json").read_text(encoding="utf-8"))
            self.assertTrue(consent["consent"] and consent["distill"])
            self.run_cli("nightly", *steps)
            with self.assertRaises(socket.timeout):
                with endpoint.accept()[0]:
                    self.fail("nightly connected to a remote embedding endpoint")

    def test_history_review_preview_does_not_enable_model_processing(self):
        before = self.snapshot()
        result = json.loads(self.run_cli("import", "--review-history", "--dry-run").stdout)
        self.assertEqual(result["import"], "dry-run")
        self.assertEqual(result["rules"]["retired"], 0)
        for args in (("--review-history", "--distill"), ("--reprocess", "--all", "--consent")):
            with self.subTest(args=args), self.assertRaises(subprocess.CalledProcessError) as failure:
                self.run_cli("import", *args)
            self.assertEqual(failure.exception.returncode, 2)
        self.assertEqual(before, self.snapshot())

    @unittest.skipUnless(os.name == "posix", "run.sh is a POSIX entry point")
    def test_shell_preview_with_binary_only_on_path(self):
        for rel in ("extras/host-daily-evolution/run.sh", "extras/host-daily-evolution/run.py",
                    "extras/host-daily-evolution/resolve.py",
                    "skill/lmemory/scripts/_rust_shim.py"):
            dest = self.root / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO / rel, dest)
        local_bin = self.root / "bin"
        local_bin.mkdir()
        (local_bin / "lmemory").symlink_to(BIN)
        (local_bin / "python3").symlink_to(sys.executable)
        self.env["PATH"] = f"{local_bin}:/usr/bin:/bin"
        before = self.snapshot()
        run = subprocess.run(["/bin/sh", self.root / "extras/host-daily-evolution/run.sh", "--dry-run"],
                             cwd=self.root, env=self.env, check=True, capture_output=True, encoding="utf-8", timeout=20)
        report = json.loads("\n".join(run.stdout.splitlines()[1:]))
        self.assertEqual(len(report["steps"]), 12)
        self.assertTrue(all(step["state"] == "dry-run" for step in report["steps"]))
        self.assertTrue(self.snapshot() == before, "run.sh --dry-run changed files")


if __name__ == "__main__":
    unittest.main()
