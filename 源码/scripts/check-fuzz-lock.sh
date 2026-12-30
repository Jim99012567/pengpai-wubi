#!/usr/bin/env bash
# 锁定 fuzz 独立 Cargo.lock：验证 fuzz/Cargo.toml 与 Cargo.lock 一致，不在检查中改写锁文件。
# 优先用本地缓存离线校验；首次运行/CI 没有缓存索引时允许联网校验，但始终带 --locked。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
if [ ! -f fuzz/Cargo.lock ]; then
    echo "[fuzz-lock] 缺少 fuzz/Cargo.lock" >&2
    exit 1
fi
if cargo metadata --manifest-path fuzz/Cargo.toml --locked --offline --format-version 1 >/dev/null 2>&1; then
    echo "[fuzz-lock] PASS fuzz/Cargo.lock 与 fuzz/Cargo.toml 一致（locked/offline）"
elif cargo metadata --manifest-path fuzz/Cargo.toml --locked --format-version 1 >/dev/null; then
    echo "[fuzz-lock] PASS fuzz/Cargo.lock 与 fuzz/Cargo.toml 一致（locked，在线补齐索引）"
else
    echo "[fuzz-lock] FAIL Cargo.lock 缺失/过期（更新后需提交 fuzz/Cargo.lock）" >&2
    exit 1
fi
