#!/usr/bin/env python3
"""Package this runner's release engine under the name used by both installers."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "skill/lmemory/scripts"))


def native_target() -> str:
    from _rust_shim import native_target as detect_target
    return detect_target()


def source_hash() -> str:
    digest = hashlib.sha256()
    files = {ROOT / name for name in ("Cargo.toml", "Cargo.lock", "build.rs")}
    for src in (ROOT / "src").rglob("*.rs"):
        files.add(src)
        for name in re.findall(r'include_(?:bytes|str)!\("([^"]+)"\)', src.read_text(encoding="utf-8")):
            files.add((src.parent / name).resolve())
    for file in sorted(files, key=lambda f: f.as_posix()):
        digest.update(file.relative_to(ROOT).as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(file.read_bytes()).digest())
    return digest.hexdigest()


def verify_archive(asset: Path) -> str:
    exe = "lmemory.exe" if asset.name.endswith("-win32-x64.tar.gz") else "lmemory"
    with tarfile.open(asset, "r:gz") as archive:
        members = archive.getmembers()
        if len(members) != 1 or not members[0].isfile() or members[0].name != exe:
            raise ValueError(f"Invalid engine archive: {asset}")
        info = members[0]
        with archive.extractfile(info) as binary:
            digest = hashlib.sha256(binary.read()).hexdigest()
        if info.pax_headers.get("LMEMORY.sha256") != digest or info.pax_headers.get("LMEMORY.source") != source_hash():
            raise ValueError(f"Engine or source digest does not match: {asset}")
    return digest


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--reuse", action="store_true", help="keep the archive built on another runner")
    args = parser.parse_args()
    version = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    asset = args.out / f"lmemory-v{version}-{native_target()}.tar.gz"
    if args.reuse:
        if not asset.is_file():
            parser.error(f"CI native artifact missing: {asset}")
        for item in sorted(args.out.glob(f"lmemory-v{version}-*.tar.gz")):
            print(item, verify_archive(item))
        return
    inputs = source_hash()
    subprocess.run(["cargo", "build", "--release", "--locked", "--target-dir", str(ROOT / "target")],
                   cwd=ROOT, check=True)
    binary = ROOT / "target" / "release" / exe
    if not binary.is_file():
        parser.error(f"native release engine missing: {binary}; run cargo build --release --locked")
    if subprocess.check_output([str(binary), "--version"], text=True, timeout=15).strip() != f"lmemory {version}":
        parser.error(f"{binary} does not report lmemory {version}")
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        staged = Path(temp) / asset.name
        with tarfile.open(staged, "w:gz", compresslevel=6) as archive:
            info = archive.gettarinfo(str(binary.resolve()), arcname=exe)
            info.pax_headers = {"LMEMORY.sha256": digest, "LMEMORY.source": inputs}
            with binary.open("rb") as binary_file:
                archive.addfile(info, binary_file)
        if verify_archive(staged) != digest:
            parser.error("Archive contents differ from the release build")
        staged.replace(asset)
    print(asset, digest)


if __name__ == "__main__":
    main()
