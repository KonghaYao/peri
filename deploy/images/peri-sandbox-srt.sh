#!/bin/sh
# SRT CLI entry for the native peri-sandbox service.
#
# The Rust service starts the SRT CLI as a program (`PERI_SANDBOX_SRT_CLI`); the
# npm package ships a JavaScript CLI, so this wrapper pins the interpreter that
# the Bun-based image already provides. Arguments are passed through unchanged
# (`--settings <policy> -- <peri-sandbox> mcp-start …`).
set -eu
exec /usr/local/bin/bun /app/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js "$@"
