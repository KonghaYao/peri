#!/usr/bin/env bash
# 使用空仓库与模拟 Cargo，验证分流边界及两个并行任务的失败传播。
set -euo pipefail

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/scripts"
cp scripts/{ci-workspace-tests,ci-classify-changes,check-swarm-features}.sh "$tmp/scripts/"
cp scripts/ci-swarm-scope.py "$tmp/scripts/"
cd "$tmp"

classify() {
    local expected="$1" event="$2"
    shift 2
    printf '%s\0' "$@" > changes
    : > outputs
    EVENT_NAME="$event" CI_DIFF_FILE=changes GITHUB_OUTPUT=outputs GITHUB_STEP_SUMMARY=/dev/null \
        bash scripts/ci-classify-changes.sh
    grep -Fxq "swarm_source_dirs=$expected" outputs
}
classify peri-tui pull_request M peri-tui/src/view/mod.rs M docs/testing.md A peri-tui/tests/test.rs
classify peri-tui pull_request M peri-tui/src/kit/panels/tasks/tests/click.rs
classify 'peri-tui peri-sandbox-service' pull_request R100 peri-tui/src/lib.rs peri-sandbox-service/src/lib.rs
classify 'peri-swarm peri-tui' pull_request R100 peri-swarm/src/lib.rs peri-tui/src/lib.rs
classify mcp-packages/workflow pull_request D mcp-packages/workflow/src/lib.rs
classify '' pull_request M peri-tui/src/lib.rs M Cargo.lock
classify '' pull_request M peri-tui/Cargo.toml
classify '' pull_request M peri-tui/build.rs
classify '' pull_request M .github/workflows/ci.yml
classify '' pull_request T peri-tui/src/lib.rs
classify '' pull_request M peri-tui/src/lib.rs M
classify '' pull_request M $'peri-tui/src/a\nswarm_source_dirs=peri-tui.rs'
classify '' push M peri-tui/src/lib.rs

mkdir target
cat > metadata <<JSON
{
  "version": 1, "workspace_root": "$PWD",
  "workspace_members": ["gateway", "acp", "mcp", "workflow", "ui", "sandbox"],
  "packages": [
    {"id":"gateway", "name":"peri-swarm", "manifest_path":"$PWD/peri-swarm/Cargo.toml"},
    {"id":"acp", "name":"peri-acp", "manifest_path":"$PWD/peri-acp/Cargo.toml"},
    {"id":"mcp", "name":"peri-mcp-workflow", "manifest_path":"$PWD/mcp-packages/workflow/Cargo.toml"},
    {"id":"workflow", "name":"peri-workflow", "manifest_path":"$PWD/peri-workflow/Cargo.toml"},
    {"id":"ui", "name":"peri-tui", "manifest_path":"$PWD/peri-tui/Cargo.toml"},
    {"id":"sandbox", "name":"peri-sandbox", "manifest_path":"$PWD/peri-sandbox-service/Cargo.toml"}
  ],
  "resolve": {"nodes": [
    {"id":"gateway", "dependencies":["acp"]},
    {"id":"acp", "dependencies":["mcp"]},
    {"id":"mcp", "dependencies":["workflow"]},
    {"id":"workflow", "dependencies":[]},
    {"id":"ui", "dependencies":["acp"]},
    {"id":"sandbox", "dependencies":[]}
  ]}
}
JSON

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
    : > step_outputs
    RUNNER_OS=Linux GITHUB_EVENT_NAME="${EVENT:-pull_request}" GITHUB_OUTPUT=step_outputs \
        bash scripts/ci-workspace-tests.sh bash -c '
            if [[ "${SYNC:-}" ]]; then
                for _ in {1..200}; do [[ ! -s checks ]] || exit 0; sleep 0.02; done
                exit 82
            fi
            exit "${TEST_EXIT:-0}"
        ' || result=$?
    [[ "$result" == "$expected" ]]
}
assert_full() {
    SWARM_SOURCE_DIRS="$1" run_linux 0
    [[ "$(wc -l < checks)" -eq 4 && "$(wc -l < trees)" -eq 4 ]]
    grep -Fxq 'swarm_full=true' step_outputs
}

assert_full peri-tui  # 缺少元数据
echo '{' > target/ci-cargo.json
assert_full peri-tui
sed 's/\["workflow"\]/["missing"]/' metadata > target/ci-cargo.json
assert_full peri-tui
sed '/"id":"acp", "dependencies"/p' metadata > target/ci-cargo.json
assert_full peri-tui
# 外层成员独立，但其测试目录下的嵌套包属于 Swarm 的依赖。
sed 's|/peri-workflow/Cargo.toml|/peri-tui/tests/fixtures/inner/Cargo.toml|' metadata > target/ci-cargo.json
classify peri-tui pull_request M peri-tui/tests/fixtures/inner/src/lib.rs
assert_full peri-tui
# 工作区增加依赖时，原本可以跳过的包也必须恢复完整检查。
sed 's/\["workflow"\]/["workflow","ui"]/' metadata > target/ci-cargo.json
assert_full peri-tui
cp metadata target/ci-cargo.json
assert_full ''
assert_full unknown
assert_full peri-swarm
assert_full peri-acp
assert_full mcp-packages/workflow
assert_full 'peri-workflow peri-tui'
EVENT=push assert_full peri-tui
SWARM_SOURCE_DIRS='peri-tui peri-sandbox-service' run_linux 0 > summary
[[ ! -s checks && "$(wc -l < trees)" -eq 4 ]]
grep -Fxq 'swarm_full=false' step_outputs
grep -q 'none -> telemetry: new feature sets on 1 shared packages .*example@v1' summary
SWARM_SOURCE_DIRS=peri-tui LEAK='2||rivetkit v1' run_linux 1
SWARM_SOURCE_DIRS=peri-tui OTEL_DEPTH=1 run_linux 1
SWARM_SOURCE_DIRS=peri-tui LEAK='invalid row' run_linux 1
[[ ! -s step_outputs ]]
SYNC=true run_linux 0
[[ "$(wc -l < checks)" -eq 4 && "$(grep -c -- '--jobs' checks)" -eq 1 ]]
head -1 checks | grep -q -- '--jobs 2 --no-default-features'
CHECK_EXIT=23 run_linux 23
TEST_EXIT=17 run_linux 17
[[ "$(wc -l < checks)" -eq 4 ]]
RUNNER_OS=macOS bash scripts/ci-workspace-tests.sh bash -c '[[ "$NEXTEST_TEST_THREADS" == 5 ]]'
RUNNER_OS=Windows bash scripts/ci-workspace-tests.sh bash -c '[[ -z "${NEXTEST_TEST_THREADS:-}" ]]'
echo "CI scheduling tests passed"
