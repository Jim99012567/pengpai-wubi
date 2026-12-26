#!/usr/bin/env bash
# 纯函数：TSF e2e 结果判定（不执行外部命令、不修改系统状态）。
# 用法： source scripts/e2e-gate.sh
# 判定规则：FAIL>0 → FAIL；PASS==0 或 PASS<最低要求 → INCOMPLETE；否则 PASS。
# 退出码：0=PASS；1=FAIL；2=参数/构建/注册等失败；3=INCOMPLETE（不得当作通过）。

e2e_overall() {
    local pass="${1:-0}" fail="${2:-0}" min_pass="${3:-1}"
    if [ "$fail" -gt 0 ]; then
        printf 'FAIL\n'
    elif [ "$pass" -le 0 ] || [ "$pass" -lt "$min_pass" ]; then
        printf 'INCOMPLETE\n'
    else
        printf 'PASS\n'
    fi
}

e2e_exit_code() {
    case "${1:-}" in
        PASS) printf '0\n' ;;
        FAIL) printf '1\n' ;;
        INCOMPLETE) printf '3\n' ;;
        *) printf '2\n' ;;
    esac
}
