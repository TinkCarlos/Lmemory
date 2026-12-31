"""Run opt-in restart verification with a real Codex transcript in a disposable home."""
import argparse
import concurrent.futures
import contextlib
import datetime
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BRIDGE = ROOT / "extras/shared-mcp"


def wait(check, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.03)
    raise AssertionError(f"condition timed out after {timeout}s: {check}")


@contextlib.contextmanager
def hold(path):
    with path.open("a") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        yield


def held(path):
    with path.open("a") as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
    return False


def check(engine, transcript, legacy, native=False):
    with transcript.open() as rows:
        meta = json.loads(next(rows))["payload"]
        first = next(json.loads(row) for row in rows if '"response_item"' in row and
                     json.loads(row)["payload"].get("role") == "user")
    day = datetime.datetime.fromisoformat(first["timestamp"].replace('Z', '+00:00')).astimezone().date()
    sid = meta["id"]
    data = dict(session_id=sid, transcript_path=str(transcript), cwd=meta["cwd"])
    key = hashlib.sha256(f"codex/{sid}".encode()).hexdigest()
    lease = hashlib.sha256(f"codex\0{sid}\0{day}".encode()).hexdigest()
    with tempfile.TemporaryDirectory(prefix="restart-", dir="/tmp") as tmp:
        home = Path(tmp).resolve()
        vault = home / ".pi/agent/lmemory"
        shutil.copytree(ROOT / "template-zh", vault)
        state = home / ".local/state/lmemory"
        locks = state / "locks"
        locks.mkdir(parents=True)
        (state / "import.json").write_text(json.dumps(dict(consent=True, agents=["codex"], distill=False)))
        client = home / ".local/share/lmemory-shared/shared.py"
        client.parent.mkdir(parents=True, mode=0o700)
        shutil.copy2(legacy or BRIDGE/"shared.py", client)
        cache = home/".cache/lmemory" if native else home/"cache"
        client_cmd = [engine, "shared", "client"] if native else [sys.executable, client]
        serve_cmd = [engine, "shared", "serve"] if native else [sys.executable, client, "serve"]
        env = dict(os.environ, HOME=str(home), LMEMORY_VAULT=str(vault), LMEMORY_SHARED_ENGINE=str(engine),
                   LMEMORY_STATE_DIR=str(state), LMEMORY_CACHE_DIR=str(cache),
                   LMEMORY_CODEX_SESSIONS=str(transcript.parents[3]), LMEMORY_SHARED="0",
                   LMEMORY_HOST_CLI="0", LMEMORY_KEYS="0", LMEMORY_AUTO_SKILL_SYNC="0",
                   LMEMORY_SESSION_REFLECT="local", LMEMORY_EMBED="0")
        cmd = [str(engine), "--vault", str(vault)]
        sock = client.with_name("mcp.sock")
        publish = locks / f"publish-{lease}.lock"
        importing = locks / "import.lock"
        live = locks / f"live-{key}.lock"

        def rpc(method, params=None):
            req = dict(jsonrpc="2.0", id=1, method=method)
            if params is not None:
                req["params"] = params
            with socket.socket(socket.AF_UNIX) as s:
                s.settimeout(20)
                s.connect(str(sock))
                s.sendall(json.dumps(req).encode()+b"\n")
                return json.loads(s.makefile("rb").readline())

        def status():
            return rpc("lmemory/bridgeStatus")["result"]

        def drain():
            return rpc("lmemory/drain")["result"]

        def discover(command=client_cmd, batched=False):
            frames = [dict(id="discover", method="server/discover")]
            frames += [dict(id="init-"+version, method="initialize", params={"protocolVersion":version})
                       for version in ("unknown", "2025-06-18", "2024-11-05")]
            frames += [dict(id=i, method=m) for i, m in enumerate(
                ("tools/list", "resources/list", "resources/templates/list", "ping"))]
            payload = json.dumps(frames)+"\n" if batched else "".join(json.dumps(request)+"\n" for request in frames)
            rows = subprocess.check_output(command, env=env, text=True, timeout=10, input=payload).splitlines()
            replies = json.loads(rows[0]) if batched else [json.loads(row) for row in rows]
            assert [r["id"] for r in replies] == [f["id"] for f in frames]
            assert replies[0]["error"]["code"] == -32601
            assert all("result" in r for r in replies[1:])
            assert any(t["name"] == "lmemory_ask" for t in replies[4]["result"]["tools"])
            return replies

        def submit():
            subprocess.run(cmd+["capture", "turn", "--agent", "codex"], input=json.dumps(data),
                           text=True, env=env, check=True, timeout=10)

        def files(ext):
            return list(state.rglob(f"{key}.{ext}"))

        def refuse():
            if native:
                blocked = json.loads(subprocess.check_output([engine, "shared", "drain"], env=env, timeout=10))
                assert blocked["busy"] and not blocked["draining"] and not blocked.get("acquired", False)
            # The test service is not registered with launchd. A busy rejection
            # must happen before any attempt to unload a service.
            proc = subprocess.run([sys.executable, "-B", "-c",
                "import install; install.stop_idle('gui/0/unregistered-restart-test', install.CLIENT.read_bytes(), 0)"],
                cwd=BRIDGE, env=env, capture_output=True, text=True, timeout=5)
            assert proc.returncode and "service left running" in proc.stderr, proc.stderr

        @contextlib.contextmanager
        def server():
            process = subprocess.Popen(serve_cmd, env=env)
            try:
                def responding():
                    try:
                        return status()["service"] == process.pid
                    except (FileNotFoundError, ConnectionRefusedError):
                        return False
                wait(responding)
                yield process
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)

        if legacy:
            with hold(importing):
                submit()
                wait(lambda: files("reflect") and not files("json") and not held(locks/f"review-live-{key}.lock"))
            with server():
                with hold(publish):
                    wait(lambda: held(importing))
                    assert not status()["busy"]
                    refuse()
                    print("legacy idle misreport blocked by migration guard", flush=True)
                wait(lambda: bool(files("reflected")))
            return

        probe = subprocess.run(cmd+["mcp"], env=env, text=True, check=True, capture_output=True,
            input=json.dumps(dict(jsonrpc="2.0",id=1,method="lmemory/drain"))+"\n")
        assert json.loads(probe.stdout)["error"]["code"] == -32601
        with hold(live):
            submit()
            wait(lambda: bool(files("json")))
            # The standalone Hook worker skips this held item.
            time.sleep(.3)

        with contextlib.ExitStack() as stack:
            with hold(importing):
                with hold(publish):
                    proc = stack.enter_context(server())
                    wait(lambda: status().get("capture_busy"))
                    original = status()["pid"]
                    assert drain()["busy"] and not status()["draining"]
                    refuse()
                    assert status()["pid"] == original
                    print("active capture refused", flush=True)
                wait(lambda: files("reflect") and not files("json"))
                # Reserve the publish lock before letting inference proceed.
                review = stack.enter_context(contextlib.ExitStack())
                review.enter_context(hold(publish))
            with review:
                wait(lambda: status().get("reflection_busy") and not held(importing))
                start = time.monotonic()
                info = drain()
                elapsed = time.monotonic()-start
                assert elapsed < 1 and info["reflection_busy"] and info["busy"] and not info["draining"]
                refuse()
                assert status()["pid"] == original and "result" in rpc("tools/list")
                print(f"active reflection refused in {elapsed:.3f}s; service still live", flush=True)
            wait(lambda: files("reflected") and not files("reflect"))
            result = json.loads(files("reflected")[0].read_text())
            assert result["status"] == "local" and result["turns"] > 0
            print("local receipt verified", result["turns"], flush=True)

            db = next(cache.glob("recall-*.sqlite"))
            idle = discover()
            if native:
                assert discover([sys.executable, client]) == idle
                assert discover(batched=True) == idle
                print("legacy client and native client agree on discovery", flush=True)

            def parallel_lookups():
                def queries():
                    return sum(len(p.read_text().splitlines()) for p in state.rglob("queries.jsonl"))

                def lookup(no_log):
                    # Reuse the initialization notification and read-only call from the MCP tests.
                    local = dict(env)
                    if no_log:
                        local["LMEMORY_NO_QUERY_LOG"] = "1"
                    version = "2024-11-05" if no_log else "2025-06-18"
                    batch = [dict(id=1,method="initialize",params={"protocolVersion": version}),
                             dict(jsonrpc="2.0",method="notifications/initialized"),
                             dict(id=2,method="tools/call",params=dict(name="lmemory_ask",
                                  arguments=dict(query="Lmemory",project=meta["cwd"])))]
                    wire = subprocess.check_output(client_cmd,env=local,text=True,timeout=15,
                                                     input=json.dumps(batch)+"\n")
                    a,b = json.loads(wire)
                    assert (a["id"],b["id"]) == (1,2)
                    assert a["result"]["protocolVersion"] == version and not b["result"]["isError"]
                    return b["result"]["content"][0]["text"]

                count = queries()
                lookup(True)
                assert queries() == count
                lookup(False)
                increment = queries()-count
                assert increment > 0
                with concurrent.futures.ThreadPoolExecutor(max_workers=4) as clients:
                    count = queries()
                    replies = list(clients.map(lookup, (True,False,False,True)))
                    assert len(replies) == 4 and queries()-count == 2*increment
                assert status()["pid"] == original
                print("overlapping request IDs, notifications, protocol versions and noLog isolated", flush=True)
            with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
                with contextlib.closing(sqlite3.connect(db)) as con:
                    con.execute("PRAGMA locking_mode=EXCLUSIVE")
                    con.execute("BEGIN EXCLUSIVE")
                    future = pool.submit(rpc, "tools/call", dict(name="lmemory_ask",
                        arguments=dict(query="Lmemory",project=meta["cwd"])))
                    wait(lambda: status()["foreground_busy"], 3)
                    assert drain()["foreground_busy"] and not status()["draining"]
                    assert discover() == idle and not future.done()
                    queued = rpc("lmemory/recollect")
                    assert queued["error"]["code"] == -32001 and "not submitted" in queued["error"]["message"]
                    print("new client discovered tools during active query", flush=True)
                    con.rollback()
                assert not future.result(timeout=10)["result"]["isError"]
                assert rpc("lmemory/recollect")["error"]["code"] == -32602
                assert status()["pid"] == original
                print("foreground protected",flush=True)
                if native:
                    # Real tool calls retain a WAL reader. Acquire the exclusive DB lock first.
                    parallel_lookups()
                grants = list(pool.map(lambda _: drain(), range(8)))
                assert sum(x["acquired"] for x in grants) == 1, grants
            assert status()["draining"] and rpc("tools/list")["error"]["code"] == -32002
            frames = [dict(id=1, method="initialize", params={}),
                      dict(id=2, method="tools/call", params=dict(name="lmemory_status",arguments={}))]
            rows = subprocess.check_output(client_cmd,env=env,text=True,
                input="".join(json.dumps(request)+"\n" for request in frames)).splitlines()
            assert [json.loads(row)["error"]["code"] for row in rows] == [-32002, -32002]
            with hold(live):
                submit()
                wait(lambda: bool(files("json")))
                time.sleep(.3)
            pending = files("json")[0]
            time.sleep(1.4)
            assert pending.exists() and status()["draining"]
            print("one lease; admission closed", flush=True)
            wait(lambda: not status()["draining"], 34)
            wait(lambda: not pending.exists())
            assert status()["pid"] == original and "result" in rpc("tools/list")
            print("lease expired and queue resumed",flush=True)
            wait(lambda: not status()["busy"])
            assert drain()["acquired"]
            with hold(live):
                submit()
                wait(lambda: pending.exists())
                time.sleep(.3)
            assert pending.exists()
            proc.terminate()
            proc.wait(timeout=10)
        with server():
            assert status()["pid"] != original and not status()["draining"]
            wait(lambda: not pending.exists() and not files("reflect"))
            assert json.loads(files("reflected")[0].read_text()) == result
            assert drain()["acquired"]
            print("fresh worker and preserved receipt", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("engine", type=Path)
    parser.add_argument("transcript", type=Path)
    parser.add_argument("--legacy", type=Path, help="Old bridge to test with a pre-upgrade engine")
    parser.add_argument("--native", action="store_true", help="test the standalone Rust supervisor and client")
    args = parser.parse_args()
    check(args.engine.resolve(), args.transcript.resolve(), args.legacy, args.native)
