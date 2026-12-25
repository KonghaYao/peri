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

# 比较相邻组合中同名同版本的共享依赖。相同包可能经多条边出现，仅报告一次。
previous=""
previous_rows=""
report_feature_changes() {
    local name="$1" rows="$2"
    if [[ -n "$previous" ]]; then
        printf '%s\n' "$previous_rows" --- "$rows" | awk -F'|' -v from="$previous" -v to="$name" '
            /^---$/ { current=1; next }
            $1 == 0 { next }
            {
                split($3, p, " ")
                id = p[1] "@" p[2]
                if (!current) {
                    seen[id]=1
                    variants[id,$2]=1
                } else if (seen[id] && !variants[id,$2] && !reported[id]++) {
                    if (++count <= 12) names = names " " id
                }
            }
            END { printf "[swarm-features] %s -> %s: new feature sets on %d shared packages (first 12):%s\n", from, to, count, names }
        '
    fi
    previous="$name"
    previous_rows="$rows"
}

# 期望按直接依赖、全树分别断言 rivetkit 和 opentelemetry。剩余参数同时用于 check 和 tree。
check_combination() {
    local name="$1" want_direct_rivet="$2" want_any_rivet="$3" want_direct_otel="$4" want_any_otel="$5"
    shift 5
    if [[ "$compile" == true ]]; then
        local cmd=(check --locked -p peri-swarm --all-targets)
        if [[ "${WORKSPACE_TEST_PID:-}" =~ ^[1-9][0-9]*$ ]] && kill -0 "$WORKSPACE_TEST_PID" 2>/dev/null; then
            cmd+=(--jobs 2)
        fi
        printf '[swarm-features] %s: cargo %s %s\n' "$name" "${cmd[*]}" "$*"
        "$cargo" "${cmd[@]}" "$@"
        printf '[swarm-features] %s: OK\n' "$name"
    fi

    # 使用深度区分直接依赖和传递依赖，避免为每组再跑一次 --depth 1。
    # 只在包名列检查依赖，防止将同名 feature 当成依赖包。
    local rows direct tree
    rows="$("$cargo" tree --locked -p peri-swarm --edges normal --color never \
        --prefix depth --format '|{f}|{p}' "$@")"
    tree="$(awk -F'|' '
        NR == 1 && ($1 != "0" || $3 !~ /^peri-swarm v/) { exit 1 }
        $1 !~ /^[0-9]+$/ || $3 !~ /^[^ ]+ v/ { exit 1 }
        { split($3, pkg, " "); print pkg[1], pkg[2] }
        END { if (NR < 2) exit 1 }
    ' <<< "$rows")" || { echo "[swarm-features] $name: invalid cargo tree" >&2; exit 1; }
    direct="$(awk -F'|' '$1 == 1 { split($3, pkg, " "); print pkg[1], pkg[2] }' <<< "$rows")"
    report_feature_changes "$name" "$rows"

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
        printf '%s\n' "$rows" >&2
        exit 1
    fi
    printf '[swarm-features] %s: tree OK (direct rivetkit=%s opentelemetry=%s; any rivetkit=%s opentelemetry=%s)\n' \
        "$name" "$direct_rivet" "$direct_otel" "$any_rivet" "$any_otel"
}

check_combination none      no  no  no  no  --no-default-features
check_combination telemetry no  no  yes yes --no-default-features --features telemetry
check_combination rivet     yes yes no  yes --no-default-features --features rivet
check_combination full      yes yes yes yes

echo "[swarm-features] OK: 四组依赖图符合预期 (cargo check: $compile)"
