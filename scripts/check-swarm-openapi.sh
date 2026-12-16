#!/usr/bin/env bash
# check-swarm-openapi.sh — peri-swarm OpenAPI 3.2 生成物契约门
#
# 运行 `http::openapi::tests`：
#   - 生成文档为 OpenAPI 3.2.0；
#   - 52 个真实实现操作全部在列且 operationId 唯一；
#   - 12 个 unsupported_resource 占位未写入文档；
#   - 所有 $ref 均可解析；
#   - SSE 响应使用完整 itemSchema，含持久 item / 实时 delta 的 oneOf 与 16 个官方事件；
#   - 提交的 docs/reference/peri-swarm.openapi.yaml 与当前注解生成结果逐字节一致。
#
# 重新生成：
#   UPDATE_OPENAPI=1 bash scripts/check-swarm-openapi.sh
#
# 退出码：0 通过；非 0 为 cargo test 失败。

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo="$repo_root/scripts/cargo-rmcp-patched.sh"
cd "$repo_root"

exec "$cargo" test --locked -p peri-swarm --lib http::openapi::tests -- --nocapture
