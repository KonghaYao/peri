#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ -z "${PERI_SANDBOX_TEST_BIN:-}" ]]; then
    bash scripts/cargo-rmcp-patched.sh build --locked -p peri-sandbox --bin peri-sandbox
    target=$(cargo metadata --no-deps --format-version 1 | node -p 'JSON.parse(require("node:fs").readFileSync(0, "utf8")).target_directory')
    PERI_SANDBOX_TEST_BIN="$target/debug/peri-sandbox"
fi
if [[ ! -x "$PERI_SANDBOX_TEST_BIN" ]]; then
    echo "Missing native sandbox executable: $PERI_SANDBOX_TEST_BIN" >&2
    exit 1
fi
PERI_SANDBOX_TEST_BIN=$(node -p 'require("node:path").resolve(process.argv[1])' "$PERI_SANDBOX_TEST_BIN")
export PERI_SANDBOX_TEST_BIN

cd npm-packages/@peri-sdk
bun install --frozen-lockfile
bun run typecheck
bun run build
test -f tests/sandbox-native.integration.test.ts
bun test ./tests/sandbox*.test.ts
