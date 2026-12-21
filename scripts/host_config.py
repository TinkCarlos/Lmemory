"""Validate MCP configuration before installing or switching a local memory folder."""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

HOME = Path.home()
CLIENT = HOME / ".local/share/lmemory-shared/shared.py"
PLIST = HOME / "Library/LaunchAgents/local.lmemory.shared.plist"
DEFAULT_STATE = HOME / ".local/state/lmemory"
PI_VAULT = HOME / ".pi/agent/lmemory"
SERVICE = Path(__file__).resolve().parents[1] / "extras/shared-mcp/install.py"


def requested() -> bool:
    return os.environ.get("LMEMORY_SHARED") == "1" or CLIENT.exists() or PLIST.exists()


def bridge(vault: Path, engine: str, *, dry: bool = False, install: bool = False) -> list[str] | None:
    if not install and not requested():
        return None
    if (sys.platform != "darwin" or vault.resolve() != PI_VAULT.resolve()
            or Path(os.environ.get("LMEMORY_STATE_DIR") or DEFAULT_STATE).expanduser().resolve() != DEFAULT_STATE.resolve()):
        raise ValueError("The shared service requires macOS, the Pi vault and the default state directory.")
    if not dry:
        action = "install" if install else "check"
        result = subprocess.run([sys.executable, str(SERVICE), action, "--vault", str(vault), "--engine", engine],
                                timeout=420 if install else 90, stdout=subprocess.DEVNULL)
        if result.returncode:
            raise RuntimeError("Shared MCP unavailable. Repair it using --shared. No direct server was registered.")
    return [str(CLIENT)]


def is_bridge(entry: object) -> bool:
    return isinstance(entry, dict) and entry.get("command") == str(CLIENT) and entry.get("args", []) == []


def managed_script(path: str, name: str) -> bool:
    home = Path.home()
    skill = Path(os.getenv("LMEMORY_SKILL_HOME") or home / ".agents/skills/lmemory").expanduser()
    roots = [skill / "scripts", home / ".agents/skills/lmemory-obsidian/scripts",
             Path(__file__).resolve().parents[1] / "skill/lmemory/scripts"]
    if name == "lmemory-agy.py":
        roots.append(home / ".gemini/config/hooks")
    return Path(path).expanduser() in [root / name for root in roots]


def python_exe(name: str) -> bool:
    return bool(re.fullmatch(r"python(?:[23](?:\.\d+)?)?(?:\.exe)?", Path(name).name.lower()))


def managed_engine(command: str) -> bool:
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    return Path(command).expanduser() in (Path.home() / ".local/share/lmemory/bin" / exe,
                                         Path.home() / ".local/bin" / exe,
                                         Path(__file__).resolve().parents[1] / "target/release" / exe)


def check_target(key: str, raw: object, target: Path, previous: Path | None = None) -> None:
    if not isinstance(raw, str) or not Path(raw).expanduser().is_absolute():
        raise ValueError(f"Cannot resolve existing {key} safely")
    if Path(raw).expanduser().resolve() not in (target.resolve(), previous):
        raise ValueError(f"Existing {key} is a separate target. Configuration preserved.")


def owns_hook(command: object, agent: str, vault: Path | None = None, state: Path = DEFAULT_STATE,
              previous: Path | None = None) -> bool:
    if not isinstance(command, str):
        return False
    try:
        args = [s.strip('"') for s in shlex.split(command, posix=os.name != "nt")]
    except ValueError:
        return False
    bindings = []
    if args and args[0] == "env":
        args.pop(0)
    # Existing native hooks use a plain shell assignment, Python hooks may use env.
    while args and args[0].startswith(("LMEMORY_VAULT=", "OBSIDIAN_VAULT=", "LMEMORY_STATE_DIR=", "LMEMORY_RUST_BIN=", "LMEMORY_AUTO_SKILL_SYNC=")):
        bindings.append(args.pop(0).split("=", 1))
    agy = agent == "antigravity"
    if not agy:
        if args[-2:] != ["--agent", agent]:
            return False
        args = args[:-2]
    if not args or args[-1] not in ({"start", "prompt", "stop"} if agy else {"start", "prompt", "turn", "end"}):
        return False
    if python_exe(args[0]):
        if len(args) != 3 or not managed_script(args[1], "lmemory-agy.py" if agy else "lmemory_capture.py"):
            return False
    else:
        if len(args) < 3 or not managed_engine(args[0]) or args[-2] != ("agy-hook" if agy else "capture"):
            return False
        if len(args) == 5 and args[1] == "--vault":
            bindings.append(("--vault", args[2]))
        elif len(args) != 3:
            return False
    if vault is not None:
        for key, value in bindings:
            if key == "LMEMORY_STATE_DIR":
                check_target(key, value, state)
            elif key == "LMEMORY_AUTO_SKILL_SYNC":
                if value not in ("0", "1"):
                    raise ValueError("Preserving custom Auto Skill Sync setting")
            elif key != "LMEMORY_RUST_BIN":
                check_target(key, value, vault, previous)
    return True


def ours(entry: object) -> bool:
    if is_bridge(entry):
        return True
    if not isinstance(entry, dict) or not isinstance(entry.get("args"), list):
        return False
    name = str(entry.get("command", "")).replace("\\", "/").rsplit("/", 1)[-1].lower()
    args = entry["args"]
    if managed_engine(str(entry.get("command", ""))):
        return args == ["mcp"] or (len(args) == 3 and (args[::2] == ["--vault", "mcp"] or args[:2] == ["mcp", "--vault"]))
    return bool(python_exe(name)
                and args and managed_script(str(args[0]), "mcp_server.py")
                and (len(args) == 1 or (len(args) == 3 and args[1] == "--vault")))


def validate(entry: dict, vault: Path, state: Path, shared: bool, previous: Path | None = None) -> None:
    if not ours(entry):
        raise ValueError("Unrecognized MCP entry named lmemory")
    if is_bridge(entry) and not shared:
        raise ValueError("Shared client registered but service missing. Repair with --shared.")
    args = entry.get("args", [])
    if "--vault" in args:
        check_target("--vault", args[args.index("--vault") + 1], vault, previous)
    custom = entry.get("env", {})
    if not isinstance(custom, dict) or entry.get("env_vars"):
        raise ValueError("Cannot safely change inherited environment settings")
    targets = {"LMEMORY_STATE_DIR": state, "LMEMORY_VAULT": vault, "OBSIDIAN_VAULT": vault}
    for key, target in targets.items():
        if key in custom:
            check_target(key, custom[key], target)
    if shared and any(k not in targets and not (k == "LMEMORY_AUTO_SKILL_SYNC" and v in ("0", "1")) for k, v in custom.items()):
        raise ValueError("The shared worker cannot inherit this client's custom environment")


def codex_config(raw: str, command: list[str] | None, vault: Path, state: Path, shared: bool,
                 previous: Path | None = None) -> str:
    """Edit only managed fields, then require a lossless TOML round trip for everything else."""
    try:
        import tomllib
    except ImportError:
        if not raw.strip() and command:
            return (raw.rstrip() + "\n\n[mcp_servers.lmemory]\ncommand = " + json.dumps(command[0], ensure_ascii=False)
                    + "\nargs = " + json.dumps(command[1:], ensure_ascii=False)
                    + "\n[mcp_servers.lmemory.env]\nLMEMORY_STATE_DIR = " + json.dumps(str(state), ensure_ascii=False) + "\n")
        try:
            import tomli as tomllib
        except ImportError as exc:
            raise ValueError("Use Python 3.11+ or tomli to safely update an existing Codex configuration") from exc
    expected = tomllib.loads(raw)
    servers = expected.get("mcp_servers", {})
    old = servers.get("lmemory")
    if command is None:
        if not ours(old):
            return raw
        validate(old, vault, state, is_bridge(old))
        del servers["lmemory"]
        if not servers and not re.search(r"(?m)^\s*\[mcp_servers\]", raw):
            expected.pop("mcp_servers")
        new = ""
    else:
        if old is not None:
            validate(old, vault, state, shared, previous)
        entry = {**(old or {}), "command": command[0], "args": command[1:]}
        if state != DEFAULT_STATE:
            entry["env"] = {"LMEMORY_STATE_DIR": str(state), **entry.get("env", {})}
        expected.setdefault("mcp_servers", {})["lmemory"] = entry
        new = ("\n[mcp_servers.lmemory]\ncommand = " + json.dumps(command[0], ensure_ascii=False)
               + "\nargs = " + json.dumps(command[1:], ensure_ascii=False) + "\n")
    # Keep custom TOML syntax and comments verbatim. Unsupported encodings fail the final comparison.
    output = []
    section = ""
    for line in raw.splitlines(keepends=True):
        header = re.fullmatch(r"\s*\[([^\[\]]+)]\s*(?:#.*)?", line.strip())
        if header or line.lstrip().startswith("[["):
            section = header.group(1).strip() if header else ""
        if section == "mcp_servers.lmemory" or section.startswith("mcp_servers.lmemory."):
            if command is None:
                continue
            if section == "mcp_servers.lmemory":
                if not header and not re.match(r"^\s*(?:args|command)\s*=", line):
                    new += line
                continue
        output.append(line)
    body = "".join(output)
    if command and state != DEFAULT_STATE and not (old or {}).get("env", {}).get("LMEMORY_STATE_DIR"):
        if (old or {}).get("env"):
            raise ValueError("Set LMEMORY_STATE_DIR in the existing Codex environment before installing")
        new += "[mcp_servers.lmemory.env]\nLMEMORY_STATE_DIR = " + json.dumps(str(state), ensure_ascii=False) + "\n"
    result = body.rstrip() + "\n" + new if command else body
    if tomllib.loads(result) != expected:
        raise ValueError("Cannot change Codex settings without modifying other settings")
    return result


if __name__ == "__main__":
    data = json.load(sys.stdin)
    previous = Path(data["previous"]) if data.get("previous") else None
    if "hooks" in data:
        print(json.dumps([cmd for cmd in data["hooks"] if owns_hook(
            cmd, data["agent"], Path(data["vault"]), Path(data["state"]), previous)]))
    elif "hosts" in data:
        from bootstrap import preflight
        preflight(Path(data["vault"]), set(data["hosts"]), data["shared"], switching=True, hooks=True,
                  previous=previous, node=True)
    else:
        print(codex_config(data["raw"], data["command"], Path(data["vault"]), Path(data["state"]),
                           data["shared"], previous), end="")
