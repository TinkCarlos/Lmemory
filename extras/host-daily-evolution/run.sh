#!/bin/sh
# Self-evolution writer + nightly upkeep, run by the nightly job once it is installed (the one-line install asks first).
# Key = vault page *_API_KEY or an already-logged-in local CLI. No extra env file.
set -eu

DIR=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$DIR/../.." && pwd)
RESOLVE="$DIR/resolve.py"
BUNDLED_ROUTER="$ROOT/skill/lmemory/scripts/route_knowledge.sh"

if [ -n "${LMEMORY_VAULT:-}" ]; then OBSIDIAN_VAULT=$LMEMORY_VAULT; export OBSIDIAN_VAULT; unset LMEMORY_VAULT; fi
if [ -z "${OBSIDIAN_VAULT:-}" ]; then
  printf '%s\n' "Lmemory: LMEMORY_VAULT (or OBSIDIAN_VAULT) is not set. Timer on; distill skipped." >&2
  exit 0
fi

case "${LMEMORY_ROUTER:-}" in
  *obsidian-knowledge-router*) LMEMORY_ROUTER="" ;;
esac
export LMEMORY_ROUTER="${LMEMORY_ROUTER:-$BUNDLED_ROUTER}"
due_only=0
for arg in "$@"; do
  if [ "$arg" = "--if-due" ]; then due_only=1; fi
done

if [ "${LMEMORY_FORCE_PYTHON:-0}" != 1 ]; then
  for _rb in "${LMEMORY_RUST_BIN:-}" "$ROOT/target/release/lmemory" "$HOME/.local/share/lmemory/bin/lmemory" "$HOME/.local/bin/lmemory"; do
    if [ -n "$_rb" ] && [ -x "$_rb" ] && [ "$(dd if="$_rb" bs=1 count=2 2>/dev/null || true)" != "#!" ]; then
      if [ "$due_only" = 1 ] && ! "$_rb" --help 2>&1 | grep -q 'daily-evolution .*--if-due'; then
        continue
      fi
      exec "$_rb" --vault "$OBSIDIAN_VAULT" daily-evolution "$@"
    fi
  done
fi

if [ "$due_only" = 1 ]; then
  echo "Lmemory: no installed engine supports --if-due. Skipping automatic run." >&2
  exit 1
fi

for arg in "$@"; do
  if [ "$arg" = "--dry-run" ]; then
    exec python3 -B "$DIR/run.py" "$@"
  fi
done

rc=0
python3 "$RESOLVE" --exec || rc=$?

# Nightly upkeep after the seal. Runs with the job; LMEMORY_NIGHTLY=0 turns it off.
if [ "${LMEMORY_NIGHTLY:-1}" != 0 ]; then
  SK=$(dirname "$LMEMORY_ROUTER")
  [ -f "$SK/nightly.py" ] || SK="$ROOT/skill/lmemory/scripts"
  night_rc=0
  python3 "$SK/nightly.py" --vault "$OBSIDIAN_VAULT" >&2 || night_rc=$?
  if [ "$night_rc" -ne 0 ]; then
    printf '%s\n' "Lmemory: nightly runner failed (rc=$night_rc)" >&2
    [ "$rc" -ne 0 ] || rc=$night_rc
  fi
fi

exit "$rc"
