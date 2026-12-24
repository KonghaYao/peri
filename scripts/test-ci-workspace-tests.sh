#!/usr/bin/env bash
# 使用空仓库与模拟 Cargo，验证分流边界及两个并行任务的失败传播。
set -euo pipefail

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/scripts"
cp scripts/{ci-workspace-tests,ci-classify-changes,check-swarm-features}.sh "$tmp/scripts/"
cd "$tmp"

classify() {
    local expected="$1" event="$2"
    shift 2
    printf '%s\0' "$@" > changes
    : > outputs
    EVENT_NAME="$event" CI_DIFF_FILE=changes GITHUB_OUTPUT=outputs GITHUB_STEP_SUMMARY=/dev/null \
        bash scripts/ci-classify-changes.sh
    grep -Fxq "ui_only=$expected" outputs
}
classify true pull_request M peri-tui/src/view/mod.rs M docs/testing.md
classify true pull_request R100 peri-theme/src/lib.rs peri-genui/src/lib.rs
classify false pull_request R100 peri-swarm/src/lib.rs peri-tui/src/lib.rs
classify false pull_request M peri-tui/src/lib.rs M Cargo.lock
classify false pull_request M peri-tui/Cargo.toml
classify false pull_request M peri-tui/src/lib.rs M
classify false push M peri-tui/src/lib.rs

cat > scripts/cargo-rmcp-patched.sh <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
    check)
        [[ "$CARGO_BUILD_JOBS" == 2 && "$*" == *--all-targets* ]]
        echo "$*" >> checks
        exit "${CHECK_EXIT:-0}" ;;
    tree)
        if [[ "$*" == *--all-features* ]]; then
            echo "peri-swarm v1"
            echo "${EXTRA_DEP:-}"
            exit 0
        fi
        echo "$*" >> trees
        case "$*" in
            *'--features telemetry'*) echo "opentelemetry v1" ;;
            *'--features rivet'*)
                echo "rivetkit v1"
                if [[ "$*" != *'--depth 1'* ]]; then echo "opentelemetry v1"; fi ;;
            *--no-default-features*) echo "${LEAK:-}" ;;
            *) echo "rivetkit v1 opentelemetry v1" ;;
        esac ;;
    *) exit 2 ;;
esac
MOCK
chmod +x scripts/cargo-rmcp-patched.sh

run_linux() {
    local expected="$1" result=0
    : > checks
    : > trees
    RUNNER_OS=Linux GITHUB_EVENT_NAME=pull_request \
        bash scripts/ci-workspace-tests.sh bash -c 'exit "${TEST_EXIT:-0}"' || result=$?
    [[ "$result" == "$expected" ]]
}
UI_ONLY=true run_linux 0
[[ ! -s checks && "$(wc -l < trees)" -eq 8 ]]
UI_ONLY=true EXTRA_DEP='peri-theme v1' run_linux 0
[[ "$(wc -l < checks)" -eq 4 && "$(wc -l < trees)" -eq 8 ]]
UI_ONLY=true LEAK='rivetkit v1' run_linux 1
CHECK_EXIT=23 run_linux 23
TEST_EXIT=17 run_linux 17
[[ "$(wc -l < checks)" -eq 4 ]]
RUNNER_OS=macOS bash scripts/ci-workspace-tests.sh bash -c '[[ "$NEXTEST_TEST_THREADS" == 5 ]]'
RUNNER_OS=Windows bash scripts/ci-workspace-tests.sh bash -c '[[ -z "${NEXTEST_TEST_THREADS:-}" ]]'
echo "CI scheduling tests passed"
