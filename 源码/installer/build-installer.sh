#!/usr/bin/env bash
# 鹏派五笔安装器构建脚本（T4.1）
# 用法: bash installer/build-installer.sh [--no-build]
#   1) 检查/构建 x64+x86 release 产物（--no-build 则要求已存在）；
#   2) 生成暂存目录 target/dist/PengPaiWubi/（x64/x86 DLL、设置程序、转换器、安装器自身、
#      内置词库 dict/base_wubi86.ppwb+base_pinyin.pppy、licenses/）；
#   3) 生成 SHA256SUMS.txt；
#   4) 若找到 Inno Setup 6（ISCC.exe 环境变量 / PATH / 常见安装目录），
#      编译 installer/PengPaiWubi.iss 产出 target/dist/PengPaiWubi-Setup-<版本>-<渠道>.<构建号>.exe；
#      否则给出 [skip] 说明并保留 staging（pengpai-installer.exe install 可直接用 staging 安装）。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="/usr/bin:/bin:/c/Windows/System32:/c/Windows:$PATH"

DO_BUILD=1
if [ "${1:-}" = "--no-build" ]; then DO_BUILD=0; fi

T_X64="target/x86_64-pc-windows-msvc/release"
T_X86="target/i686-pc-windows-msvc/release"
STAGE="target/dist/PengPaiWubi"
VERSION="$(awk '/^\[workspace\.package\]/{inpkg=1;next} /^\[/{inpkg=0} inpkg && /^version[[:space:]]*=/{gsub(/"/, ""); sub(/^version[[:space:]]*=[[:space:]]*/, ""); print; exit}' Cargo.toml)"
if [ -z "$VERSION" ]; then
  echo "[fail] 无法从 Cargo.toml [workspace.package] 读取版本号" >&2
  exit 1
fi
# 渠道门禁：公开仓库源码默认只能构建 open 渠道；构建号由发布工具传入，默认 1。
EXPECTED_CHANNEL="open"
CHANNEL="${PP_CHANNEL:-$EXPECTED_CHANNEL}"
if [ "$CHANNEL" != "$EXPECTED_CHANNEL" ]; then
  echo "[fail] 本仓库只能构建 $EXPECTED_CHANNEL 渠道（收到 PP_CHANNEL=$CHANNEL）" >&2
  exit 1
fi
BUILD_NUMBER="${PP_BUILD_NUMBER:-1}"
case "$BUILD_NUMBER" in ''|*[!0-9]*) echo "[fail] PP_BUILD_NUMBER 必须是非负整数: $BUILD_NUMBER" >&2; exit 1;; esac
BUILD_LABEL="${VERSION}-${CHANNEL}.${BUILD_NUMBER}"
SETUP_NAME="PengPaiWubi-Setup-${BUILD_LABEL}.exe"

need_files=(
  "$T_X64/pp_tsf.dll"
  "$T_X86/pp_tsf.dll"
  "$T_X64/PengPaiSettings.exe"
  "$T_X64/PengPaiTray.exe"
  "$T_X64/ppwb-convert.exe"
  "$T_X64/pengpai-installer.exe"
)
missing=0
for f in "${need_files[@]}"; do
  [ -f "$f" ] || missing=1
done
if [ "$missing" -eq 1 ]; then
  if [ "$DO_BUILD" -eq 1 ]; then
    echo "[build] 缺少 release 产物，开始构建（x64 + x86）..."
    cargo build --release --target x86_64-pc-windows-msvc \
      -p pp-tsf -p pp-settings -p pp-tray -p pp-convert -p pp-installer
    cargo build --release --target i686-pc-windows-msvc -p pp-tsf
  else
    echo "[fail] 缺少 release 产物且指定 --no-build（先运行 scripts/check.sh 或本脚本不带 --no-build）" >&2
    exit 1
  fi
fi

echo "[build] 生成暂存目录 $STAGE"
rm -rf "$STAGE"
mkdir -p "$STAGE/x64" "$STAGE/x86" "$STAGE/dict" "$STAGE/licenses"
cp "$T_X64/pp_tsf.dll" "$STAGE/x64/PengPaiTSF.dll"
cp "$T_X86/pp_tsf.dll" "$STAGE/x86/PengPaiTSF.dll"
cp "$T_X64/PengPaiSettings.exe" "$STAGE/PengPaiSettings.exe"
cp "$T_X64/PengPaiTray.exe" "$STAGE/PengPaiTray.exe"
cp "$T_X64/ppwb-convert.exe" "$STAGE/ppwb-convert.exe"
cp "$T_X64/pengpai-installer.exe" "$STAGE/pengpai-installer.exe"
# 安装根目录 pengpai.ico = TSF 语言配置 IconFile（任务栏 EN/中 旁品牌小鸟）与托盘同款：
# assets/brand/tray.ico 为冰川蓝底托盘/语言栏图标；
# 透明 assets/brand/pengpai.ico 仅用于 EXE/Settings 图标资源，不用于该 profile 图标。
cp "assets/brand/tray.ico" "$STAGE/pengpai.ico"
"$T_X64/ppwb-convert.exe" build all --data-dir data --out-dir "$STAGE/dict" --quiet
cp data/wubi86/phrases.pphr "$STAGE/dict/base_phrases.pphr"
cp data/pinyin/pinyin_chars.pack "$STAGE/dict/pinyin_chars.pack"
cp data/s2t/s2t.tsv "$STAGE/dict/base_s2t.tsv"
# 默认词库种子（空开放种子，首次运行自动复制到用户词库）
SEED_DIR="target/dist/seed"
if [ ! -f "$SEED_DIR/defaults.ppjb" ] || [ ! -f "$SEED_DIR/defaults.ppwb" ]; then
  bash scripts/make-user-seed.sh
fi
cp "$SEED_DIR/defaults.ppjb" "$STAGE/dict/defaults.ppjb"
cp "$SEED_DIR/defaults.ppwb" "$STAGE/dict/defaults.ppwb"
# 发布校验种子为可复现空开放种子（SHA-256 锁定，禁止夹带个人或第三方词库数据）
( cd "$STAGE/dict" && sha256sum -c "$ROOT/scripts/open-seed.sha256" )
cp data/LICENSES/* "$STAGE/licenses/"
for extra in README.md CHANGELOG.md; do
  [ -f "$extra" ] && cp "$extra" "$STAGE/$extra"
done
# GPL-3.0-only：随发行物附带许可证全文
if [ -f "$ROOT/../LICENSE" ]; then
  cp "$ROOT/../LICENSE" "$STAGE/LICENSE"
else
  echo "[fail] 缺少仓库根 LICENSE（GPL-3.0-only 全文）" >&2
  exit 1
fi
REPO_ROOT="$(cd "$ROOT/.." && pwd)"
COMMIT="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
BRANCH="$(git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
if [ -n "$(git -C "$REPO_ROOT" status --porcelain -- 源码 2>/dev/null)" ]; then SOURCE_CLEAN=false; else SOURCE_CLEAN=true; fi
BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
if [ "$CHANNEL" = "open" ]; then FEATURES="text-import-only"; else FEATURES="full"; fi
if [ "$CHANNEL" = "open" ] && [ "${PP_BINARY_SANITIZED:-false}" = "true" ]; then BINARY_SANITIZED=true; else BINARY_SANITIZED=false; fi
cat > "$STAGE/BUILD-INFO.txt" <<EOF
product=PengPaiWubi
channel=$CHANNEL
version=$VERSION
build_number=$BUILD_NUMBER
build_label=$BUILD_LABEL
branch=$BRANCH
commit=$COMMIT
source_clean=$SOURCE_CLEAN
built_at=$BUILT_AT
features=$FEATURES
binary_paths_sanitized=$BINARY_SANITIZED
EOF

( cd target/dist && find PengPaiWubi -type f | sort | while IFS= read -r f; do sha256sum "$f"; done > SHA256SUMS.txt )
echo "[ok] staging: $ROOT/$STAGE（$(find "$STAGE" -type f | wc -l | tr -d ' ') 个文件）"
echo "[ok] build-info: $STAGE/BUILD-INFO.txt（channel=$CHANNEL label=$BUILD_LABEL commit=$COMMIT clean=$SOURCE_CLEAN）"
echo "[ok] checksums: $ROOT/target/dist/SHA256SUMS.txt"

ISCC_FOUND="${ISCC:-}"
if [ "${PP_STAGE_ONLY:-0}" = "1" ]; then
  ISCC_FOUND=""
elif [ -z "$ISCC_FOUND" ]; then
  for cand in \
    "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" \
    "/c/Program Files/Inno Setup 6/ISCC.exe" \
    ; do
    if [ -f "$cand" ]; then ISCC_FOUND="$cand"; break; fi
  done
  if [ -z "$ISCC_FOUND" ] && command -v iscc >/dev/null 2>&1; then
    ISCC_FOUND="$(command -v iscc)"
  fi
fi

if [ -n "$ISCC_FOUND" ] && [ -f "$ISCC_FOUND" ]; then
  echo "[build] 编译 Inno Setup: $ISCC_FOUND（MyAppVersion=$BUILD_LABEL）"
  # Git Bash/MSYS 会把 /DMyAppVersion=... 当成 Unix 路径转换，导致 ISCC 收到两个脚本文件名；仅对该命令禁用参数路径转换。
  MSYS2_ARG_CONV_EXCL='*' "$ISCC_FOUND" "/DMyAppVersion=$BUILD_LABEL" "installer/PengPaiWubi.iss"
  if [ ! -f "target/dist/$SETUP_NAME" ]; then
    echo "[fail] ISCC 未生成预期安装包 target/dist/$SETUP_NAME" >&2
    exit 1
  fi
  # Setup 必须等 ISCC 编译完成后再入校验和；暂存清单仍只覆盖 staging（供 portable 使用）。
  ( cd target/dist && sha256sum "$SETUP_NAME" SHA256SUMS.txt > RELEASE-SHA256SUMS.txt )
  echo "[ok] installer: $ROOT/target/dist/$SETUP_NAME"
  echo "[ok] release checksums: $ROOT/target/dist/RELEASE-SHA256SUMS.txt（含安装包 EXE 与暂存清单）"
else
  echo "[skip] 未找到 Inno Setup 6（ISCC.exe）：已生成 staging 与 SHA256SUMS；"
  echo "       安装 Inno Setup 6 后设置 ISCC=... 或运行本脚本即可产出 target/dist/$SETUP_NAME"
fi
