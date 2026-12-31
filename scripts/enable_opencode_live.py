"""Explicit opt-in: install OpenCode 2.x capture for the existing local vault."""
import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vault", type=Path, required=True)
    parser.add_argument("--engine", type=Path, default=Path.home()/".local/bin/lmemory")
    parser.add_argument("--config-dir", type=Path, default=Path(os.environ.get("XDG_CONFIG_HOME",Path.home()/".config"))/"opencode")
    args = parser.parse_args()
    folder = args.config_dir / "plugins"
    folder.mkdir(parents=True, exist_ok=True)
    dest = folder/"lmemory-capture.js"
    if dest.is_symlink() or (dest.exists() and not dest.read_text().startswith("// OpenCode 2.x. Only the event envelope")):
        raise SystemExit("unmanaged plugin already present")
    script = Path(__file__).with_name("lmemory-opencode.mjs").read_text()
    script = script.replace('process.env.LMEMORY_RUST_BIN || join(homedir(), ".local", "bin", process.platform === "win32" ? "lmemory.exe" : "lmemory")',json.dumps(str(args.engine.absolute())))
    script = script.replace("const vault = process.env.LMEMORY_VAULT;", "const vault = "+json.dumps(str(args.vault.resolve()))+";")
    subprocess.run([args.engine, "--vault", args.vault, "capture", "enable-opencode-local"], check=True)
    with tempfile.NamedTemporaryFile("w", dir=folder, delete=False) as tmp:
        tmp.write(script)
    os.replace(tmp.name,dest)
    if dest.read_text()!=script:
        raise SystemExit("plugin readback failed")
    print(dest)

if __name__ == "__main__":
    main()
