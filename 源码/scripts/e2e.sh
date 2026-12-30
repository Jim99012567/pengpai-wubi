#!/usr/bin/env bash
# T0.6 TSF 端到端测试脚本（骨架，可重复执行）。
#
# 用法:
#   bash scripts/e2e.sh [--build] [--keep-reg] [--no-window] [--report <path>]
#     --build       强制先 cargo build release（本机工具链环境同 scripts/check.sh）
#     --keep-reg    跑完保留注册态（默认跑完调用 pengpai-installer unregister）
#     --no-window   跳过 edit/richedit 窗口宿主用例与 T2.9 矩阵
#     --report <p>  指定 PASS 报告输出路径（默认 target/e2e-report.md）
#
# 流程:
#   1) 定位 x64 release 产物（tsf-host.exe / pengpai-installer.exe / pp_tsf.dll），缺失则自动构建；
#   2) pengpai-installer register --dll <pp_tsf.dll>（写 HKLM，需要管理员权限）；
#   3) store 宿主 + --inject direct：免桌面直连通道（自建 ITextStoreACP + ITfContext，按 TSF 门控
#      OnTestKeyDown→OnKeyDown 直调按键）跑五笔引擎按键用例矩阵（T2.3 起为真实码表：全码/词组/简码/数字/
#      翻页/标点/退格/取消/数字后句点）+ `--test t22`（T2.2 生命周期/compartment/焦点事件自测）+
#      `--test t23`（T2.3 按键管线：Test/Exec 一致计数、单按切中英写回 compartment 等）+
#      `--test t24`（T2.4 组合串与编辑会话：显示属性 provider/下划线设置与清除、caret_back 光标回退、
#      失焦/反激活提交首选、只读/上下文禁用/密码输入范围放行、同步锁被拒→异步降级）+
#      `--test t25`（T2.5 pp-ui 候选窗渲染器实屏自测：D2D+DirectWrite→DIB→UpdateLayeredWindow、
#      变化才画统计、150% DPI、屏幕截取与 DIB 快照逐像素一致、不抢焦点；不依赖 TSF 注入）+
#      `--test t26`（T2.6 候选窗行为：显示/隐藏时机、GetTextExt 定位/翻转/工作区夹取、鼠标点选/
#      滚轮/箭头翻页、只读不显示、WM_DISPLAYCHANGE/WM_DPICHANGED 消息、不抢焦点）+
#      `--test t27`（T2.7 语言栏与状态条：Ctrl+Shift+S 显隐、实屏像素、4 按钮点击切模式/启动设置、
#      拖动保存坐标、外部改 config 热重载、语言栏项信息/图标像素/ITfMenu 菜单/左键切中英同步、
#      菜单启动设置/词库/关于、反激活清理；配置隔离到进程临时文件）+
#      `--test t28`（T2.8 混输接入界面与模式：真实 pppy 词典懒加载、候选窗拼音蓝/首项红像素、
#      `(全码)` 提示、`'` 音节分隔/回退第三候选、标点自动上屏、32 长度上限+蜂鸣、配置重载关闭/恢复
#      混输即时生效、全半角/标点经引擎统一输出；需 PP_PPY_PATH 或自动现场构建 pppy）；
#      `--test t30`（T2.10 用户词库持久化：独立临时 PP_USER_DIR，真实学习/自动造词、工作线程落盘、
#      两个子进程宿主分别学词/忘词后合并、保存中强杀 writer 不损坏、重启保留、Deactivate 同步收尾）+
#      `--test t35`（T3.5 标点表/全半角/简繁与状态条一致：Ctrl+. 切标点与状态条像素变化、点击状态条
#      按钮驱动引擎输出、Shift+Space 全角字母/数字/空格/标点、标点表样例/自动配对/数字后句号/
#      `wq,` 自动上屏、配置热重载关闭·恢复、简繁配置/快捷键切换与输出转换）+
#      `--test t36`（T3.6 造词面板：Ctrl+Shift+Z 无激活分层面板可见/不抢焦点、本地五笔组合词条、
#      Tab 切编码/退格/空词条报错/Esc/快捷键开关、保存落盘 `user.ppjb+user.ppwb` 并即时可选）；
#      锁屏/远程会话也可用；
#   4) T2.9 矩阵（`--matrix --host edit|richedit|webview2`）：每个宿主进程内跑 20+ 场景
#      （空格/数字/翻页/标点/回车/Esc/退格/Ctrl 单按/Shift+Space 全半角/失焦/组合中切输入法/
#      密码框/只读/混输/`'`/Z/鼠标点选），每例重置文本/焦点/模式；输出 CASE 行与 summary；
#      详细每例结果写入 PASS 报告；
#   5) edit / richedit / webview2 窗口宿主 + --inject auto：真实桌面上走 SendInput 的端到端（两词上屏、
#      Ctrl 单按切英文、组合串更新显示）；若输出 inject_unavailable=desktop_input_required 则记 SKIP；
#   6) 退出时反注册（--keep-reg 或 KEEP_REG=1 时跳过）；同时生成 PASS 报告（默认 target/e2e-report.md，
#      `--report <path>` 覆盖）。
#   用例数：store 按键矩阵 11 + store t22/t23/t24/t26/t27/t28/t30/t35/t36 自测 9 + ui t25 自测 1 +
#   矩阵 3（edit 26 / richedit 25 / webview2 25 = 76 例）+ 窗口宿主 6（edit×2/richedit×2/webview2×2）
#   = 30（锁屏时窗口宿主与矩阵 SKIP）。
#   E2E_MIN_PASS  最低通过数（默认 21：不依赖桌面输入的 store/UI 核心用例；可用环境变量覆盖）
#
# 退出码: 0=PASS（FAIL=0 且 PASS≥E2E_MIN_PASS）；1=有 FAIL；2=构建/注册/参数失败；
#         3=INCOMPLETE（PASS 不足/全部 SKIP，不得当作通过，需人工复核）。
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
# 纯判定函数（check.sh 的 e2e-gate 自测共用同一实现）。
. "$ROOT/scripts/e2e-gate.sh"

export PATH="/usr/bin:/bin:/c/Windows/System32:/c/Windows:$PATH"

KEEP_REG="${KEEP_REG:-0}"
RUN_WINDOW=1
DO_BUILD=0
REPORT=""
while [ "$#" -gt 0 ]; do
  arg="$1"; shift
  case "$arg" in
    --build) DO_BUILD=1 ;;
    --keep-reg) KEEP_REG=1 ;;
    --no-window) RUN_WINDOW=0 ;;
    --report)
      [ "$#" -gt 0 ] || { echo "--report 缺少路径" >&2; exit 2; }
      REPORT="$1"; shift ;;
    -h|--help) sed -n '2,28p' "$0"; exit 0 ;;
    *) echo "未知参数: $arg" >&2; exit 2 ;;
  esac
done
if [ -z "$REPORT" ]; then
  REPORT="$ROOT/target/e2e-report.md"
fi
MIN_PASS="${E2E_MIN_PASS:-21}"
case "$MIN_PASS" in
  ''|*[!0-9]*) echo "E2E_MIN_PASS 必须为非负整数: $MIN_PASS" >&2; exit 2 ;;
esac

TARGET="x86_64-pc-windows-msvc"
OUT="target/$TARGET/release"
HOST="$OUT/tsf-host.exe"
INST="$OUT/pengpai-installer.exe"
DLL="$OUT/pp_tsf.dll"

to_posix() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -u "$1"; else echo "$1"; fi
}
to_win() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else echo "$1"; fi
}
winpath_of() {
  local p
  p="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
  to_win "$p"
}

if [ "$DO_BUILD" -eq 1 ] || [ ! -x "$HOST" ] || [ ! -x "$INST" ] || [ ! -f "$DLL" ] || [ ! -x "$OUT/dict-builder.exe" ]; then
  # Rust/Cargo 与 MSVC 工具链由调用方环境提供（CI 已预装）。
  echo "[e2e] cargo build --release --target $TARGET -p tsf-host -p pp-installer -p pp-tsf -p pp-settings -p dict-builder"
  if ! cargo build --release --target "$TARGET" -p tsf-host -p pp-installer -p pp-tsf -p pp-settings -p dict-builder; then
    echo "[e2e] 构建失败"
    exit 2
  fi
fi

DLL_WIN="$(winpath_of "$DLL")"
HOST="$ROOT/$HOST"
INST="$ROOT/$INST"

# 若 x86 release DLL 存在则一并注册（WOW6432Node），否则只注册 x64。
REG_ARGS=(register --dll "$DLL_WIN")
DLL86="$ROOT/target/i686-pc-windows-msvc/release/pp_tsf.dll"
if [ -f "$DLL86" ]; then
  REG_ARGS+=(--dll-x86 "$(winpath_of "$DLL86")")
fi
echo "[e2e] register: $DLL_WIN"
MSYS2_ARG_CONV_EXCL='*' "$INST" "${REG_ARGS[@]}" || {
  echo "[e2e] 注册失败（HKLM 写入需要管理员权限）"
  exit 2
}
# 注册刚改完 CTF 注册表时给 TSF/输入法首次加载留一点余量（曾观测到注册后首个 tsf-host 初始化失败 rc=2，见 docs/tsf-notes.md §8.4）
sleep 0.5

# T2.8/T2.9：基础拼音词典 pppy（真实 113,124 条/49,610 键）——优先用外部 PP_PPY_PATH；否则用
# release dict-builder 从 data/pinyin 现场构建到 target/（约 0.3s，不占仓库体积；t28 与矩阵共用）。
if [ -z "${PP_PPY_PATH:-}" ]; then
  E2E_PPY="$ROOT/target/e2e_base_pinyin.pppy"
  DICT_BUILDER_EXE="$ROOT/$OUT/dict-builder.exe"
  # 每次 e2e 从 data/pinyin 重新构建（约 0.25s），避免 target 中旧 pppy 与当前数据不一致。
  echo "[e2e] build pppy: $E2E_PPY"
  MSYS2_ARG_CONV_EXCL='*' "$DICT_BUILDER_EXE" build-pppy -o "$(winpath_of "$E2E_PPY")" >/dev/null || {
    echo "[e2e] 构建 pppy 失败"
    exit 2
  }
  export PP_PPY_PATH="$(winpath_of "$E2E_PPY")"
fi
echo "[e2e] PP_PPY_PATH=$PP_PPY_PATH"

# 全脚本隔离的用户词库/调频记录目录（真实 AppData 不被自测污染；动态调频/学习不会让用例顺序漂移）。
E2E_USER="$ROOT/target/e2e-user-$$"
rm -rf "$E2E_USER"; mkdir -p "$E2E_USER"
export PP_USER_DIR="$(winpath_of "$E2E_USER")"

# 每个用例独立用户目录，避免前序用例的学习/动态调频污染后续候选顺序。
fresh_user_dir() {
  local tag="$1"
  local d="$ROOT/target/e2e-${tag}-user-$$"
  rm -rf "$d"
  mkdir -p "$d"
  printf '%s' "$d"
}

run_selftest() {
  local tag="$1"; shift
  local out rc attempt
  for attempt in 1 2 3; do
    out="$(PP_USER_DIR="$(winpath_of "$(fresh_user_dir "$tag")")" "$HOST" "$@" 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ] && printf '%s\n' "$out" | grep -q '^RESULT=PASS'; then
      LAST_OUT="$out"
      return 0
    fi
    if [ "$attempt" -lt 3 ]; then
      echo "[e2e] RETRY $tag attempt=$attempt rc=$rc (fresh isolated user dir)" >&2
    fi
  done
  LAST_OUT="$out"
  [ "$rc" -ne 0 ] && return "$rc"
  return 1
}

cleanup() {
  rm -f "${RESULTS_FILE:-}" 2>/dev/null || true
  for d in "$ROOT"/target/e2e-*-user-$$; do
    [ -d "$d" ] && rm -rf "$d" 2>/dev/null || true
  done
  if [ -n "${T30_USER:-}" ] && [ -d "$T30_USER" ]; then
    rm -rf "$T30_USER" 2>/dev/null || true
  fi
  if [ -n "${E2E_USER:-}" ] && [ -d "$E2E_USER" ]; then
    rm -rf "$E2E_USER" 2>/dev/null || true
  fi
  if [ "$KEEP_REG" -eq 0 ]; then
    echo "[e2e] unregister"
    MSYS2_ARG_CONV_EXCL='*' "$INST" unregister || true
  else
    echo "[e2e] 保留注册态（--keep-reg）"
  fi
}
trap cleanup EXIT

PASS=0
FAIL=0
SKIP=0

# PASS 报告明细（每例一行 Markdown 表格行：| 结果 | 宿主 | 用例 | 详情 |）
RESULTS_FILE="$(mktemp 2>/dev/null || echo "$ROOT/target/e2e-results.$$.tmp")"
: > "$RESULTS_FILE"
record() { # kind host name detail
  printf '| %s | %s | %s | %s |\n' "$1" "$2" "$3" "${4//|/\\|}" >> "$RESULTS_FILE"
}
# 把矩阵输出的 `CASE <host>/<name> status=PASS|FAIL text=".." expect=".."` 拆成报告行。
record_matrix_line() {
  local line="$1" id host name rest status detail
  line="${line#CASE }"
  id="${line%% *}"
  host="${id%%/*}"
  name="${id#*/}"
  rest="${line#* }"
  status="$(printf '%s' "$rest" | sed -n 's/^status=\([A-Z]*\).*/\1/p')"
  detail="$(printf '%s' "$rest" | sed 's/^status=[A-Z]* //')"
  record "$status" "$host" "$name" "matrix $detail"
}

kv() { printf '%s\n' "$1" | grep -m1 "^$2=" | cut -d= -f2-; }

run_case() {
  local host="$1" name="$2" keys="$3" expect="$4" inject="${5:-auto}"
  local out rc text result attempt udir
  udir="$(fresh_user_dir "case-${name}")"
  # 退出码 2 = tsf-host 参数/初始化错误：注册后首次启动偶发（尚未定位），自动重试一次并打印首次原文
  for attempt in 1 2; do
    out="$(PP_USER_DIR="$(winpath_of "$udir")" "$HOST" --host "$host" --inject "$inject" --keys "$keys" --expect "$expect" --timeout 6000 2>&1)"
    rc=$?
    if [ "$rc" -ne 2 ]; then
      break
    fi
    echo "[e2e] 警告: $host/$name 第 $attempt 次初始化失败 (rc=2)，原文如下（将重试一次）"
    printf '%s\n' "$out" | sed 's/^/        /'
  done
  if printf '%s\n' "$out" | grep -q '^inject_unavailable=desktop_input_required'; then
    echo "[e2e] SKIP  $host/$name （锁屏或非输入桌面：SendInput 不可用）"
    record "SKIP" "$host" "$name" "desktop_input_required"
    SKIP=$((SKIP + 1))
    return
  fi
  text="$(kv "$out" text)"
  result="$(kv "$out" RESULT)"
  if [ "$rc" -eq 0 ] && [ "$result" = "PASS" ]; then
    echo "[e2e] PASS  $host/$name  text=$text"
    record "PASS" "$host" "$name" "text=$text"
    PASS=$((PASS + 1))
  else
    echo "[e2e] FAIL  $host/$name  rc=$rc text=$text"
    record "FAIL" "$host" "$name" "rc=$rc text=$text"
    printf '%s\n' "$out" | sed 's/^/        /'
    FAIL=$((FAIL + 1))
  fi
}

echo "[e2e] ---- store 宿主（免桌面直连通道，五笔引擎按键用例矩阵）----"
# 期望值来自真实 wubi86 码表（sim-wubi 核对）：wqiy=你、vbg=好、wq 二级简码=你、wq 第2页首=爷（当前候选序；旧基线仰）、
# wq 第2项=您、wqiy, → 你，、Enter 默认取消、数字空闲直通但引擎观察 last_digit（5 后 . → .）。
run_case store wubi-full        "wqiy "      "你"   direct
run_case store wubi-two-words   "wqiy vbg "  "你好" direct
run_case store wubi-jian2       "wq "        "你"   direct
run_case store enter-cancel     "wqiy\\n"    ""     direct
run_case store esc-cancel       "wqiy\\e"    ""     direct
run_case store backspace        "wqiy\\b "   "你"   direct
run_case store single-bs-cancel "n\\b"        ""     direct
run_case store digit-select     "wq2"        "您"   direct
run_case store punct-auto       "wqiy,"      "你，" direct
run_case store page-next        "wq= "       "爷"   direct
run_case store digit-then-dot   "5."         "."    direct

echo "[e2e] ---- store 宿主：T2.2 生命周期/compartment 自测 ----"
# T2.2：Activate/Deactivate 幂等、中英/全半角/标点/简繁 compartment 读写监听、
# OnSetFocus/OnEndEdit/OnCompositionTerminated、停用窗口资源释放（详见 tsf-host --test t22）。
if run_selftest t22 --host store --inject direct --test t22 --timeout 8000; then t22_rc=0; else t22_rc=$?; fi
t22_out="$LAST_OUT"
if [ "$t22_rc" -eq 0 ] && printf '%s\n' "$t22_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t22-selftest  $(printf '%s\n' "$t22_out" | grep '^t22.summary ')"
  record "PASS" "store" "t22-selftest" "$(printf '%s\n' "$t22_out" | grep '^t22.summary ' | sed 's/^t22\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t22-selftest  rc=$t22_rc"
  record "FAIL" "store" "t22-selftest" "rc=$t22_rc"
  printf '%s\n' "$t22_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T2.3 按键管线自测 ----"
# T2.3：TestKeyDown/OnKeyDown 门控一致计数、五笔上屏/标点/数字/翻页/退格/取消/长按重复/修饰键组合/
# CtrlLeft 单按切中英并写回 OPENCLOSE、Ctrl+. 切标点、Shift+Space 切全半角（--test t23）。
if run_selftest t23 --host store --inject direct --test t23 --timeout 9000; then t23_rc=0; else t23_rc=$?; fi
t23_out="$LAST_OUT"
if [ "$t23_rc" -eq 0 ] && printf '%s\n' "$t23_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t23-selftest  $(printf '%s\n' "$t23_out" | grep '^t23.summary ')"
  record "PASS" "store" "t23-selftest" "$(printf '%s\n' "$t23_out" | grep '^t23.summary ' | sed 's/^t23\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t23-selftest  rc=$t23_rc"
  record "FAIL" "store" "t23-selftest" "rc=$t23_rc"
  printf '%s\n' "$t23_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T2.4 组合串与编辑会话自测 ----"
# T2.4：显示属性 provider/枚举/下划线设置与清除、更新同文本去重（翻页）、caret_back 光标回退、
# 失焦/反激活提交首选、只读/上下文禁用/密码输入范围放行、同步锁被拒→异步降级（--test t24）。
if run_selftest t24 --host store --inject direct --test t24 --timeout 12000; then t24_rc=0; else t24_rc=$?; fi
t24_out="$LAST_OUT"
if [ "$t24_rc" -eq 0 ] && printf '%s\n' "$t24_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t24-selftest  $(printf '%s\n' "$t24_out" | grep '^t24.summary ')"
  record "PASS" "store" "t24-selftest" "$(printf '%s\n' "$t24_out" | grep '^t24.summary ' | sed 's/^t24\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t24-selftest  rc=$t24_rc"
  record "FAIL" "store" "t24-selftest" "rc=$t24_rc"
  printf '%s\n' "$t24_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- T2.5 pp-ui 候选窗渲染器实屏自测 ----"
# T2.5：创建真实分层候选窗并显示，五笔/混输/翻页/150% 场景用屏幕 BitBlt 截取与 DIB 快照
# 逐像素比对，核对变化才画/不抢焦点/箭头颜色/红蓝候选色；无需 TSF 注入（--test t25）。
t25_out="$("$HOST" --test t25 2>&1)"
t25_rc=$?
if [ "$t25_rc" -eq 0 ] && printf '%s\n' "$t25_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  ui/t25-selftest  $(printf '%s\n' "$t25_out" | grep '^t25.summary ')"
  record "PASS" "ui" "t25-selftest" "$(printf '%s\n' "$t25_out" | grep '^t25.summary ' | sed 's/^t25\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  ui/t25-selftest  rc=$t25_rc"
  record "FAIL" "ui" "t25-selftest" "rc=$t25_rc"
  printf '%s\n' "$t25_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T2.6 候选窗行为自测 ----"
# T2.6：组合显示/隐藏时机、GetTextExt 定位（下方/翻转上方/右夹取）、鼠标点选提交、滚轮/箭头翻页、
# 切英文/只读/清空隐藏、WM_DISPLAYCHANGE/WM_DPICHANGED 重排、不抢焦点（--test t26）。
if run_selftest t26 --host store --inject direct --test t26 --timeout 15000; then t26_rc=0; else t26_rc=$?; fi
t26_out="$LAST_OUT"
if [ "$t26_rc" -eq 0 ] && printf '%s\n' "$t26_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t26-selftest  $(printf '%s\n' "$t26_out" | grep '^t26.summary ')"
  record "PASS" "store" "t26-selftest" "$(printf '%s\n' "$t26_out" | grep '^t26.summary ' | sed 's/^t26\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t26-selftest  rc=$t26_rc"
  record "FAIL" "store" "t26-selftest" "rc=$t26_rc"
  printf '%s\n' "$t26_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T2.7 语言栏与状态条自测 ----"
# T2.7：状态条（Ctrl+Shift+S 显隐/默认右下/实屏像素/点击切中英全半标点/设置按钮/拖动保存坐标/
# 外部改 config 热重载/不抢焦点）+ 语言栏项（GetInfo/图标像素/文本/ITfMenu 菜单/左键切中英同步/
# 菜单启动设置·词库·关于/显示状态栏切换/反激活清理）；配置隔离到进程临时文件（--test t27）。
if run_selftest t27 --host store --inject direct --test t27 --timeout 20000; then t27_rc=0; else t27_rc=$?; fi
t27_out="$LAST_OUT"
if [ "$t27_rc" -eq 0 ] && printf '%s\n' "$t27_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t27-selftest  $(printf '%s\n' "$t27_out" | grep '^t27.summary ')"
  record "PASS" "store" "t27-selftest" "$(printf '%s\n' "$t27_out" | grep '^t27.summary ' | sed 's/^t27\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t27-selftest  rc=$t27_rc"
  record "FAIL" "store" "t27-selftest" "rc=$t27_rc"
  printf '%s\n' "$t27_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T2.8 混输接入界面与模式自测 ----"
# 真实 pppy 词典懒加载（PP_PPY_PATH 已在上方准备）；nihao 拼音候选（首红+拼音蓝+`(wqvb)` 提示）、wq 五笔页无蓝、
# xi'an 音节分隔/' 回退第三候选/标点自动上屏/zgrm 混合来源页/32 上限+蜂鸣/配置重载关闭恢复混输/
# 全半角与标点经引擎统一输出；`check_t28.py` 独立核对 trace 与 BMP 像素。
if run_selftest t28 --host store --inject direct --test t28 --timeout 30000; then t28_rc=0; else t28_rc=$?; fi
t28_out="$LAST_OUT"
if [ "$t28_rc" -eq 0 ] && printf '%s\n' "$t28_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t28-selftest  $(printf '%s\n' "$t28_out" | grep '^t28.summary ')"
  record "PASS" "store" "t28-selftest" "$(printf '%s\n' "$t28_out" | grep '^t28.summary ' | sed 's/^t28\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t28-selftest  rc=$t28_rc"
  record "FAIL" "store" "t28-selftest" "rc=$t28_rc"
  printf '%s\n' "$t28_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T3.5 标点/全半角/简繁与状态条一致自测 ----"
# T3.5：配置隔离（statusbar.show=true）→ Ctrl+. 切标点并核状态条像素变化、状态条按钮驱动引擎输出、
# Shift+Space 全角字母/数字/空格/标点、标点表样例/自动配对/数字后句号/`wq,` 自动上屏、配置热重载
# 关闭/恢复、简繁配置/快捷键切换与输出转换（国↔國）；`check_t35.py` 独立校验（另含 data/punct.tsv/设置程序字段/可读性对比度）。
if run_selftest t35 --host store --inject direct --test t35 --timeout 60000; then t35_rc=0; else t35_rc=$?; fi
t35_out="$LAST_OUT"
if [ "$t35_rc" -eq 0 ] && printf '%s\n' "$t35_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t35-selftest  $(printf '%s\n' "$t35_out" | grep '^t35.summary ')"
  record "PASS" "store" "t35-selftest" "$(printf '%s\n' "$t35_out" | grep '^t35.summary ' | sed 's/^t35\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t35-selftest  rc=$t35_rc"
  record "FAIL" "store" "t35-selftest" "rc=$t35_rc"
  printf '%s\n' "$t35_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

echo "[e2e] ---- store 宿主：T3.6 造词面板自测 ----"
# 独立进程临时 PP_USER_DIR（main 也为 t36 写纯五笔配置）；Ctrl+Shift+Z 无激活分层面板、本地五笔组合
# 「你好」、Tab 手动编码「abcd」、空词条报错/Esc/快捷键、落盘即时可选；`check_t36.py` 独立校验重启保留。
T36_USER="$ROOT/target/e2e-t36-user-$$"
rm -rf "$T36_USER"; mkdir -p "$T36_USER"
if run_selftest t36 --host store --inject direct --test t36 --timeout 60000; then t36_rc=0; else t36_rc=$?; fi
t36_out="$LAST_OUT"
if [ "$t36_rc" -eq 0 ] && printf '%s\n' "$t36_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t36-selftest  $(printf '%s\n' "$t36_out" | grep '^t36.summary ')"
  record "PASS" "store" "t36-selftest" "$(printf '%s\n' "$t36_out" | grep '^t36.summary ' | sed 's/^t36\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t36-selftest  rc=$t36_rc"
  record "FAIL" "store" "t36-selftest" "rc=$t36_rc"
  printf '%s\n' "$t36_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi
rm -rf "$T36_USER"

echo "[e2e] ---- store 宿主：T2.10 用户词库持久化/跨进程/保存中强杀自测 ----"
# 独立进程临时 PP_USER_DIR（真实学习「你好」/自动造词「中国」「你中」/工作线程落盘/子进程 B 学「好中」删「你中」/
# 父进程合并/重启子进程 C/保存中强杀 writer/恢复 flush/Deactivate 同步收尾）；`check_t30.py` 独立校验 trace+文件。
T30_USER="$ROOT/target/e2e-t30-user-$$"
mkdir -p "$T30_USER"
if run_selftest t30 --host store --inject direct --test t30 --timeout 60000; then t30_rc=0; else t30_rc=$?; fi
t30_out="$LAST_OUT"
if [ "$t30_rc" -eq 0 ] && printf '%s\n' "$t30_out" | grep -q '^RESULT=PASS'; then
  echo "[e2e] PASS  store/t30-selftest  $(printf '%s\n' "$t30_out" | grep '^t30.summary ')"
  record "PASS" "store" "t30-selftest" "$(printf '%s\n' "$t30_out" | grep '^t30.summary ' | sed 's/^t30\.summary //')"
  PASS=$((PASS + 1))
else
  echo "[e2e] FAIL  store/t30-selftest  rc=$t30_rc"
  record "FAIL" "store" "t30-selftest" "rc=$t30_rc"
  printf '%s\n' "$t30_out" | sed 's/^/        /'
  FAIL=$((FAIL + 1))
fi

if [ "$RUN_WINDOW" -eq 1 ]; then
  echo "[e2e] ---- 窗口宿主（真实桌面 SendInput：五笔两词 / Ctrl 单按切英文 / 组合串更新显示）----"
  run_case edit     wubi-two-words "wqiy vbg " "你好" auto
  # 真实 SendInput 的 Ctrl 单按（\c）：中→英，后续 wqiy 直通给宿主（真实 TSF 下 VK_CONTROL 走 OnTestKeyUp 单按）
  run_case edit     ctrl-tap-english 'wqiy \cwqiy ' '你wqiy ' auto
  run_case richedit wubi-two-words "wqiy vbg " "你好" auto
  # 组合串更新（未提交）：组合中宿主文本即原码 wqiy（StartComposition/SetText 更新在真实 TSF 宿主可见）
  run_case richedit wubi-composing "wqiy" "wqiy" auto
  run_case webview2 wubi-two-words "wqiy vbg " "你好" auto
  run_case webview2 wubi-composing "wqiy" "wqiy" auto

  echo "[e2e] ---- T2.9 矩阵（三宿主 × 20+ 场景：空格/数字/翻页/标点/回车/Esc/退格/Shift 全半/失焦/切输入法/密码框/只读/混输/'/Z/鼠标点选）----"
  for mh in edit richedit webview2; do
    m_out="$("$HOST" --host "$mh" --matrix 2>&1)"
    m_rc=$?
    m_sum="$(printf '%s\n' "$m_out" | grep -m1 '^MATRIX summary ')"
    m_res="$(printf '%s\n' "$m_out" | grep -m1 '^RESULT=' | cut -d= -f2)"
    # 每例（CASE 行）进报告明细
    printf '%s\n' "$m_out" | grep '^CASE ' | while IFS= read -r mline; do
      record_matrix_line "$mline"
    done
    if [ "$m_rc" -eq 0 ] && [ "$m_res" = "PASS" ]; then
      echo "[e2e] PASS  $mh/matrix  $m_sum"
      record "PASS" "$mh" "matrix" "${m_sum#MATRIX summary }"
      PASS=$((PASS + 1))
    elif printf '%s\n' "$m_sum" | grep -qE 'pass=0 .*fg_skips=[1-9]'; then
      echo "[e2e] SKIP  $mh/matrix （锁屏或非输入桌面：无法抢到前台） $m_sum"
      record "SKIP" "$mh" "matrix" "${m_sum#MATRIX summary }"
      SKIP=$((SKIP + 1))
    else
      echo "[e2e] FAIL  $mh/matrix  rc=$m_rc $m_sum"
      record "FAIL" "$mh" "matrix" "rc=$m_rc ${m_sum#MATRIX summary }"
      printf '%s\n' "$m_out" | grep -E '^CASE .*status=FAIL|^CASE_RETRY|^ERROR|HOST_INIT_FAIL' | sed 's/^/        /' || true
      FAIL=$((FAIL + 1))
    fi
  done
fi

OVERALL="$(e2e_overall "$PASS" "$FAIL" "$MIN_PASS")"
EXIT_CODE="$(e2e_exit_code "$OVERALL")"
mkdir -p "$(dirname "$REPORT")" 2>/dev/null || true
{
  echo "# 鹏派五笔 TSF e2e 报告"
  echo
  echo "- 时间: $(date '+%Y-%m-%d %H:%M:%S %z')"
  echo "- 环境: $(uname -srm 2>/dev/null || echo unknown)"
  echo "- pp_tsf.dll: $(sha256sum "$DLL" 2>/dev/null | cut -d' ' -f1) ($(stat -c%s "$DLL" 2>/dev/null || echo '?') B)"
  echo "- 词典: ${PP_PPY_PATH:-未设置}"
  echo "- 汇总: PASS=$PASS FAIL=$FAIL SKIP=$SKIP 最低要求=$MIN_PASS（整体 $OVERALL）"
  echo
  echo "| 结果 | 宿主 | 用例 | 详情 |"
  echo "|---|---|---|---|"
  cat "$RESULTS_FILE" 2>/dev/null || true
  echo
  echo "结论：**$OVERALL**（生成于 $(date '+%Y-%m-%d %H:%M:%S')）"
} > "$REPORT"
echo "[e2e] ---- 汇总: PASS=$PASS FAIL=$FAIL SKIP=$SKIP 最低要求=$MIN_PASS ----"
if [ "$OVERALL" = "INCOMPLETE" ]; then
  echo "[e2e] INCOMPLETE：有效通过数不足（不能作为通过凭证）；请解锁桌面/检查环境，或按需设置 E2E_MIN_PASS 后重跑"
fi
echo "[e2e] 报告: $REPORT"
exit "$EXIT_CODE"
