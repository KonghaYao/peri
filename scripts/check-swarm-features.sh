#!/usr/bin/env bash
# check-swarm-features.sh — peri-swarm 四种 feature 组合的编译与依赖图门（Swarm 65 P5 S1）
#
#   none        --no-default-features
#   telemetry   --no-default-features --features telemetry
#   rivet       --no-default-features --features rivet
#   full        默认（full = rivet + telemetry）
#
# 每种组合都编译 --all-targets（lib、bin、tests/it），并断言依赖图：
#   none 全树无 rivetkit/opentelemetry；
#   telemetry 全树无 rivetkit，直接依赖含 opentelemetry；
#   rivet 直接依赖含 rivetkit、不含 opentelemetry；
#   full 直接依赖两者都有。
#
# 注意：pinned `rivetkit 3.1.1` 自身依赖 opentelemetry/tracing-opentelemetry，因此
# rivet-only 构建的全树必然出现 opentelemetry；这里只断言 `peri-swarm` 没有直接
# 依赖它（即 `telemetry` feature 未被开启）。dev-dependencies 不在断言范围。
#
# 用法：ulimit -n 4096 && bash scripts/check-swarm-features.sh
# CI 的 --ui-only-pr 仅在确认 UI 不在 Swarm 依赖图后省去类型检查，四组树断言照常执行。

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo="$repo_root/scripts/cargo-rmcp-patched.sh"

compile=true
case "$*" in
    "") ;;
    --ui-only-pr)
        # 防止后续增加 UI 依赖时仍走快速路径。包含构建、开发和可选依赖。
        if graph="$("$cargo" tree --locked -p peri-swarm --all-features --edges normal,build,dev --prefix none --color never)" &&
            grep -q '^peri-swarm v' <<< "$graph" && ! grep -Eq '^peri-(tui|tui-components|genui|theme) v' <<< "$graph"; then
            compile=false
            echo "[swarm-features] UI-only PR: checking all four dependency trees"
        fi
        ;;
    *) echo "usage: $0 [--ui-only-pr]" >&2; exit 2 ;;
esac

# 当前组合的 cargo feature 参数；空数组表示默认 feature。bash 3.2 兼容：
# 空数组在 set -u 下不能直接展开，因此统一走 run_cargo。
combo_args=()
set_combo_args() {
    combo_args=()
    if [[ -n "$1" ]]; then
        read -r -a combo_args <<< "$1"
    fi
}

run_cargo() {
    if [[ ${#combo_args[@]} -eq 0 ]]; then
        "$cargo" "$@"
    else
        "$cargo" "$@" "${combo_args[@]}"
    fi
}

# $1 组合名，$2 feature 参数。
check_combination() {
    local name="$1"
    local features="$2"
    if [[ "$compile" != true ]]; then return 0; fi
    set_combo_args "$features"
    printf '[swarm-features] %s: cargo check --all-targets %s\n' \
        "$name" "${features:-<default features>}"
    run_cargo check --locked -p peri-swarm --all-targets
    printf '[swarm-features] %s: OK\n' "$name"
}

# $1 组合名，$2 feature 参数；$3/$4 期望直接依赖有 rivetkit/opentelemetry，
# $5/$6 期望整棵依赖树有 rivetkit/opentelemetry（yes/no）。
assert_tree() {
    local name="$1"
    local features="$2"
    local want_direct_rivet="$3"
    local want_any_rivet="$4"
    local want_direct_otel="$5"
    local want_any_otel="$6"
    set_combo_args "$features"

    local direct
    local tree
    direct="$(run_cargo tree --locked -p peri-swarm --edges normal --depth 1)"
    tree="$(run_cargo tree --locked -p peri-swarm --edges normal)"

    local direct_rivet=no
    local direct_otel=no
    local any_rivet=no
    local any_otel=no
    # 字符串匹配而不是 grep -q：pipefail 下 grep 提前退出会让管道以 141 结束。
    if [[ "$direct" == *"rivetkit v"* ]]; then
        direct_rivet=yes
    fi
    if [[ "$direct" == *opentelemetry* ]]; then
        direct_otel=yes
    fi
    if [[ "$tree" == *"rivetkit v"* ]]; then
        any_rivet=yes
    fi
    if [[ "$tree" == *opentelemetry* ]]; then
        any_otel=yes
    fi

    if [[ "$direct_rivet" != "$want_direct_rivet" \
        || "$any_rivet" != "$want_any_rivet" \
        || "$direct_otel" != "$want_direct_otel" \
        || "$any_otel" != "$want_any_otel" ]]; then
        printf '[swarm-features] %s: FAIL: 期望 direct(rivetkit=%s opentelemetry=%s) any(rivetkit=%s opentelemetry=%s)，实际 direct(rivetkit=%s opentelemetry=%s) any(rivetkit=%s opentelemetry=%s)\n' \
            "$name" "$want_direct_rivet" "$want_direct_otel" "$want_any_rivet" "$want_any_otel" \
            "$direct_rivet" "$direct_otel" "$any_rivet" "$any_otel" >&2
        printf '%s\n' "$tree" >&2
        exit 1
    fi
    printf '[swarm-features] %s: tree OK (direct rivetkit=%s opentelemetry=%s; any rivetkit=%s opentelemetry=%s)\n' \
        "$name" "$direct_rivet" "$direct_otel" "$any_rivet" "$any_otel"
}

check_combination none "--no-default-features"
assert_tree none "--no-default-features" no no no no

check_combination telemetry "--no-default-features --features telemetry"
assert_tree telemetry "--no-default-features --features telemetry" no no yes yes

check_combination rivet "--no-default-features --features rivet"
assert_tree rivet "--no-default-features --features rivet" yes yes no yes

check_combination full ""
assert_tree full "" yes yes yes yes

echo "[swarm-features] OK: 四组依赖图符合预期 (cargo check: $compile)"
