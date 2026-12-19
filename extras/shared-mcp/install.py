"""Install, check or remove the current user's macOS Lmemory bridge."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import socket
import subprocess
import sys
import tempfile
import time

HOME = Path.home()
ROOT = HOME / ".local/share/lmemory-shared"
CLIENT = ROOT / "shared.py"
LABEL = "local.lmemory.shared"
PLIST = HOME / "Library/LaunchAgents" / (LABEL + ".plist")
VAULT = HOME / ".pi/agent/lmemory"
STATE = HOME / ".local/state/lmemory"


def replace(path, data, mode):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
        tmp.flush()
        os.fsync(tmp.fileno())
    try:
        os.chmod(tmp.name, mode)
        os.replace(tmp.name, path)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


def launch(*args):
    return subprocess.run(["/bin/launchctl", *args], capture_output=True, timeout=20)


def status(method="lmemory/bridgeStatus"):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(2)
        s.connect(str(ROOT / "mcp.sock"))
        s.sendall(json.dumps({"id":1,"method":method}).encode()+b"\n")
        with s.makefile('rb') as reader:
            return json.loads(reader.readline(2048))["result"]


def verify(engine):
    if not CLIENT.is_file() or not os.access(CLIENT, os.X_OK):
        raise ValueError("Missing shared MCP client")
    data = status()
    if data.get("draining"):
        raise ValueError("Shared engine is being replaced")
    if data["sha256"] != hashlib.sha256(engine.read_bytes()).hexdigest():
        raise ValueError("The resident engine is a different build")
    return data


def stop_idle(service, client):
    if b"lmemory/drain" in client:
        drained = status("lmemory/drain")
        if not drained.get("draining") or drained["busy"]:
            raise ValueError("Shared service is busy, try later")
        launch("bootout", service).check_returncode()
        return
    # One-time upgrade of the original bridge. Move its listening name first:
    # already connected clients can finish, and new ones retry on ENOENT.
    sock = ROOT / "mcp.sock"
    parked = ROOT / f"mcp.sock.{os.getpid()}"
    if not sock.is_socket() or os.path.lexists(parked):
        raise ValueError("Cannot safely drain the previous bridge")
    sock.rename(parked)
    stopped = False
    try:
        pid = re.search(rb"(?m)^\s*pid = (\d+)", launch("print", service).stdout)
        if not pid:
            raise ValueError("Cannot identify the previous bridge")
        for _ in range(2):
            time.sleep(.20)
            listing = subprocess.check_output(["/usr/sbin/lsof", "-n", "-a", "-U", "-p", pid[1].decode()],
                                              timeout=3, text=True)
            # asyncio's wakeup pair and the listener are its only idle Unix sockets.
            if len(listing.splitlines()) != 4 or str(sock) not in listing or os.path.lexists(sock):
                raise ValueError("Previous bridge is busy, try later")
        launch("bootout", service).check_returncode()
        stopped = True
    finally:
        if stopped or os.path.lexists(sock):
            parked.unlink(missing_ok=True)
        else:
            parked.rename(sock)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check", "install", "uninstall"))
    parser.add_argument("--vault", type=Path, default=VAULT)
    parser.add_argument("--engine", type=Path, default=HOME / ".local/bin/lmemory")
    args = parser.parse_args()
    if args.action != "install" and not (CLIENT.exists() or PLIST.exists()):
        return 2 if args.action == "check" else 0
    if sys.platform != "darwin" or args.vault.expanduser().resolve() != VAULT.resolve():
        raise ValueError("Shared MCP requires macOS and the Pi vault")
    if Path(os.getenv("LMEMORY_STATE_DIR") or STATE).expanduser().resolve() != STATE.resolve():
        raise ValueError("Shared MCP requires the default state directory")
    engine = args.engine.expanduser().resolve()
    domain = f"gui/{os.getuid()}"
    service = f"{domain}/{LABEL}"
    if args.action == "install":
        if not VAULT.is_dir() or not engine.is_file() or not os.access(engine, os.X_OK):
            raise ValueError("The Pi vault or native engine is missing")
        ROOT.mkdir(mode=0o700, parents=True, exist_ok=True)
    if ROOT.is_symlink() or not ROOT.is_dir() or ROOT.stat().st_uid != os.getuid() or ROOT.stat().st_mode & 0o077:
        raise ValueError("Shared MCP directory must be private and owned by this user")
    import fcntl
    # Lock the private directory, not a replaced deployment artifact.
    fd = os.open(ROOT, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return maintain(args, engine, domain, service)
    finally:
        os.close(fd)


def maintain(args, engine, domain, service):
    if any(p.is_symlink() for p in (CLIENT, PLIST, ROOT / "mcp.sock")):
        raise ValueError("Unexpected symlink in shared service")
    prev_sync = None
    if PLIST.exists():
        previous = plistlib.loads(PLIST.read_bytes())
        if not isinstance(previous, dict) or previous.get("Label") != LABEL or str(CLIENT) not in previous.get("ProgramArguments", []):
            raise ValueError("Unrecognized launch agent")
        env_vars = previous.get("EnvironmentVariables")
        if isinstance(env_vars, dict):
            prev_sync = env_vars.get("LMEMORY_AUTO_SKILL_SYNC")
    if CLIENT.exists() and b"Local single-user Lmemory MCP" not in CLIENT.read_bytes()[:256]:
        raise ValueError("Unknown shared client, refusing to replace it")
    running = launch("print", service).returncode == 0
    if args.action == "check":
        if not running or not PLIST.is_file():
            raise ValueError("Shared service is not loaded")
        print(json.dumps(verify(engine)))
        return 0
    if running and (not PLIST.is_file() or not CLIENT.is_file()):
        raise ValueError("Cannot confirm ownership of running service")
    if args.action == "install":
        interpreter = os.path.abspath(sys.executable)
        if any(ch.isspace() for ch in interpreter) or len(interpreter) > 112:
            raise ValueError("Use a Python interpreter with a short, space-free path")
        source = Path(__file__).with_name("shared.py").read_bytes().split(b"\n", 1)[1]
        script = f"#!{interpreter} -I\n".encode() + source
        env_sync = os.environ.get("LMEMORY_AUTO_SKILL_SYNC")
        auto_sync = (env_sync.strip() or "0") if env_sync is not None else (prev_sync if prev_sync in ("0", "1") else "0")
        spec = dict(Label=LABEL, ProgramArguments=[interpreter, "-I", str(CLIENT), "serve"],
                    KeepAlive=True, RunAtLoad=True, ThrottleInterval=3, WorkingDirectory=str(ROOT),
                    StandardErrorPath=str(ROOT / "service.log"),
                    EnvironmentVariables=dict(HOME=str(HOME), LMEMORY_STATE_DIR=str(STATE),
                      LMEMORY_AUTO_SKILL_SYNC=auto_sync, LMEMORY_SHARED_ENGINE=str(engine),
                      PATH=f"{HOME}/.local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"))
    originals = {p: p.read_bytes() if p.exists() else None for p in (CLIENT, PLIST)}
    if running:
        stop_idle(service, originals[CLIENT])
    try:
        if args.action == "uninstall":
            for path in originals:
                path.unlink(missing_ok=True)
            return 0
        replace(CLIENT, script, 0o700)
        replace(PLIST, plistlib.dumps(spec), 0o600)
        launch("bootstrap", domain, str(PLIST)).check_returncode()
        for _ in range(30):
            time.sleep(.2)
            try:
                print(json.dumps(verify(engine)))
                return 0
            except (OSError, KeyError, ValueError):
                continue
        raise RuntimeError("New shared worker did not become ready")
    except BaseException:
        if launch("print", service).returncode == 0:
            launch("bootout", service).check_returncode()
        for path, data in originals.items():
            if data is None:
                path.unlink(missing_ok=True)
            else:
                replace(path, data, 0o700 if path == CLIENT else 0o600)
        if running:
            launch("bootstrap", domain, str(PLIST)).check_returncode()
        raise


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, KeyError, subprocess.SubprocessError) as exc:
        sys.exit(f"Shared MCP: {exc}")
