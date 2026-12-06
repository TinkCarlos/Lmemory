#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_BIN="${SCRIPT_DIR}/../../../target/release/lmemory"
if [ -n "${LMEMORY_RUST_BIN:-}" ] && [ -x "${LMEMORY_RUST_BIN}" ]; then
  exec "${LMEMORY_RUST_BIN}" route "$@"
elif [ -x "${REPO_BIN}" ]; then
  exec "${REPO_BIN}" route "$@"
elif [ -x "${HOME}/.local/bin/lmemory" ]; then
  exec "${HOME}/.local/bin/lmemory" route "$@"
fi
exec python3 "${SCRIPT_DIR}/route_knowledge.py" "$@"
