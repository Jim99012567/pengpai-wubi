#!/usr/bin/env bash
# e2e 结果判定纯函数自测；由 scripts/check.sh 每次运行。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/e2e-gate.sh
. "$ROOT/scripts/e2e-gate.sh"
FAILED=0
expect() {
    local want="$1" got="$2" label="$3"
    if [ "$want" = "$got" ]; then
        echo "[e2e-gate] ok $label"
    else
        echo "[e2e-gate] FAIL $label want=$want got=$got" >&2
        FAILED=1
    fi
}
check_case() {
    local label="$1" pass="$2" fail_count="$3" min_pass="$4" want_overall="$5" want_code="$6" overall code
    overall="$(e2e_overall "$pass" "$fail_count" "$min_pass")"
    code="$(e2e_exit_code "$overall")"
    expect "$want_overall" "$overall" "$label overall"
    expect "$want_code" "$code" "$label exit"
}
check_case "core 21 pass" 21 0 21 PASS 0
check_case "core+window 30 pass" 30 0 21 PASS 0
check_case "any fail dominates" 30 1 21 FAIL 1
check_case "all skip / zero pass" 0 0 21 INCOMPLETE 3
check_case "single pass below floor" 5 0 21 INCOMPLETE 3
check_case "zero floor still needs one pass" 0 0 0 INCOMPLETE 3
check_case "one pass at floor 1" 1 0 1 PASS 0
expect "INCOMPLETE" "$(e2e_overall 0 0)" "default floor rejects zero pass"
expect "PASS" "$(e2e_overall 1 0)" "default floor accepts one pass"
expect "2" "$(e2e_exit_code BOGUS)" "unknown state maps to 2"
if [ "$FAILED" -ne 0 ]; then
    echo "[e2e-gate] FAIL"
    exit 1
fi
echo "[e2e-gate] PASS（核心 21 项最低通过数、全 SKIP/零通过不得判通过、退出码 0/1/2/3）"
