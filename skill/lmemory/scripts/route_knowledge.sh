#!/bin/sh
set -eu
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_BIN="${SCRIPT_DIR}/../../../target/release/lmemory"
if [ -n "${LMEMORY_RUST_BIN:-}" ] && [ -x "${LMEMORY_RUST_BIN}" ]; then
  exec "${LMEMORY_RUST_BIN}" route "$@"
elif [ -x "${REPO_BIN}" ]; then
  exec "${REPO_BIN}" route "$@"
elif [ -n "${HOME:-}" ] && [ -x "${HOME}/.local/share/lmemory/bin/lmemory" ]; then
  exec "${HOME}/.local/share/lmemory/bin/lmemory" route "$@"
elif [ -n "${HOME:-}" ] && [ -x "${HOME}/.local/bin/lmemory" ]; then
  exec "${HOME}/.local/bin/lmemory" route "$@"
fi
exec python3 "${SCRIPT_DIR}/route_knowledge.py" "$@"
