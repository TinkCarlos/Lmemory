"""Install, check or remove the current user's macOS Lmemory bridge."""
from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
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


def registered(service):
    info = launch("print", service)
    if info.returncode == 113:  # no such service
        return False
    info.check_returncode()
    return True


def wait_unloaded(service, seconds):
    deadline = time.monotonic() + seconds
    while True:
        try:
            if not registered(service):
                return True
        except (OSError, subprocess.SubprocessError) as exc:
            print(f"Shared MCP: cannot confirm unload ({type(exc).__name__})", file=sys.stderr)
        if time.monotonic() >= deadline:
            return False
        time.sleep(.15)


class UnconfirmedStop(RuntimeError):
    pass


def bootout(service):
    try:
        launch("bootout", service).check_returncode()
    except subprocess.TimeoutExpired as exc:
        raise UnconfirmedStop("Unload request timed out") from exc
    # launchctl can return before the old job leaves the domain.
    if not wait_unloaded(service, 10):
        raise UnconfirmedStop("Unload is still pending")


def bootstrap(domain, service):
    # bootout may return while launchd still removes the old job. Retry a
    # transient I/O failure only after launchd confirms the label is absent.
    for delay in (0.1, 0.25, 0.5, 1, None):
        result = launch("bootstrap", domain, str(PLIST))
        if result.returncode == 0:
            return
        if delay is None or result.returncode != 5 or registered(service):
            result.check_returncode()
        time.sleep(delay)


def status(method="lmemory/bridgeStatus"):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(2)
        s.connect(str(ROOT / "mcp.sock"))
        s.sendall(json.dumps({"id":1,"method":method}).encode()+b"\n")
        with s.makefile('rb') as reader:
            return json.loads(reader.readline(2048))["result"]


def check_engine(engine):
    """Reject mismatched worker builds before stopping a healthy bridge."""
    if not engine.is_file() or not os.access(engine, os.X_OK):
        raise ValueError("Configured shared engine unavailable")
    probe = subprocess.run([str(engine), "mcp", "--vault", str(VAULT)],
        input=b'{"id":1,"method":"lmemory/bridgeStatus"}\n',
        env={**os.environ, "LMEMORY_SHARED_WORKER":"1", "LMEMORY_NO_CAPTURE":"1",
             "LMEMORY_NO_QUERY_LOG":"1"}, capture_output=True, timeout=10, check=True)
    if json.loads(probe.stdout).get("result", {}).get("drain_version") != 1:
        raise ValueError("Upgrade the native engine before installing the shared bridge")


def verify(engine):
    if not CLIENT.is_file() or not os.access(CLIENT, os.X_OK):
        raise ValueError("Missing shared MCP client")
    data = status()
    if data.get("draining"):
        raise ValueError("Shared engine is being replaced")
    if data["sha256"] != hashlib.sha256(engine.read_bytes()).hexdigest():
        raise ValueError("The resident engine is a different build")
    return data


@contextmanager
def legacy_fence():
    """2.5.1 and earlier have no worker gate. Freeze enqueue and hold the
    native process locks through bootout, including all pending sessions."""
    import fcntl

    locks = STATE / "locks"
    locks.mkdir(parents=True, exist_ok=True)
    with ExitStack() as stack:
        def reserve(name):
            fd = os.open(locks / (name + ".lock"), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
            stack.callback(os.close, fd)
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)

        for name in ("live-events", "import", "history-worker"):
            reserve(name)
        vault_id = hashlib.sha256(os.fsencode(VAULT.resolve())).hexdigest()
        live = STATE / "vaults" / vault_id / "live"
        if live.exists():
            for item in live.iterdir():
                if item.suffix in (".json", ".reflect") and re.fullmatch("[0-9a-f]{64}", item.stem):
                    reserve(("live-" if item.suffix == ".json" else "review-live-") + item.stem)
        yield


def stop_idle(service, client, wait=120):
    deadline = time.monotonic() + wait
    modern = b"drain_version" in client
    while True:
        try:
            with ExitStack() as stack:
                if not modern:
                    stack.enter_context(legacy_fence())
                if b"lmemory/drain" not in client:
                    return stop_original(service)
                start = time.monotonic()
                drained = status("lmemory/drain")
                if drained.get("busy") is False and drained.get("draining") is True:
                    if modern and (drained.get("drain_version") != 1 or drained.get("acquired") is not True
                                   or drained.get("remaining_ms", 0) < 25000):
                        raise ValueError("Worker did not confirm the restart window")
                    result = launch("print", service)
                    pid = re.search(rb"(?m)^\s*pid = (\d+)", result.stdout)
                    if (result.returncode or not pid or int(pid[1]) != drained.get("service")
                            or time.monotonic() - start >= 5):
                        raise ValueError("Shared service changed or drain expired, restart cancelled")
                    bootout(service)
                    return
                if drained.get("draining"):
                    raise ValueError("Another restart is already in progress")
                reason = next((key for key in ("reflection_busy","capture_busy","foreground_busy")
                               if drained.get(key)), "worker busy")
        except BlockingIOError:
            reason = "legacy capture or reflection busy"
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ValueError(f"Shared restart timed out ({reason}); service left running")
        time.sleep(min(0.25, remaining))


def stop_original(service):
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
        bootout(service)
        stopped = True
    finally:
        if stopped or os.path.lexists(sock):
            parked.unlink(missing_ok=True)
        else:
            parked.rename(sock)


def stop_failed_start(service, wait):
    """A failed bootstrap may have no control socket. Exclude any owner
    before unloading the just-installed job, including KeepAlive retries."""
    import fcntl

    fd = os.open(ROOT / "owner.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            stop_idle(service, CLIENT.read_bytes(), wait)
        else:
            bootout(service)
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check", "install", "restart", "uninstall"))
    parser.add_argument("--vault", type=Path, default=VAULT)
    parser.add_argument("--engine", type=Path, default=HOME / ".local/bin/lmemory")
    parser.add_argument("--wait", type=int, default=120, help="seconds to wait for idle before aborting")
    args = parser.parse_args()
    if args.wait < 0:
        parser.error("--wait must be non-negative")
    if args.action != "install" and not (CLIENT.exists() or PLIST.exists()):
        return 0 if args.action == "uninstall" else 2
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
        if env_vars is not None and not isinstance(env_vars, dict):
            raise ValueError("Invalid launch agent environment")
        if isinstance(env_vars, dict):
            if (Path(env_vars.get("HOME", HOME)).resolve() != HOME.resolve() or
                    Path(env_vars.get("LMEMORY_STATE_DIR", STATE)).resolve() != STATE.resolve()):
                raise ValueError("Shared service home or state directory mismatch")
            prev_sync = env_vars.get("LMEMORY_AUTO_SKILL_SYNC")
    if CLIENT.exists() and b"Local single-user Lmemory MCP" not in CLIENT.read_bytes()[:256]:
        raise ValueError("Unknown shared client, refusing to replace it")
    running = registered(service)
    if args.action == "check":
        if not running or not PLIST.is_file():
            raise ValueError("Shared service is not loaded")
        print(json.dumps(verify(engine)))
        return 0
    if args.action == "restart":
        if not running:
            raise ValueError("Cannot restart a missing service")
        if not PLIST.is_file() or not CLIENT.is_file() or b"drain_version" not in CLIENT.read_bytes():
            raise ValueError("Use install to upgrade the previous shared bridge first")
        engine = Path(previous.get("EnvironmentVariables", {}).get("LMEMORY_SHARED_ENGINE", str(engine)))
    if args.action in ("restart", "install"):
        check_engine(engine)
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
        try:
            stop_idle(service, originals[CLIENT], args.wait)
        except UnconfirmedStop as exc:
            # A delayed bootout may still succeed. Never submit it again or
            # replace any files until we know the previous job is gone.
            if wait_unloaded(service, 20):
                bootstrap(domain, service)
                raise RuntimeError("Delayed unload; reloaded the previous configuration") from exc
            raise RuntimeError("Unload outcome unknown; original files retained. Check launchctl print " + service) from exc
    try:
        if args.action == "uninstall":
            for path in originals:
                path.unlink(missing_ok=True)
            return 0
        if args.action == "install":
            replace(CLIENT, script, 0o700)
            replace(PLIST, plistlib.dumps(spec), 0o600)
        bootstrap(domain, service)
        for _ in range(30):
            time.sleep(.2)
            try:
                print(json.dumps(verify(engine)))
                return 0
            except (OSError, KeyError, ValueError):
                continue
        raise RuntimeError("New shared worker did not become ready")
    except BaseException:
        if registered(service):
            stop_failed_start(service, args.wait)
        for path, data in originals.items():
            if data is None:
                path.unlink(missing_ok=True)
            else:
                replace(path, data, 0o700 if path == CLIENT else 0o600)
        if running:
            bootstrap(domain, service)
        raise


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, KeyError, subprocess.SubprocessError) as exc:
        sys.exit(f"Shared MCP: {exc}")
