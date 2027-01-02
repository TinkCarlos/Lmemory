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
        discovery = {}
        resume_at = 0
        drain_done = asyncio.Event()
        drain_done.set()

        def is_control(request):
            return isinstance(request, dict) and request.get("method") in ("lmemory/bridgeStatus", "lmemory/drain")

        async def process(request, packet, reader=None):
            nonlocal resume_at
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
            # Discovery must not queue behind a slow tool. Calls still submit
            # [initialize, tools/call] atomically, including the client's identity.
            metadata = isinstance(request, dict) and isinstance(method, str) and method in discovery
            if metadata and (lock.locked() or foreground > 1):
                await drain_done.wait()
                if (time.monotonic() >= resume_at and (method != "initialize" or protocols)
                        and worker.returncode is None and not worker.stdin.is_closing()):
                    response = dict(discovery[method], id=request["id"])
                    if method == "initialize":
                        params = request.get("params")
                        version = params.get("protocolVersion") if isinstance(params, dict) else None
                        if version in protocols:
                            response["result"] = dict(response["result"], protocolVersion=version)
                    return line(response)
            if control:
                await lock.acquire()
            else:
                try:
                    await asyncio.wait_for(lock.acquire(), 1 if method == "lmemory/recollect" else 15)
                except asyncio.TimeoutError:
                    def busy(item):
                        return {"jsonrpc":"2.0", "id":item["id"], "error":{"code":-32001,
                            "message":"Lmemory queue timeout; request not submitted"}}
                    return line([busy(item) for item in request if isinstance(item, dict) and "id" in item]
                                if isinstance(request, list) else busy(request))
            try:
                if (reader is not None and reader.at_eof()) or worker.stdin.is_closing():
                    return None
                if method == "lmemory/drain" and control:
                    drain_done.clear()
                    resume_at = float("inf")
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
                    # The worker rounds its remaining lease down to whole milliseconds.
                    resume_at = time.monotonic() + (state["remaining_ms"] + 1) / 1000 if state["draining"] else 0
                    state.update(service=os.getpid(), sha256=digest, foreground_busy=False)
                    return line(data)
                if metadata and method in ("initialize", "tools/list"):
                    data = json.loads(reply)
                    if "result" in data and data.get("id") == target["id"]:
                        if method == "initialize":
                            data["result"]["protocolVersion"] = discovery[method]["result"]["protocolVersion"]
                        discovery[method] = data
                elapsed = time.monotonic() - submitted
                if submitted - started > 1 or elapsed > 5:
                    print(f"shared queue={submitted-started:.2f}s execution={elapsed:.2f}s", file=sys.stderr)
                return reply
            finally:
                if control:
                    drain_done.set()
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

        # Only keep this worker's public metadata. Never cache tool results or page contents.
        status = {"id":0, "method":"lmemory/bridgeStatus"}
        protocols = json.loads(await process(status, line(status)))["result"].get("protocols", [])
        methods = ("server/discover", "initialize", "tools/list", "resources/list", "resources/templates/list", "ping")
        probes = [{"id":method, "method":method} for method in methods]
        replies = json.loads(await process(probes, line(probes)))
        if ([reply["id"] for reply in replies] != list(methods)
                or any("result" not in reply and not (reply["id"] == "server/discover"
                       and reply.get("error", {}).get("code") == -32601) for reply in replies)):
            raise ValueError("unexpected discovery response")
        discovery.update((reply["id"], reply) for reply in replies)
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
    if params.get("name") == "lmemory_ask" and args.get("route") != "raw" and not (args.get("project") or args.get("cwd")):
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
                if os.getenv("LMEMORY_RAW_HISTORY", "").strip().lower() in ("0", "off", "false", "no"):
                    params.setdefault("_meta", {})["lmemory/rawHistory"] = False
                # This private incremental encoding assumes a dedicated worker.
                if isinstance(params.get("_meta"), dict):
                    params["_meta"].pop("lmemory/delta", None)
                # Restore this client's identity/capabilities atomically with every call.
                replies = exchange([init, req])
                if len(replies) != 2 or ("result" not in replies[0]
                        and replies[1].get("error", {}).get("code") not in (-32001, -32002)):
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
