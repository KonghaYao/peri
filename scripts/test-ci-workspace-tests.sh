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
        [[ "$*" == *--all-targets* && "$*" == *--locked* ]]
        echo "$*" >> checks
        # 第一组开始后才允许模拟主测试退出，在第二组前确认已被回收。
        if [[ "${SYNC:-}" && "$*" == *' --no-default-features' ]]; then
            for _ in {1..200}; do
                if ! kill -0 "$WORKSPACE_TEST_PID" 2>/dev/null; then exit 0; fi
                sleep 0.02
            done
            exit 81
        fi
        exit "${CHECK_EXIT:-0}" ;;
    tree)
        if [[ "$*" == *--all-features* ]]; then
            echo "peri-swarm v1"
            echo "${EXTRA_DEP:-}"
            exit 0
        fi
        [[ "$*" == *'--prefix depth --format |{f}|{p}'* && "$*" == *'--edges normal'* ]]
        echo "$*" >> trees
        echo "0||peri-swarm v1"
        echo "1|opentelemetry|example v1 (proc-macro)"
        case "$*" in
            *'--features telemetry'*)
                echo "1||opentelemetry v1"
                echo "2|trace|example v1"
                echo "2|trace|example v1 (*)" ;;
            *'--features rivet'*)
                echo "1||rivetkit v1"
                echo "${OTEL_DEPTH:-2}||opentelemetry v1" ;;
            *--no-default-features*) if [[ "${LEAK:-}" ]]; then echo "$LEAK"; fi ;;
            *) echo "1||rivetkit v1"; echo "1||opentelemetry v1 (*)" ;;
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
        bash scripts/ci-workspace-tests.sh bash -c '
            if [[ "${SYNC:-}" ]]; then
                for _ in {1..200}; do [[ ! -s checks ]] || exit 0; sleep 0.02; done
                exit 82
            fi
            exit "${TEST_EXIT:-0}"
        ' || result=$?
    [[ "$result" == "$expected" ]]
}
UI_ONLY=true run_linux 0 > summary
[[ ! -s checks && "$(wc -l < trees)" -eq 4 ]]
grep -q 'none -> telemetry: new feature sets on 1 shared packages .*example@v1' summary
UI_ONLY=true EXTRA_DEP='peri-theme v1' run_linux 0
[[ "$(wc -l < checks)" -eq 4 && "$(wc -l < trees)" -eq 4 ]]
UI_ONLY=true LEAK='2||rivetkit v1' run_linux 1
UI_ONLY=true OTEL_DEPTH=1 run_linux 1
UI_ONLY=true LEAK='invalid row' run_linux 1
SYNC=true run_linux 0
[[ "$(wc -l < checks)" -eq 4 && "$(grep -c -- '--jobs' checks)" -eq 1 ]]
head -1 checks | grep -q -- '--jobs 2 --no-default-features'
CHECK_EXIT=23 run_linux 23
TEST_EXIT=17 run_linux 17
[[ "$(wc -l < checks)" -eq 4 ]]
RUNNER_OS=macOS bash scripts/ci-workspace-tests.sh bash -c '[[ "$NEXTEST_TEST_THREADS" == 5 ]]'
RUNNER_OS=Windows bash scripts/ci-workspace-tests.sh bash -c '[[ -z "${NEXTEST_TEST_THREADS:-}" ]]'
echo "CI scheduling tests passed"
