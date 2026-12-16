"""`lmemory ask|why|view|status|doctor|note|kb|demo|mcp`: the same lookups from a terminal, an explanation of one, a read-only page about the memory, a one-verdict check, the knowledge base, and the MCP server."""

from __future__ import annotations

import argparse
import os
import subprocess
import sys

from . import ROUTES, __version__, _rust_bin as _find_rust_bin, router_dir


def env_lang() -> str:
    """en or zh from LC_ALL / LC_MESSAGES / LANG (the first one set; C and POSIX say nothing); en when none does."""
    for var in ("LC_ALL", "LC_MESSAGES", "LANG"):
        val = os.environ.get(var, "").strip().lower()
        if val and val.split(".")[0] not in ("c", "posix"):
            return "zh" if val.startswith("zh") else "en"
    return "en"


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="lmemory", description="Ask your Lmemory memory from a terminal.")
    ap.add_argument("--version", action="version", version=f"lmemory {__version__}")
    ap.add_argument("--vault", default=None, help="the memory folder (default: the installed one)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("ask", help="look a question up")
    a.add_argument("question")
    a.add_argument("--route", default="search", choices=ROUTES)
    w = sub.add_parser("why", help="explain how a lookup came out: the alias or words that matched, why each page sits where it does, "
                                   "why the confidence is that, what came along a connection, what replaced what (read only)")
    w.add_argument("question")
    w.add_argument("--lang", choices=("en", "zh"), default=None, help="language of the explanation (default: the memory's)")
    w.add_argument("--json", action="store_true", help="the structured explanation instead of text")
    v = sub.add_parser("view", help="a read-only page about the memory on this machine: pages, connections, experience cards, "
                                    "what last night did, and a box that runs `why` (prints the address; add --open to open it)")
    v.add_argument("--port", type=int, default=0, help="port on 127.0.0.1 (default: a free one)")
    v.add_argument("--open", action="store_true", help="also open the address in the default browser (nothing opens without this)")
    v.add_argument("--demo", action="store_true", help="show a throwaway sample memory instead of yours")
    v.add_argument("--lang", choices=("en", "zh"), default=None, help="language of the --demo memory")
    v.add_argument("--verbose", action="store_true", help="log each request to stderr")
    sub.add_parser("status", help="health of the memory and the nightly job (the raw receipt)")
    doc = sub.add_parser("doctor", help="one verdict: OK, or what is missing and the command that fixes it")
    doc.add_argument("--json", action="store_true", help="structured doctor-v1 JSON report")
    n = sub.add_parser("note", help="write one line into the memory")
    n.add_argument("text")
    n.add_argument("--kind", default="note", choices=("decision", "correction", "note"))
    d = sub.add_parser("demo", help="decide, change your mind, ask: on a throwaway memory, no install, no key")
    d.add_argument("--lang", choices=("en", "zh"), default=env_lang())
    d.add_argument("--keep", action="store_true", help="keep the demo memory to look at")
    k = sub.add_parser("kb", help="the knowledge base: declare reference folders (add / remove / list), see folders that "
                                  "look like reference material (suggest), import a PDF, Word or HTML file (import)")
    k.add_argument("rest", nargs=argparse.REMAINDER)
    m = sub.add_parser("mcp", help="run the MCP server (stdio; --http for a team server)")
    m.add_argument("rest", nargs=argparse.REMAINDER)
    return ap


def main(argv: list[str] | None = None) -> int:
    eff_argv = list(sys.argv[1:] if argv is None else argv)
    rust_bin = _find_rust_bin()
    if rust_bin is None:
        if not eff_argv or eff_argv in (["--help"], ["-h"], ["--version"]):
            build_parser().parse_args(eff_argv)
        sys.path.insert(0, str(router_dir()))
        from _rust_shim import ensure_rust_bin

        try:
            rust_bin = ensure_rust_bin(__version__)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            print(f"Cannot install the native Lmemory engine: {exc}", file=sys.stderr)
            return 1
    if argv is None and os.name != "nt":
        os.execv(rust_bin, [rust_bin, *eff_argv])
    return subprocess.run([rust_bin, *eff_argv]).returncode


if __name__ == "__main__":
    raise SystemExit(main())
