#!/usr/bin/env bash
# 此时 nextest 已从锁定的 workspace 生成二进制清单，执行用例不再争用 Cargo 构建锁。
set -euo pipefail
if (( $# == 0 )); then echo "missing workspace test command" >&2; exit 2; fi

case "${RUNNER_OS:?}" in
    macOS) export NEXTEST_TEST_THREADS=5; exec "$@" ;;
    Windows) exec "$@" ;;
    Linux) ;;
    *) echo "Unsupported CI runner: $RUNNER_OS" >&2; exit 2 ;;
esac

# 复用同一份 target，四个特性组合顺序执行。限制并行 rustc，给测试留出资源。
feature_args=()
if [[ "${GITHUB_EVENT_NAME:-}" == pull_request && "${UI_ONLY:-}" == true ]]; then
    feature_args+=(--ui-only-pr)
fi
CARGO_BUILD_JOBS=2 bash scripts/check-swarm-features.sh "${feature_args[@]}" &
features_pid=$!

# 等待两侧并分别报告结果，避免后台失败被最后一条成功命令掩盖。
test_status=0
feature_status=0
"$@" || test_status=$?
wait "$features_pid" || feature_status=$?
printf 'workspace tests exit=%d, Swarm feature checks exit=%d\n' "$test_status" "$feature_status"
if ((test_status != 0)); then exit "$test_status"; fi
exit "$feature_status"
