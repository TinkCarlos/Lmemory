#!/bin/sh
# The release assets, exactly as .github/workflows/release.yml attaches them, built into OUT (default: dist-release/):
#   dsh-lmemory-<version>.tgz, native engine archives, bootstrap.sh, bootstrap.ps1, Lmemory.mcpb, SHA256SUMS
# Then checks them: every release asset README.md / README.zh.md / docs link to is here, SHA256SUMS covers them, and
# the package holds what a release install runs (the router, the installer, the plugin, `lmemory` from sdk/, both
# templates, the English layout). Run it locally before tagging; the workflow runs the same script.
#   sh scripts/release_pack.sh [OUT] [--npm-only|--reuse]
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
OUT=${1:-$ROOT/dist-release}
mkdir -p "$OUT"
OUT=$(CDPATH= cd -- "$OUT" && pwd)
cd "$ROOT"
VER=$(python3 -c 'import json; print(json.load(open("package.json"))["version"])')
PKG="$OUT/dsh-lmemory-$VER.tgz"
if [ "${2:-}" != --reuse ]; then
  rm -f "$PKG"
  npm pack --silent --pack-destination "$OUT" >/dev/null
fi
fail=0
# 发布包里要有一行安装真正会跑的东西
LIST=$(python3 -c 'import sys, tarfile; print("\n".join(tarfile.open(sys.argv[1]).getnames()))' "$PKG")  # bsdtar 会转义中文名
for need in package/bin/lmemory-install.mjs package/scripts/bootstrap.py package/scripts/install.sh package/scripts/uninstall.sh package/scripts/lmemory package/scripts/lmemory_run.py \
            package/scripts/enable_opencode_live.py package/scripts/lmemory-opencode.mjs \
            package/scripts/host_config.py package/extras/shared-mcp/install.py package/extras/shared-mcp/shared.py \
            package/extras/antigravity/install_t3.py package/extras/antigravity/lmemory-agy.py \
            package/skill/lmemory/scripts/route_knowledge.sh package/skill/lmemory/scripts/mcp_server.py \
            package/skill/lmemory/scripts/zones_en.psv package/sdk/lmemory/cli.py package/sdk/lmemory/doctor.py \
            package/skill/lmemory/scripts/associate.py package/skill/lmemory/scripts/cocite.py \
            package/skill/lmemory/scripts/experience.py package/skill/lmemory/scripts/llm.py \
            package/skill/lmemory/scripts/skills.py package/skill/lmemory/scripts/kb.py \
            package/skill/lmemory/scripts/corrections.py package/skill/lmemory/scripts/capture_ledger.py \
            package/skill/lmemory/scripts/recollect.py package/skill/lmemory/scripts/compile_subconscious.py \
            package/skill/lmemory/scripts/learn_mentions.py package/skill/lmemory/scripts/lmemory_capture.py \
            package/sdk/lmemory/integrations/langgraph.py \
            package/sdk/lmemory/why.py package/sdk/lmemory/view.py package/sdk/lmemory/viewdata.py package/sdk/lmemory/sample.py \
            package/sdk/lmemory/view_ui/index.html package/sdk/lmemory/view_ui/app.js package/sdk/lmemory/view_ui/app.css \
            package/.claude-plugin/marketplace.json package/.claude-plugin/plugin.json package/hooks/hooks.json \
            package/scripts/build_mcpb.py package/extras/claude-desktop/manifest.json \
            package/template/Agent第二大脑.md package/template-zh/Agent第二大脑.md; do
  printf '%s\n' "$LIST" | grep -Fqx "$need" || { printf '%s\n' "FAIL the package has no $need" >&2; fail=1; }
done
[ "$fail" -eq 0 ] || exit 1
if [ "${2:-}" = --npm-only ]; then
  npm exec --offline --yes --package "$PKG" -- dsh-lmemory --help
  exit 0
fi

rm -f "$OUT/SHA256SUMS"
LOCAL_TARGET=""
if [ "${2:-}" = --reuse ]; then
  python3 scripts/pack_native.py "$OUT" --reuse
else
  python3 scripts/pack_native.py "$OUT"
  LOCAL_TARGET=$(python3 -c 'from scripts.pack_native import native_target; print(native_target())')
fi
cp scripts/bootstrap.sh scripts/bootstrap.ps1 "$OUT/"   # 一行安装从 releases/latest/download/ 取这两个，不取 main 上的
python3 scripts/build_mcpb.py --out "$OUT/Lmemory.mcpb" >/dev/null   # Claude Desktop 的一键扩展包
cd "$OUT"
if [ -n "${LOCAL_TARGET:-}" ]; then
  set -- "lmemory-v$VER-$LOCAL_TARGET.tar.gz"
else
  set -- lmemory-v"$VER"-*.tar.gz
fi
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "dsh-lmemory-$VER.tgz" "$@" bootstrap.sh bootstrap.ps1 Lmemory.mcpb > SHA256SUMS
else
  shasum -a 256 "dsh-lmemory-$VER.tgz" "$@" bootstrap.sh bootstrap.ps1 Lmemory.mcpb > SHA256SUMS
fi
cat SHA256SUMS

fail=0
# 文档里引用的每个发布附件都要在这里
for doc in "$ROOT/README.md" "$ROOT/README.zh.md" "$ROOT"/docs/*.md; do
  for asset in $(grep -o 'releases/latest/download/[A-Za-z0-9._-]*' "$doc" | sed 's#.*/##' | sort -u); do
    if [ ! -f "$OUT/$asset" ]; then
      printf '%s\n' "FAIL $(basename "$doc") links releases/latest/download/$asset, which the release does not attach" >&2
      fail=1
    fi
  done
done
# Serve the exact attachments locally and test clean installations without an injected engine.
python3 "$ROOT/scripts/install_smoke.py" "$OUT" --tag "v$VER" || fail=1
[ "$fail" -eq 0 ] || exit 1
printf '%s\n' "release assets OK in $OUT (version $VER)"
