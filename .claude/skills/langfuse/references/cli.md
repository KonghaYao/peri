# Langfuse CLI Reference

Documentation: https://langfuse.com/docs/api-and-data-platform/features/cli

## Install

```bash
bunx langfuse-cli api <resource> <action>

# Or install globally
npm i -g langfuse-cli
langfuse api <resource> <action>
```

## Discovery

```bash
bunx langfuse-cli api --help
bunx langfuse-cli api <resource> --help
bunx langfuse-cli api <resource> <action> --help
bunx langfuse-cli api <resource> <action> --curl
```

## Credentials

bunx automatically loads the project `.env` file. Ensure it contains:

```bash
LANGFUSE_PUBLIC_KEY=pk-lf-...
LANGFUSE_SECRET_KEY=sk-lf-...
LANGFUSE_HOST=https://cloud.langfuse.com
```

## Tips

- Use `--json` for machine-readable JSON output
- Use `--curl` to preview the HTTP request without executing
- Observations API v2 (`api observations list`, `GET /api/public/v2/observations`) uses cursor pagination: pass `--cursor <meta.cursor>` or use `--all --max-items <N>`; `--limit` max 1000 (default 50). Pagination ends when `meta.cursor` is absent — an empty page can still carry a cursor. Retired read endpoints `/api/public/traces` and `/api/public/observations` return HTTP 410
- Field groups default to `core,basic`; add `basic` for name/level/statusMessage, `usage` for usageDetails/totalCost, `io` for raw string input/output, `metadata`, `model`, `metrics`, `trace_context` for traceName/tags via `--fields core,basic,usage,io`
- Use `--filter '<JSON array>'` for conditions without fixed query parameters (e.g. tags: `[{"type":"arrayOptions","column":"tags","operator":"any of","value":["prod"]}]`; traceName: `[{"type":"string","column":"traceName","operator":"=","value":"<name>"}]`). A condition replaces the same-field query parameter
- To list traces, query root observations (`--is-root-observation=true --fields core,basic,trace_context`) and group by `traceId`; for one trace use `--trace-id <id> --fields core,basic,usage,io --limit 1000 --all`
- Public API is rate limited (30 req/min); use page size 1000 and bounded time ranges (`--from-start-time`/`--to-start-time`), and honor `retry-after` on HTTP 429
- All list commands support filtering — check `<resource> <action> --help` for available options
- Resource names vary by installed CLI version; discover them with `api --help` instead of assuming version-specific aliases
- For traces and observations, prefer the bundled project scripts when their pagination and field projection match the task
