#!/usr/bin/env bash
# check-swarm-mini-deps.sh — Mini 依赖门（Swarm 65 P0-7）
#
# Mini 必须能在不引入 Rivet 与 OTLP 的情况下构建：
#   1) 精简特性图的正常依赖里不得出现 rivetkit / opentelemetry；
#   2) lib + bins 必须在 --no-default-features 下编译通过。
#
# `--all-targets` 当前不能作为通过条件：`tests/it/main.rs` 仍包含 full-only
# 模块，精简特性下无法编译；按设计这属于 P5 前置，不纳入本脚本。
#
# 用法：bash scripts/check-swarm-mini-deps.sh
# 退出码：0 通过；1 依赖图命中或编译失败。

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo="$repo_root/scripts/cargo-rmcp-patched.sh"

echo "[swarm-mini-deps] cargo tree -p peri-swarm --no-default-features --edges normal"
tree="$("$cargo" tree --locked -p peri-swarm --no-default-features --edges normal)"
if printf '%s\n' "$tree" | grep -Eq 'rivetkit|opentelemetry'; then
    echo "[swarm-mini-deps] FAIL: 精简特性依赖图包含 Rivet/OTLP：" >&2
    printf '%s\n' "$tree" | grep -E 'rivetkit|opentelemetry' >&2
    exit 1
fi
echo "[swarm-mini-deps] OK: 精简特性依赖图不含 rivetkit/opentelemetry"

echo "[swarm-mini-deps] cargo check -p peri-swarm --no-default-features --lib --bins"
"$cargo" check --locked -p peri-swarm --no-default-features --lib --bins
echo "[swarm-mini-deps] OK: lib + bins 在 --no-default-features 下编译通过"

echo "[swarm-mini-deps] NOTE: --all-targets 不纳入通过条件（tests/it 的 full-only 模块属 P5 前置）"
