"""Thin Python forwarding shim to the native Rust `lmemory` engine."""

from __future__ import annotations

import hashlib
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[3]


def find_rust_bin(*, include_path: bool = True) -> str | None:
    if os.environ.get("LMEMORY_FORCE_PYTHON") == "1":
        return None
    here = Path(__file__).resolve().parent
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    cands = [
        os.environ.get("LMEMORY_RUST_BIN", ""),
        str(_REPO_ROOT / "target" / "release" / exe),
        str(here / "bin" / exe),
        str(Path.home() / ".local" / "share" / "lmemory" / "bin" / exe),
        # Windows Python launchers are .exe files too. Only trust known or explicit engine paths there.
        str(Path.home() / ".local" / "bin" / exe) if os.name != "nt" else "",
        (shutil.which("lmemory") or "") if include_path and os.name != "nt" else "",
    ]
    for raw in cands:
        if not raw:
            continue
        p = Path(raw).expanduser()
        try:
            if p.is_file() and os.access(p, os.X_OK):
                with p.open("rb") as fh:
                    if fh.read(2) not in (b"", b"#!"):
                        return str(p)
        except OSError:
            continue
    return None


def native_target() -> str:
    system = {"Darwin": "darwin", "Linux": "linux", "Windows": "win32"}.get(platform.system(), "")
    arch = {"arm64": "arm64", "aarch64": "arm64", "amd64": "x64", "x86_64": "x64"}.get(platform.machine().lower(), "")
    if not system or not arch or (system == "win32" and arch != "x64"):
        raise ValueError(f"no prebuilt Lmemory engine for {platform.system()} {platform.machine()}; build with cargo build --release")
    return f"{system}-{arch}"


def _probe_version(binary: Path) -> str:
    probe = subprocess.run([str(binary), "--version"], capture_output=True, text=True, timeout=15)
    version = probe.stdout.strip()
    if probe.returncode != 0 or not version.startswith("lmemory "):
        raise ValueError("the native Lmemory engine did not start")
    return version


def _safe_release_url(value: str) -> bool:
    url = urllib.parse.urlsplit(value)
    return url.scheme == "https" or (
        url.scheme == "http" and url.hostname in {"127.0.0.1", "::1", "localhost"}
    )


def ensure_rust_bin(version: str) -> str:
    """Acquire a verified native executable before an installer or package first use."""
    if os.environ.get("LMEMORY_FORCE_PYTHON") == "1":
        raise ValueError("Lmemory requires the native engine; unset LMEMORY_FORCE_PYTHON")
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?", version):
        raise ValueError("invalid Lmemory release version")
    existing = find_rust_bin(include_path=False)
    exe = "lmemory.exe" if os.name == "nt" else "lmemory"
    dest = Path.home() / ".local" / "share" / "lmemory" / "bin" / exe
    pinned = os.environ.get("LMEMORY_RUST_BIN")
    if pinned and existing != str(Path(pinned).expanduser()):
        raise ValueError("LMEMORY_RUST_BIN must name an executable native engine")
    expected = f"lmemory {version}"
    if existing:
        if _probe_version(Path(existing)) != expected:
            if pinned or Path(existing) not in (dest, Path.home() / ".local/bin" / exe):
                raise ValueError(f"expected {expected}; rebuild the specified native engine")
            existing = None
        elif Path(existing) == dest:
            return existing
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".lmemory-", dir=dest.parent) as work:
        candidate = Path(work) / exe
        if existing:
            shutil.copyfile(existing, candidate)
        else:
            asset = f"lmemory-v{version}-{native_target()}.tar.gz"
            base = (os.environ.get("LMEMORY_RELEASE_BASE") or
                    f"https://github.com/TinkCarlos/Lmemory/releases/download/v{version}").rstrip("/")
            if not _safe_release_url(base):
                raise ValueError("LMEMORY_RELEASE_BASE must use HTTPS or loopback HTTP")
            with urllib.request.urlopen(f"{base}/SHA256SUMS", timeout=20) as sums:
                if not _safe_release_url(sums.geturl()):
                    raise ValueError("unsafe redirect for release checksums")
                entries = [line.split() for line in sums.read(64 * 1024).decode("ascii").splitlines()]
            hashes = [row[0].lower() for row in entries if len(row) == 2 and row[1].lstrip("*") == asset]
            if len(hashes) != 1 or not re.fullmatch(r"[0-9a-f]{64}", hashes[0]):
                raise ValueError(f"no valid SHA-256 for {asset}")
            archive = Path(work) / asset
            digest = hashlib.sha256()
            with urllib.request.urlopen(f"{base}/{asset}", timeout=60) as response, archive.open("wb") as out:
                if not _safe_release_url(response.geturl()):
                    raise ValueError("unsafe redirect for native archive")
                for chunk in iter(lambda: response.read(1024 * 1024), b""):
                    digest.update(chunk)
                    out.write(chunk)
            if digest.hexdigest() != hashes[0]:
                raise ValueError(f"SHA-256 mismatch for {asset}")
            try:
                with tarfile.open(archive, "r:gz") as tgz:
                    members = tgz.getmembers()
                    if len(members) != 1 or members[0].name != exe or not members[0].isfile():
                        raise ValueError(f"invalid native archive: {asset}")
                    with tgz.extractfile(members[0]) as binary, candidate.open("wb") as out:
                        shutil.copyfileobj(binary, out)
            except tarfile.TarError as exc:
                raise ValueError(f"invalid native archive: {asset}") from exc
        candidate.chmod(0o755)
        reported = _probe_version(candidate)
        if reported != expected:
            raise ValueError("the native Lmemory engine did not report the expected version")
        os.replace(candidate, dest)
    if _probe_version(dest) != expected:
        raise ValueError("installed engine version mismatch")
    return str(dest)


def exec_rust(subcmd: str, args: list[str] | None = None) -> int:
    rbin = find_rust_bin()
    if not rbin:
        print("lmemory native Rust binary not found; build with `cargo build --release` or set LMEMORY_RUST_BIN", file=sys.stderr)
        return 1
    argv = [subcmd] + (list(sys.argv[1:]) if args is None else list(args))
    if args is None and os.name != "nt":
        os.execv(rbin, [rbin, *argv])
    return subprocess.run([rbin, *argv]).returncode


def run_rust(subcmd: str, args: list[str] | None = None, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    rbin = find_rust_bin()
    if not rbin:
        raise RuntimeError("lmemory native Rust binary not found")
    argv = [rbin, subcmd] + list(args or [])
    return subprocess.run(argv, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL)
