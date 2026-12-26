#!/usr/bin/env bash
# 候选可见性审计包装：bash scripts/audit.sh [quick|full]
# 仅开发工具链；不读取真实用户词库/recent（synthetic-user/recent 为合成夹具）。
# 词典：PP_PINYIN_DICT 指定；未指定时用仓库公开 data/ 现场 build-pppy 到 target/audit/。
# 输出：默认 target/audit/<mode>.json（可用 PP_AUDIT_JSON 覆盖）；基线与失败策略见 ../docs/candidate-visibility-rules.md（仓库根 docs/）。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
export PATH="/usr/bin:/bin:/c/Windows/System32:/c/Windows:$PATH"
# Rust/Cargo 与 MSVC 工具链由调用方环境提供（CI 已预装；本机请配置后运行）。

MODE="${1:-quick}"
case "$MODE" in quick|full) ;; *) echo "用法: bash scripts/audit.sh [quick|full]" >&2; exit 2 ;; esac
TARGET="x86_64-pc-windows-msvc"
EXE="target/$TARGET/release/dict-builder.exe"
echo "[audit] build dict-builder ($TARGET)"
cargo build --release --target "$TARGET" -p dict-builder >/dev/null
DICT="${PP_PINYIN_DICT:-}"
if [ -z "$DICT" ] || [ ! -f "$DICT" ]; then
  mkdir -p target/audit
  DICT="target/audit/base_pinyin.pppy"
  if [ ! -f "$DICT" ]; then
    echo "[audit] explicit dict not found; building from repo public data"
    "$EXE" build-pppy --data-dir data/pinyin -o "$DICT" >/dev/null
  fi
fi
OUT="${PP_AUDIT_JSON:-target/audit/${MODE}.json}"
mkdir -p "$(dirname "$OUT")"
BASELINE="${PP_AUDIT_BASELINE:-scripts/audit-baseline.json}"
ARGS=()
if [ -n "$BASELINE" ]; then ARGS+=(--baseline "$BASELINE"); fi
echo "[audit] mode=$MODE dict=$DICT baseline=${BASELINE:-none} out=$OUT"
"$EXE" audit-visibility "--$MODE" --dict "$DICT" --data-dir data "${ARGS[@]}" --json "$OUT"
