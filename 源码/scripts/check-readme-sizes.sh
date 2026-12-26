#!/usr/bin/env bash
# 校验 README 声明的 TSF DLL 体积与 release 实际产物一致，防止体积红线文档漂移。
# 由 scripts/check.sh 在完整构建（非 --quick）后调用。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

X64_BIN="target/x86_64-pc-windows-msvc/release/pp_tsf.dll"
X86_BIN="target/i686-pc-windows-msvc/release/pp_tsf.dll"
for f in "$X64_BIN" "$X86_BIN" README.md; do
  if [ ! -f "$f" ]; then
    echo "[doc-sizes] 缺少 $f（完整构建后重试）"
    echo "[doc-sizes] FAIL"
    exit 1
  fi
done

fmt() {
  local s="$1" out=""
  while [ "${#s}" -gt 3 ]; do
    out=",${s: -3}$out"
    s="${s%???}"
  done
  printf '%s' "$s$out"
}

x64=$(stat -c %s "$X64_BIN")
x86=$(stat -c %s "$X86_BIN")
x64f=$(fmt "$x64")
x86f=$(fmt "$x86")
summary=$(grep -m1 'DLL 体积 x64 ' README.md || true)
table=$(grep -m1 '^| TSF DLL x64 / x86 |' README.md || true)
case "$summary" in
  *"x64 ${x64f} B"*"x86 ${x86f} B"*) ;;
  *) echo "[doc-sizes] README 概览与实测不一致：期望 x64=${x64f} B / x86=${x86f} B"; echo "[doc-sizes] 实际行：$summary"; echo "[doc-sizes] FAIL"; exit 1 ;;
esac
case "$table" in
  *"**${x64f} B / ${x86f} B**"*) ;;
  *) echo "[doc-sizes] README 指标表与实测不一致：期望 **${x64f} B / ${x86f} B**"; echo "[doc-sizes] 实际行：$table"; echo "[doc-sizes] FAIL"; exit 1 ;;
esac
echo "[doc-sizes] PASS x64=${x64f} B x86=${x86f} B（README 两处声明与 release 产物一致）"
