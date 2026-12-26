#!/usr/bin/env bash
# L-10：完整 check 的可选真实 e2e（PP_RUN_E2E=1）包装器。
# 1) 备份当前机器级 TSF COM 注册路径；2) 以 --features test-overrides 构建 x64 测试 DLL；
# 3) 跑 e2e.sh --no-window --keep-reg；4) 无论成败恢复原注册并重建正常 release DLL。
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 2
TARGET="x86_64-pc-windows-msvc"
OUT="target/$TARGET/release"
INST="$ROOT/$OUT/pengpai-installer.exe"
CLSID="{7B1E9C2A-4D6F-4E8B-9C3A-6F2D8E1B4A70}"

reg_default() {
  MSYS2_ARG_CONV_EXCL="*" reg.exe query "HKLM\\SOFTWARE\\Classes\\CLSID\\$CLSID\\InprocServer32" /ve "$@" 2>/dev/null | tr -d "\r" | awk "/REG_SZ/ { sub(/^.*REG_SZ[[:space:]]+/, \"\"); print; exit }"
}
OLD64="$(reg_default /reg:64)"
OLD86="$(reg_default /reg:32)"
echo "[e2e-check] saved registration x64=[$OLD64] x86=[$OLD86]"

restore() {
  local rc=0
  if [ -n "${OLD64:-}" ] && [ -f "$OLD64" ]; then
    local args=(register --dll "$OLD64")
    if [ -n "${OLD86:-}" ] && [ -f "$OLD86" ]; then args+=(--dll-x86 "$OLD86"); fi
    if ! MSYS2_ARG_CONV_EXCL="*" "$INST" "${args[@]}" >/dev/null 2>&1; then echo "[e2e-check] WARN 恢复原注册失败"; rc=1; fi
  else
    if ! MSYS2_ARG_CONV_EXCL="*" "$INST" unregister >/dev/null 2>&1; then echo "[e2e-check] WARN 清理测试注册失败"; rc=1; fi
  fi
  if ! cargo build --release --target "$TARGET" >/dev/null 2>&1; then echo "[e2e-check] WARN 重建正常 release DLL 失败"; rc=1; fi
  return $rc
}
trap restore EXIT

echo "[e2e-check] build test-overrides x64 DLL"
if ! cargo build --release --target "$TARGET" -p pp-tsf --features test-overrides; then
  echo "[e2e-check] 测试 DLL 构建失败"
  exit 2
fi
bash scripts/e2e.sh --no-window --keep-reg --report target/e2e-gate-report.md
exit $?
