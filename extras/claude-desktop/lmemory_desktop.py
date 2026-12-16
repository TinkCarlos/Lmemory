#!/usr/bin/env python3
"""Claude Desktop extension entry point: start Lmemory's MCP server (stdio) on the memory folder the user picked.

An empty choice, or the placeholder left unexpanded when nothing was picked, means "the folder the Lmemory install
recorded" (`~/.config/lmemory/vault`), which `mcp_server.py` falls back to on its own.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))


def main(argv: list[str]) -> int:
    args = list(argv)
    if "--vault" in args:
        i = args.index("--vault")
        value = args[i + 1] if i + 1 < len(args) else ""
        if not value.strip() or value.strip().startswith("${"):
            del args[i:i + 2]
    from lmemory_home import state_dir, vault_path

    home = Path.home()
    bridge = home / ".local/share/lmemory-shared/shared.py"
    if sys.platform == "darwin" and (bridge.exists() or (home / "Library/LaunchAgents/local.lmemory.shared.plist").exists()):
        vault = vault_path(args[1] if len(args) == 2 and args[0] == "--vault" else None)
        if (args and (len(args) != 2 or args[0] != "--vault")) or not vault or (
                Path(vault).resolve() != (home / ".pi/agent/lmemory").resolve()
                or state_dir().resolve() != (home / ".local/state/lmemory").resolve()):
            print("The selected vault or state does not match the active shared service.", file=sys.stderr)
            return 1
        if not bridge.is_file() or bridge.is_symlink() or not os.access(bridge, os.X_OK):
            print("Repair the shared service before using Claude Desktop.", file=sys.stderr)
            return 1
        os.execv(bridge, [str(bridge)])
    import mcp_server
    from _rust_shim import ensure_rust_bin

    bundle = HERE.parent / "manifest.json"
    if bundle.is_file():
        try:
            ensure_rust_bin(json.loads(bundle.read_text(encoding="utf-8"))["version"])
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            print(f"Cannot install the native Lmemory engine: {exc}", file=sys.stderr)
            return 1
    return mcp_server.main(args)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
