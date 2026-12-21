#!/usr/bin/env python3
"""Local single-user Lmemory MCP. One stdio worker, serialized request/reply pairs."""
import hashlib
import json
import os
from pathlib import Path
import socket
import sys
import time

HOME = Path.home()
ROOT = Path(__file__).resolve().parent
SOCK = str(ROOT / "mcp.sock")
LIMIT = 8 * 1024 * 1024

def line(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"

def serve():
    import asyncio
    import fcntl

    os.umask(0o077)
    guard = (ROOT / "owner.lock").open("a")
    fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
    Path(SOCK).unlink(missing_ok=True)

    engine = Path(os.environ.get("LMEMORY_SHARED_ENGINE") or HOME / ".local/bin/lmemory")
    digest = hashlib.sha256(engine.read_bytes()).hexdigest()

    async def run():
        lock = asyncio.Lock()
        foreground = 0
        worker = await asyncio.create_subprocess_exec(
            engine, "mcp", "--vault", HOME / ".pi/agent/lmemory",
            env={**os.environ, "LMEMORY_SHARED_WORKER":"1"},
            cwd="/", stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, limit=LIMIT)

        def is_control(request):
            return isinstance(request, dict) and request.get("method") in ("lmemory/bridgeStatus", "lmemory/drain")

        async def process(request, packet, reader):
            # Only one worker owns the embedding engine. A queue timeout does not
            # interrupt the active request or submit another client's write.
            target = request[-1] if isinstance(request, list) and request else request
            if not isinstance(target, dict) or target.get("id") is None:
                raise ValueError("expected a request")
            method = target.get("method")
            control = is_control(request)
            if control and (foreground or lock.locked()):
                return line({"id":target["id"], "result":{"pid":worker.pid, "sha256":digest,
                    "service":os.getpid(), "foreground_busy":True, "busy":True,
                    "draining":False, "acquired":False, "drain_version":1}})
            started = time.monotonic()
            if control:
                await lock.acquire()
            else:
                await asyncio.wait_for(lock.acquire(), 1 if method == "lmemory/recollect" else 15)
            try:
                if reader.at_eof() or worker.stdin.is_closing():
                    return None
                submitted = time.monotonic()
                try:
                    worker.stdin.write(packet)
                    await worker.stdin.drain()
                    reply = await asyncio.wait_for(worker.stdout.readline(), 110)
                    if not reply.endswith(b"\n"):
                        raise EOFError("worker disconnected")
                except (asyncio.TimeoutError, ValueError, EOFError, OSError):
                    # Retire this pipe permanently. EOF lets the engine finish its
                    # current work, including model receipts, before exiting.
                    worker.stdin.close()
                    # A large late reply can block stdout before the worker sees EOF.
                    while await worker.stdout.read(65536):
                        continue
                    raise
                if control:
                    data = json.loads(reply)
                    state = data.get("result", {})
                    if (data.get("id") != target["id"] or state.get("drain_version") != 1
                            or state.get("pid") != worker.pid):
                        raise ValueError("worker lacks safe restart support")
                    state.update(service=os.getpid(), sha256=digest, foreground_busy=False)
                    return line(data)
                elapsed = time.monotonic() - submitted
                if submitted - started > 1 or elapsed > 5:
                    print(f"shared queue={submitted-started:.2f}s execution={elapsed:.2f}s", file=sys.stderr)
                return reply
            finally:
                lock.release()

        async def handle(reader, writer):
            nonlocal foreground
            try:
                packet = await asyncio.wait_for(reader.readline(), 5)
                if not packet:
                    return
                if not packet.endswith(b"\n"):
                    raise ValueError("partial frame")
                request = json.loads(packet)
                count = not is_control(request)
                foreground += int(count)
                try:
                    reply = await process(request, packet, reader)
                    if reply:
                        writer.write(reply)
                        await writer.drain()
                finally:
                    foreground -= int(count)
            except (ValueError, asyncio.TimeoutError, OSError, EOFError) as exc:
                print("shared transport:", type(exc).__name__, file=sys.stderr)
            finally:
                writer.close()

        async with await asyncio.start_unix_server(handle, SOCK, limit=LIMIT):
            os.chmod(SOCK, 0o600)
            code = await worker.wait()
            raise SystemExit(code or 1)
    asyncio.run(run())

def exchange(data):
    with socket.socket(socket.AF_UNIX) as s:
        deadline = time.monotonic() + 6
        while True:
            try:
                s.connect(SOCK)
                break
            except (FileNotFoundError, ConnectionRefusedError):
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.1)
        s.settimeout(135)
        s.sendall(line(data))
        with s.makefile('rb') as r:
            answer = r.readline(LIMIT)
            if not answer.endswith(b"\n"):
                raise EOFError("shared worker lost")
            return json.loads(answer)

def project_args(params):
    args = params.setdefault("arguments", {})
    if not isinstance(args, dict):
        return
    for key in ("project", "cwd"):
        value = args.get(key)
        if not isinstance(value, str) or not value.strip():
            continue
        value = value.strip()
        if (key == "cwd" or "/" in value or value in (".", "..")) and not value.startswith(("~", "/")):
            args[key] = os.path.abspath(value)
    if params.get("name") == "lmemory_ask" and not (args.get("project") or args.get("cwd")):
        cwd = Path.cwd()
        root = next((p for p in (cwd, *cwd.parents) if (p / ".git").exists()), None)
        # ~/projects is this Mac's multi-project parent, not a checkout to infer.
        if root and root != HOME / "projects":
            args["project"] = str(cwd)

def client():
    init = None
    def dispatch(req):
        nonlocal init
        if not isinstance(req, dict) or req.get("id") is None:
            return None
        method = req.get("method")
        try:
            if method == "initialize":
                init = req
                info = init.setdefault("params", {}).setdefault("clientInfo", {})
                if not isinstance(info.get("name"), str) or not info["name"].strip():
                    info["name"] = "mcp-client"
            if method == "tools/call":
                if not init:
                    raise ValueError("missing initialize")
                params = req.setdefault("params", {})
                project_args(params)
                if any(os.getenv(key, "").strip().lower() in ("1", "true", "yes", "on")
                       for key in ("LMEMORY_NO_CAPTURE", "LMEMORY_NO_QUERY_LOG", "ZEROGROK_CHILD_RUN")):
                    params.setdefault("_meta", {})["lmemory/noLog"] = True
                # This private incremental encoding assumes a dedicated worker.
                if isinstance(params.get("_meta"), dict):
                    params["_meta"].pop("lmemory/delta", None)
                # Restore this client's identity/capabilities atomically with every call.
                replies = exchange([init, req])
                if len(replies) == 2 and replies[1].get("error", {}).get("code") == -32002:
                    return replies[1]
                if len(replies) != 2 or "result" not in replies[0]:
                    raise ValueError("initialize failed")
                result = replies[1]
            else:
                result = exchange(req)
            if result["id"] != req["id"]:
                raise ValueError("wrong response id")
            return result
        except (OSError, ValueError, EOFError, KeyError, TypeError, AttributeError) as exc:
            return {"jsonrpc":"2.0", "id":req["id"], "error":{"code":-32603,
                    "message":f"Lmemory shared transport {type(exc).__name__}, outcome unknown. Check before retrying writes."}}
    for raw in sys.stdin.buffer:
        try:
            obj = json.loads(raw)
            result = [r for item in obj if (r := dispatch(item)) is not None] if isinstance(obj, list) else dispatch(obj)
        except ValueError:
            result = {"jsonrpc":"2.0", "id":None, "error":{"code":-32700, "message":"Parse error"}}
        if result:
            sys.stdout.buffer.write(line(result))
            sys.stdout.buffer.flush()

if __name__ == "__main__":
    if sys.argv[1:] == ["serve"]:
        serve()
    elif not sys.argv[1:]:
        client()
    else:
        raise SystemExit("usage: shared.py [serve]")
