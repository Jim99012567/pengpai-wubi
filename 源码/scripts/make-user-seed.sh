#!/usr/bin/env bash
# 可复现默认用户种子（空开放种子，不含个人或第三方词库数据）。
# 以空文本 + 固定时间戳通过 ppwb-convert 生成合法空用户库快照；输入仅为仓库内脚本本身，
# 不读取本机私有词库/用户文件，不含第三方内容。输出哈希由 scripts/open-seed.sha256 锁定。
# 输出：target/dist/seed/defaults.ppjb / defaults.ppwb（安装时随包放 dict/，首次运行复制到用户词库）
# 用法: bash scripts/make-user-seed.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="/usr/bin:/bin:/c/Windows/System32:/c/Windows:$PATH"

T_X64="target/x86_64-pc-windows-msvc/release"
CONV="$T_X64/ppwb-convert.exe"
OUT="target/dist/seed"
TMP="target/dist/seed_build"

if [ ! -f "$CONV" ]; then
  echo "[fail] 缺少 $CONV（先 cargo build --release --target x86_64-pc-windows-msvc -p pp-convert）" >&2
  exit 1
fi

rm -rf "$TMP"
mkdir -p "$TMP/store" "$OUT"
: > "$TMP/empty.tsv"
echo "[seed] M-17 以开放空文本生成默认用户种子（无第三方/个人词库输入，固定 now=1790000000）..."
"$CONV" import "$TMP/empty.tsv" --format auto --user-dir "$TMP/store" --report "$TMP/import-report.json" --now 1790000000 --quiet
if [ ! -f "$TMP/store/user.ppjb" ] || [ ! -f "$TMP/store/user.ppwb" ]; then
  echo "[fail] 未生成用户词库快照" >&2
  exit 1
fi
cp "$TMP/store/user.ppjb" "$OUT/defaults.ppjb"
cp "$TMP/store/user.ppwb" "$OUT/defaults.ppwb"
( cd "$OUT" && sha256sum -c "$ROOT/scripts/open-seed.sha256" )
rm -rf "$TMP"
echo "[ok] open empty seed: $OUT/defaults.ppjb ($(stat -c%s "$OUT/defaults.ppjb") B) / defaults.ppwb ($(stat -c%s "$OUT/defaults.ppwb") B)"
