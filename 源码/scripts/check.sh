#!/usr/bin/env bash
# 鹏派五笔 检查脚本：fmt --check → clippy -D warnings → test → 双架构 (x64/x86) 构建 → quick 候选可见性审计
# 用法： bash scripts/check.sh [--quick]   （--quick 跳过双架构构建；quick 审计始终运行，见 ../docs/candidate-visibility-rules.md，文档位于仓库根 docs/）
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

# ---- 基础 PATH ----
export PATH="/usr/bin:/bin:/c/Windows/System32:/c/Windows:$PATH"

# Rust/Cargo、MSVC 链接器与 MSVC 运行环境由调用方环境提供：
# CI 镜像已预装；本机请确保 `cargo` 在 PATH 中，或按 .cargo/config.toml.example 配置自定义工具链。

QUICK=0
[ "${1:-}" = "--quick" ] && QUICK=1

FAIL=0
run_step() {
  local name="$1"; shift
  echo "==== [$name] $*"
  if "$@"; then
    echo "---- [$name] OK"
  else
    echo "---- [$name] FAILED (exit $?)"
    FAIL=1
  fi
}

run_step "fmt"     cargo fmt --all -- --check
run_step "clippy"  cargo clippy --workspace --all-targets -- -D warnings
run_step "test"    cargo test --workspace

if [ "$QUICK" -eq 0 ]; then
  run_step "build-x64" cargo build --release --target x86_64-pc-windows-msvc
  run_step "build-x86" cargo build --release --target i686-pc-windows-msvc
  run_step "doc-sizes" bash scripts/check-readme-sizes.sh
  # L-10：与 cargo-fuzz 目标共用入口的重负载变异测试纳入默认门禁（release 下约 1 秒）
  run_step "fuzz-heavy-ppwb" cargo test --release -p pp-dict --test ppwb_format -- --ignored fuzz_mutation_harness_heavy
  run_step "fuzz-heavy-pppy" cargo test --release -p pp-dict --test pppy_format -- --ignored fuzz_mutation_harness_heavy
fi
run_step "e2e-gate" bash scripts/test-e2e-gate.sh
run_step "fuzz-lock" bash scripts/check-fuzz-lock.sh
if [ "${PP_RUN_E2E:-0}" = "1" ]; then
  if [ "$QUICK" -eq 0 ]; then
    run_step "e2e-no-window" bash scripts/e2e-check.sh
  else
    echo "[check] --quick 跳过可选 e2e（PP_RUN_E2E=1 仅在完整检查生效）"
  fi
else
  echo "[check] 可选 e2e 未启用（默认不执行；PP_RUN_E2E=1 完整检查时通过 e2e-check.sh 临时注册测试 DLL 并自动恢复原注册）"
fi

run_step "audit-quick" bash scripts/audit.sh quick

echo "ALLPASS========="
if [ "$FAIL" -eq 0 ]; then
  echo "[check] ALL PASS"
  exit 0
else
  echo "[check] FAILED"
  exit 1
fi
