#!/usr/bin/env bash
# Turn / Attempt 硬切发布门。基线为本批改动的父提交（不是当前 HEAD）。
set -euo pipefail
cd "$(dirname "$0")/.."

base_ref=${1:-${TURN_ATTEMPT_BASE_REF:-}}
if [[ $# -gt 1 || -z "$base_ref" ]]; then
    printf '用法：bash %s <基线提交>（或设置 TURN_ATTEMPT_BASE_REF）\n' "$0" >&2
    exit 2
fi
base=$(git rev-parse --verify --end-of-options "$base_ref^{commit}")

# Phase 2 可改既有 SQL 谓词，但不能修改 schema、契约名、版本或 SQL migration。
postgres=peri-swarm/src/store/postgres
schema_paths=("$postgres/schema.rs" ":(glob)$postgres/**/*schema*" ":(glob)$postgres/**/*.sql")
git diff --no-ext-diff --cached --exit-code "$base" -- "${schema_paths[@]}"
git diff --no-ext-diff --exit-code "$base" -- "${schema_paths[@]}"
untracked=$(git ls-files --others --exclude-standard -- "${schema_paths[@]}")
if [[ -n "$untracked" ]]; then
    printf '发现未跟踪的 PostgreSQL schema 文件：\n%s\n' "$untracked" >&2
    exit 1
fi

# 扫当前契约面，不读历史验收文档。允许公开 Swarm Turn 和客户端视图名。
shopt -s nullglob
scope=(
    peri-*/src peri-*/tests peri-*/scripts mcp-packages/*/src
    npm-packages/@peri-sdk/{src,test,tests,scripts}
    scripts docs/{design,standards,code-index,reference}
    README.md peri-*/README.md mcp-packages/*/README.md npm-packages/@peri-sdk/README.md
    deploy/peri-swarm-mini/README.md
)
expect_no_matches() {
    local status=0
    rg --no-config --color never --line-number --with-filename --only-matching "$@" || status=$?
    case "$status" in
        0) printf '发现已退役的 Turn 执行名称。\n' >&2; exit 1 ;;
        1) ;;
        *) exit "$status" ;;
    esac
}
expect_no_matches \
    -g '!target' -g '!node_modules' -g '!dist' \
    -g '!docs/reference/swarm-agent-integration.md' \
    -e '_peri/(turn)\b|\bturn_(committed|suspended|context|live)\b|\bturn-(suspended|committed)\b' \
    -e '\bTurn(Context|Refresh|Completion|Result|ErrorKind|ErrorReason|TelemetryOutcome)\b' \
    -e '\b(AcpEvent|ExecutorEvent|RenderEvent|ObserveEvent)::Turn(Committed|Completed|Suspended|Started|Ended|Error)\b' \
    -e '\b(?:EventEnvelope|UnstampedEvent|metadata)[.](turn_id)\b|\bAgentActivityKind::Turn\b|\bnew_with_(turn_id)\b' \
    -- "${scope[@]}"
# 只在 Langfuse 代码检查键名，不能拦截 Swarm 或 D1 遗留关联中的合法字段。
expect_no_matches -e '["\x27](turn_id)["\x27]' -- peri-controller/src/langfuse
printf 'Turn / Attempt 切换守卫通过（基线 %s）：无退役名称、无 schema diff。\n' "$base"
