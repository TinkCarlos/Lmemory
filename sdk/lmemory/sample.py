"""Sample vault builder delegating to `lmemory demo --viewer-sample`."""
from __future__ import annotations
import random, subprocess, sys
from pathlib import Path
from .cli import _find_rust_bin

WORDS = ("billing invoice retry deploy release rollback database migration cache queue worker backup restore alert "
         "dashboard latency timeout schema index budget vendor contract meeting planning review hiring onboarding "
         "security audit token session cookie webhook payment refund ledger report export import sync mobile desktop "
         "search ranking recall memory page topic customer support ticket sprint roadmap metric funnel pricing quota").split()

def build(root: Path, lang: str = "en") -> Path:
    rbin = _find_rust_bin()
    if not rbin:
        raise RuntimeError("lmemory Rust binary not found")
    res = subprocess.run([rbin, "demo", "--viewer-sample", str(root), "--lang", lang], capture_output=True, text=True, check=True)
    lines = [ln.strip() for ln in res.stdout.splitlines() if ln.strip()]
    return Path(lines[-1]) if lines else Path(root) / "vault"

def build_big(root: Path, pages: int = 10000, lang: str = "en", seed: int = 7) -> Path:
    rnd, vault = random.Random(seed), Path(root) / "vault-big"
    folders = ["02 Methods", "01 Projects", "05 Journal/Sessions", "03 Sources", "04 Done"]
    vault.mkdir(parents=True, exist_ok=True)
    (vault / "lmemory-zones.psv").write_text("@lang|en\n", encoding="utf-8")
    names = [f"{rnd.choice(WORDS)} {rnd.choice(WORDS)} {i}" for i in range(pages)]
    for i, name in enumerate(names):
        folder = vault / folders[i % len(folders)] / f"g{i // 500}"
        folder.mkdir(parents=True, exist_ok=True)
        body = " ".join(rnd.choice(WORDS) for _ in range(rnd.randint(40, 120)))
        links = " ".join(f"[[{names[rnd.randrange(pages)]}]]" for _ in range(rnd.randint(0, 3)))
        fm = f"---\ntitle: {name}\nstatus: {'superseded' if i % 97 == 0 else 'active'}\ndate: 2026-{1 + i % 12:02d}-{1 + i % 28:02d}\n"
        if i % 11 == 0:
            fm += f"session: s{i // 40}\n"
        (folder / f"{name}.md").write_text(f"{fm}---\n\n# {name}\n\n{body}\n\n{links}\n", encoding="utf-8")
    return vault
