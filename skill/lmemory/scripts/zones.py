#!/usr/bin/env python3
"""Thin zone helper forwarding to `lmemory zones` with layout helpers."""
from __future__ import annotations
import re, shutil
from pathlib import Path
from _rust_shim import exec_rust, run_rust

ZONES_FILE = "lmemory-zones.psv"
LEGACY_ZONES_FILE = "krouter-zones.psv"
EN_TABLE = Path(__file__).with_name("zones_en.psv")
_CJK = re.compile(r"[\u3000-\u303f\u4e00-\u9fff\uff01-\uff0f\uff1a-\uff20]")

def vault_table(vault: Path) -> Path:
    cur, leg = Path(vault) / ZONES_FILE, Path(vault) / LEGACY_ZONES_FILE
    return leg if not cur.exists() and leg.is_file() else cur

def lang(vault) -> str:
    p = vault_table(Path(vault))
    if p.is_file():
        for line in p.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.lower().startswith("@lang|"):
                return line.split("|", 1)[1].strip().lower()[:2] or "zh"
    return "zh"

def real(vault, default_rel: str) -> str:
    try:
        r = run_rust("zones", ["real", str(vault), default_rel])
        if r.returncode == 0 and r.stdout.strip():
            return str(Path(r.stdout.strip()).relative_to(Path(vault)))
    except Exception:
        pass
    return default_rel.strip("/")

def path(vault: Path, default_rel: str) -> Path:
    return Path(vault) / real(vault, default_rel)

def install_path(vault: Path, rel: str) -> Path:
    try:
        r = run_rust("zones", ["install-path", str(vault), rel])
        if r.returncode == 0 and r.stdout.strip():
            return Path(r.stdout.strip())
    except Exception:
        pass
    return Path(vault) / rel.strip("/")

def lay_out(template: Path, vault: Path, dry: bool = False, table: Path = EN_TABLE, alias_sample: Path | None = None) -> list[str]:
    rows = sorted([(a.strip().strip("/"), b.strip().strip("/")) for l in Path(table).read_text(encoding="utf-8").splitlines() if l.strip() and not l.lstrip().startswith(("#", "@")) and "|" in l for a, b in [l.split("|", 1)]], key=lambda p: -len(p[0]))
    swap = lambda r: next((d + r[len(s):] for s, d in rows if r == s or r.startswith(s + "/")), r.replace("\\", "/"))
    pairs = sorted({(x, y) for s, d in rows for x, y in ([(s, d)] + ([(s[:-3], d[:-3]), (Path(s).stem, Path(d).stem), (Path(s).name, Path(d).name)] if s.endswith(".md") else []))}, key=lambda p: -len(p[0]))
    added = []
    for src in sorted(Path(template).rglob("*")):
        if not src.is_file() or src.name == ".DS_Store":
            continue
        rel = swap(src.relative_to(template).as_posix())
        dst = install_path(vault, rel)
        if dst.exists():
            continue
        added.append(rel)
        if not dry:
            dst.parent.mkdir(parents=True, exist_ok=True)
            if src.suffix == ".md":
                txt = src.read_text(encoding="utf-8")
                for a, b in pairs: txt = txt.replace(a, b)
                dst.write_text(txt, encoding="utf-8")
            else:
                shutil.copy2(src, dst)
    zf = install_path(vault, ZONES_FILE)
    if not zf.exists():
        added.append(ZONES_FILE)
        if not dry: zf.parent.mkdir(parents=True, exist_ok=True); shutil.copy2(table, zf)
    arel = swap("90 系统文件/canonical_sources.psv")
    adst = install_path(vault, arel)
    if alias_sample is not None and Path(alias_sample).is_file() and not adst.exists():
        added.append(arel)
        if not dry:
            adst.parent.mkdir(parents=True, exist_ok=True)
            out = ["|".join([p[0], ";".join(a for a in p[1].split(";") if a and not _CJK.search(a)), swap(p[2]), p[3]]) if len(p := ln.split("|")) == 4 and not ln.startswith("#") else ln for ln in Path(alias_sample).read_text(encoding="utf-8").splitlines()]
            adst.write_text("\n".join(out) + "\n", encoding="utf-8")
    return added

def main(argv=None) -> int:
    return exec_rust("zones", argv)

if __name__ == "__main__":
    raise SystemExit(main())
