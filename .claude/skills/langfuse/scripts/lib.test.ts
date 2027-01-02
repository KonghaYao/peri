import { describe, expect, test } from "bun:test";
import { auditObservationTree, buildObservationParams, buildTraceDiscoveryParams, buildTraceFilterConditions, clampTraceLimit, detectAnomalies, estimateCost, estimateGenerationsCost, fetchObservationRows, fetchObservations, fmtLatency, genTokens, normalizeTraceOrder, parseFilterArgs, parseRetryAfter, sortObservationsChronologically, splitGenerationAgentSegments, summarizeErrors, summarizeLatency, summarizeTokens, summarizeTraceMetrics, totalInputTraffic, traceFromObservations, traceSummariesFromObservations } from "./lib.ts";

describe("Langfuse report pure logic", () => {
  test("usageDetails 将 raw input、cache read、cache creation、output 各计一次且不为负", () => {
    const generation = { usageDetails: { input: 100, cache_read_input_tokens: 20, cache_creation_input_tokens: 30, output: 40 } };
    expect(genTokens(generation)).toEqual({ input: 100, cacheRead: 20, cacheCreate: 30, output: 40 });
    expect(summarizeTokens([generation, { usageDetails: { input: -5, cache_read_input_tokens: -2, cache_creation_input_tokens: "bad", output: -1 } }])).toEqual({ input: 100, cacheRead: 20, cacheCreate: 30, output: 40, effective: 100, calls: 2 });
    expect(estimateCost("unknown-model", { input: 100, cacheRead: 20, cacheCreate: 30, output: 40 })).toBeCloseTo((100 * 2 + 20 * 0.5 + 30 * 2 + 40 * 10) / 1_000_000);
  });

  test("usageDetails 按字段回退 legacy usage 与常见别名", () => {
    expect(genTokens({ usageDetails: {}, usage: { prompt_tokens: 11, completion_tokens: 12, cache_read: 13, cache_creation: 14 } })).toEqual({
      input: 11, output: 12, cacheRead: 13, cacheCreate: 14,
    });
    expect(genTokens({
      usageDetails: { input: 10, output: "bad", cache_read_input_tokens: -1 },
      usage: { outputTokens: 20, cacheReadInputTokens: 50, cacheCreationInputTokens: 7 },
    })).toEqual({ input: 10, output: 20, cacheRead: 50, cacheCreate: 7 });
  });

  test("raw input 小于 cache read 时 effective 不为负且比例分母包含全部输入桶", () => {
    const summary = summarizeTokens([{ usageDetails: { input: 5, cache_read_input_tokens: 100, cache_creation_input_tokens: 10 } }]);
    expect(summary.effective).toBe(5);
    expect(totalInputTraffic(summary)).toBe(115);
  });

  test("成本估算将非有限或负值归零，不产生 NaN", () => {
    expect(estimateCost("unknown-model", { input: Number.NaN, cacheRead: -1, cacheCreate: Number.POSITIVE_INFINITY, output: 1 })).toBe(10 / 1_000_000);
  });
  test("cache creation 使用模型专用价格，缺省时回退 input 价格", () => {
    expect(estimateCost("claude-sonnet-4", { input: 0, cacheRead: 0, cacheCreate: 1_000_000, output: 0 })).toBe(3);
  });

  test("mixed-model 成本按每个 generation 自身模型累加", () => {
    expect(estimateGenerationsCost([
      { model: "claude-sonnet-4", usageDetails: { input: 1_000_000 } },
      { modelName: "gpt-5", usageDetails: { input: 1_000_000 } },
    ])).toBeCloseTo(4.25);
  });

  test("trace 查询 limit 被限制在 API 上限 100", () => {
    expect(clampTraceLimit(500)).toBe(100);
    expect(parseFilterArgs(["--limit", "500"]).limit).toBe(100);
    expect(parseFilterArgs(["500"]).limit).toBe(100);
  });

  test("agent-run 时长优先于缺失的 trace latency", () => {
    expect(summarizeLatency([{ type: "AGENT", name: "agent-run", startTime: "2026-01-01T00:00:00.000Z", endTime: "2026-01-01T00:00:12.500Z" }])).toEqual({ seconds: 12.5, source: "agent-run" });
  });

  test("缺少 agent-run 时使用 observation 时间包络，完全缺失时不可用", () => {
    expect(summarizeLatency([{ startTime: "2026-01-01T00:00:03.000Z", endTime: "2026-01-01T00:00:05.000Z" }, { startTime: "2026-01-01T00:00:01.000Z", endTime: "2026-01-01T00:00:08.000Z" }])).toEqual({ seconds: 7, source: "observations" });
    expect(summarizeLatency([{ startTime: "invalid" }])).toEqual({ seconds: null, source: "unavailable" });
    expect(fmtLatency(summarizeLatency([]))).toBe("N/A");
  });

  test("长 loop 输出统一可解释计数与真实时长", () => {
    const observations = [
      { type: "AGENT", name: "agent-run", startTime: "2026-01-01T00:00:00.000Z", endTime: "2026-01-01T00:02:10.000Z" },
      ...Array.from({ length: 11 }, () => ({ type: "GENERATION", usageDetails: { input: 3000, cache_read_input_tokens: 1000 } })),
      ...Array.from({ length: 12 }, () => ({ type: "TOOL" })),
    ];
    const loop = detectAnomalies(summarizeTraceMetrics(observations)).find((item) => item.type === "loop");
    expect(loop).toMatchObject({ severity: "high" });
    expect(loop?.description).toContain("LLM=11");
    expect(loop?.description).toContain("Tools=12");
    expect(loop?.description).toContain("真实耗时=2m10s");
  });

  test("错误分类不会保留 prompt、工具结果或错误正文", () => {
    const secret = "sentinel-secret";
    const summary = summarizeErrors([
      { type: "GENERATION", level: "ERROR", input: secret, output: secret, statusMessage: secret },
      { type: "TOOL", level: "ERROR", input: secret, output: secret },
      { type: "SPAN", status: "CANCELLED", metadata: { prompt: secret } },
    ]);
    expect(summary).toEqual({ hasError: true, categories: ["cancelled_or_user_aborted", "provider_or_stream_failure", "tool_failure"], failedLlmCalls: 1, failedToolCalls: 1 });
    expect(JSON.stringify(summary)).not.toContain(secret);
  });

  test("稳定 error_class 映射为报告分类，不退化为 unknown", () => {
    const summary = summarizeErrors([
      { type: "SPAN", level: "ERROR", metadata: { error_class: "llm_failure" } },
      { type: "SPAN", level: "ERROR", metadata: { error_class: "tool_failure" } },
      { type: "SPAN", level: "ERROR", metadata: { error_class: "timeout" } },
      { type: "SPAN", level: "ERROR", metadata: { error_class: "rate_limit" } },
    ]);
    expect(summary).toEqual({ hasError: true, categories: ["provider_or_stream_failure", "rate_limit", "timeout", "tool_failure"], failedLlmCalls: 0, failedToolCalls: 0 });
  });

  test("主 agent、subagent、主 agent 被拆为连续的独立段", () => {
    const observations = [
      { id: "main", type: "AGENT", name: "agent-run" }, { id: "child", type: "AGENT", name: "subagent-review" },
      { id: "g1", type: "GENERATION", parentObservationId: "main", startTime: "2026-01-01T00:00:01Z" },
      { id: "g2", type: "GENERATION", parentObservationId: "child", startTime: "2026-01-01T00:00:02Z" },
      { id: "g3", type: "GENERATION", parentObservationId: "main", startTime: "2026-01-01T00:00:03Z" },
    ];
    expect(splitGenerationAgentSegments(observations).map((segment) => [segment.agentObservationId, segment.generationIds])).toEqual([["main", ["g1"]], ["child", ["g2"]], ["main", ["g3"]]]);
  });

  test("observation tree audit 接受 trace root 并报告缺失 parent、重复 ID 与环", () => {
    const audit = auditObservationTree([
      { id: "root", parentObservationId: "trace-1" },
      { id: "child", parentObservationId: "root" },
      { id: "orphan", parentObservationId: "missing" },
      { id: "duplicate", parentObservationId: "trace-1" },
      { id: "duplicate", parentObservationId: "trace-1" },
      { id: "cycle-a", parentObservationId: "cycle-b" },
      { id: "cycle-b", parentObservationId: "cycle-a" },
    ], "trace-1");

    expect(audit.duplicateIds).toEqual(["duplicate"]);
    expect(audit.missingParents).toEqual([{ id: "orphan", parentObservationId: "missing" }]);
    expect(audit.cycles).toEqual([["cycle-a", "cycle-b", "cycle-a"]]);
  });

  test("v2 observations 参数使用 cursor 分页、1000 页上限与字段组", () => {
    const params = buildObservationParams({
      traceId: "trace-1",
      fields: "core,basic",
      limit: 5000,
      cursor: "cursor-2",
      fromStartTime: "2027-01-01T00:00:00Z",
      toStartTime: "2027-01-02T00:00:00Z",
      isRootObservation: true,
      filter: [{ type: "arrayOptions", column: "tags", operator: "any of", value: ["prod"] }],
    });
    expect(params.get("limit")).toBe("1000");
    expect(params.get("fields")).toBe("core,basic");
    expect(params.get("cursor")).toBe("cursor-2");
    expect(params.get("traceId")).toBe("trace-1");
    expect(params.get("fromStartTime")).toBe("2027-01-01T00:00:00Z");
    expect(params.get("toStartTime")).toBe("2027-01-02T00:00:00Z");
    expect(params.get("isRootObservation")).toBe("true");
    expect(JSON.parse(params.get("filter")!)).toEqual([{ type: "arrayOptions", column: "tags", operator: "any of", value: ["prod"] }]);
  });

  test("trace 发现映射到 root observations 与 tags filter", () => {
    expect(buildTraceFilterConditions({})).toEqual([]);
    expect(buildTraceFilterConditions({ tags: ["prod", "canary"] })).toEqual([
      { type: "arrayOptions", column: "tags", operator: "any of", value: ["prod", "canary"] },
    ]);
    const params = buildTraceDiscoveryParams({
      fromTimestamp: "2027-01-01T00:00:00Z",
      toTimestamp: "2027-01-02T00:00:00Z",
      tags: ["prod"],
      userId: "user-1",
      sessionId: "session-1",
      orderBy: "timestamp.desc",
    });
    expect(params.get("isRootObservation")).toBe("true");
    expect(params.get("fields")).toBe("core,basic,trace_context");
    expect(params.get("limit")).toBe("1000");
    expect(params.get("sessionId")).toBe("session-1");
    expect(params.get("userId")).toBe("user-1");
    expect(params.get("fromStartTime")).toBe("2027-01-01T00:00:00Z");
    expect(params.get("toStartTime")).toBe("2027-01-02T00:00:00Z");
    expect(JSON.parse(params.get("filter")!)).toEqual([
      { type: "arrayOptions", column: "tags", operator: "any of", value: ["prod"] },
    ]);
  });

  test("v2 未知 --order 回退默认 timestamp.desc", () => {
    expect(buildTraceDiscoveryParams({ orderBy: "latency.desc" }).toString()).toBe(
      buildTraceDiscoveryParams({}).toString(),
    );
    expect(normalizeTraceOrder("latency.desc")).toBe("timestamp.desc");
    expect(normalizeTraceOrder("timestamp.asc")).toBe("timestamp.asc");
    expect(buildTraceDiscoveryParams({ orderBy: "timestamp.asc" }).get("isRootObservation")).toBe("true");
  });

  test("从 observation 行重建 trace：最早 startTime、traceName 回退 root name、tags 合并", () => {
    const observations = [
      { traceId: "trace-1", type: "SPAN", name: "child", parentObservationId: "root", startTime: "2027-01-01T00:02:00Z", endTime: "2027-01-01T00:02:01Z", sessionId: "sess", tags: ["b"] },
      { traceId: "trace-1", type: "SPAN", name: "root", parentObservationId: null, isRootObservation: true, startTime: "2027-01-01T00:01:00Z", endTime: "2027-01-01T00:01:00Z", sessionId: "sess", userId: "u", tags: ["a"] },
    ];
    expect(traceFromObservations(observations, "trace-1")).toEqual({
      id: "trace-1", timestamp: "2027-01-01T00:01:00Z", name: "root", userId: "u", sessionId: "sess", tags: ["a", "b"],
    });
    expect(traceFromObservations([{ ...observations[0], traceName: "turn-1" }], "trace-1").name).toBe("turn-1");
  });

  test("trace 根行按 traceId 聚合，name 过滤按重建后的 trace name 精确匹配", () => {
    const rows = [
      { traceId: "trace-a", name: "root-a", parentObservationId: null, startTime: "2027-01-01T00:01:00Z" },
      { traceId: "trace-b", name: "root-b", parentObservationId: null, startTime: "2027-01-01T00:02:00Z" },
      { traceId: "trace-b", name: "dup", parentObservationId: null, startTime: "2027-01-01T00:02:30Z" },
    ];
    const all = traceSummariesFromObservations(rows);
    expect(all.map((trace) => trace.id)).toEqual(["trace-a", "trace-b"]);
    expect(all.find((trace) => trace.id === "trace-b")?.timestamp).toBe("2027-01-01T00:02:00Z");
    expect(traceSummariesFromObservations(rows, "root-b").map((trace) => trace.id)).toEqual(["trace-b"]);
    expect(traceSummariesFromObservations(rows, "missing")).toEqual([]);
  });

  test("429 retry-after 解析支持秒、HTTP 日期、缺省值与上限", () => {
    const now = Date.parse("2027-01-01T00:00:00Z");
    expect(parseRetryAfter("2", now)).toBe(2000);
    expect(parseRetryAfter("999", now)).toBe(120000);
    expect(parseRetryAfter("Fri, 01 Jan 2027 00:00:30 GMT", now)).toBe(30000);
    expect(parseRetryAfter(null, now)).toBe(5000);
    expect(parseRetryAfter("invalid", now)).toBe(5000);
  });

  test("页数上限截断返回已取行与 truncated 标记，不抛错", async () => {
    const warnings: string[] = [];
    const originalError = console.error;
    const keys = ["LANGFUSE_HOST", "LANGFUSE_BASE_URL", "LANGFUSE_PUBLIC_KEY", "LANGFUSE_SECRET_KEY"] as const;
    const snapshot = Object.fromEntries(keys.map((key) => [key, process.env[key]]));
    const originalFetch = globalThis.fetch;
    process.env.LANGFUSE_HOST = "https://langfuse.example.test";
    delete process.env.LANGFUSE_BASE_URL;
    process.env.LANGFUSE_PUBLIC_KEY = "pk-test";
    process.env.LANGFUSE_SECRET_KEY = "sk-test";
    let pages = 0;
    globalThis.fetch = (async () => {
      pages++;
      return new Response(
        JSON.stringify({
          data: [{ id: `row-${pages}`, startTime: `2027-01-01T00:00:0${pages}Z` }],
          meta: { cursor: `cursor-${pages}` },
        }),
        { status: 200, headers: { "content-type": "application/json" } },
      );
    }) as typeof fetch;
    console.error = (...args: unknown[]) => { warnings.push(args.map(String).join(" ")); };
    try {
      const traceResult = await fetchObservations("trace-1", undefined, 2);
      expect(pages).toBe(2);
      expect(traceResult.truncated).toBe(true);
      expect(traceResult.pages).toBe(2);
      expect(traceResult.observations.map((row) => row.id)).toEqual(["row-1", "row-2"]);
      const rowResult = await fetchObservationRows({ traceId: "trace-1" }, 1);
      expect(rowResult.truncated).toBe(true);
      expect(rowResult.observations.map((row) => row.id)).toEqual(["row-3"]);
      expect(warnings.some((line) => line.includes("truncated"))).toBe(true);
    } finally {
      globalThis.fetch = originalFetch;
      console.error = originalError;
      for (const key of keys) {
        if (snapshot[key] === undefined) delete process.env[key];
        else process.env[key] = snapshot[key];
      }
    }
  });

  test("429 保留有界重试：重试 3 次后成功，持续 429 时第 4 次失败", async () => {
    const originalError = console.error;
    const keys = ["LANGFUSE_HOST", "LANGFUSE_BASE_URL", "LANGFUSE_PUBLIC_KEY", "LANGFUSE_SECRET_KEY"] as const;
    const snapshot = Object.fromEntries(keys.map((key) => [key, process.env[key]]));
    const originalFetch = globalThis.fetch;
    process.env.LANGFUSE_HOST = "https://langfuse.example.test";
    delete process.env.LANGFUSE_BASE_URL;
    process.env.LANGFUSE_PUBLIC_KEY = "pk-test";
    process.env.LANGFUSE_SECRET_KEY = "sk-test";
    console.error = () => {};
    try {
      let calls = 0;
      globalThis.fetch = (async () => {
        calls++;
        if (calls <= 3) return new Response("", { status: 429, headers: { "retry-after": "0" } });
        return new Response(JSON.stringify({ data: [{ id: "ok" }], meta: {} }), { status: 200, headers: { "content-type": "application/json" } });
      }) as typeof fetch;
      const result = await fetchObservations("trace-1", undefined, 1);
      expect(calls).toBe(4);
      expect(result.observations.map((row) => row.id)).toEqual(["ok"]);

      calls = 0;
      globalThis.fetch = (async () => {
        calls++;
        return new Response("", { status: 429, headers: { "retry-after": "0" } });
      }) as typeof fetch;
      await expect(fetchObservations("trace-1", undefined, 1)).rejects.toThrow(/HTTP 429/);
      expect(calls).toBe(4);
    } finally {
      globalThis.fetch = originalFetch;
      console.error = originalError;
      for (const key of keys) {
        if (snapshot[key] === undefined) delete process.env[key];
        else process.env[key] = snapshot[key];
      }
    }
  });

  test("v2 倒序 observation 恢复为时间正序，无时间戳行保持原顺序", () => {
    const sorted = sortObservationsChronologically([
      { id: "late", startTime: "2027-01-01T00:03:00Z" },
      { id: "unknown" },
      { id: "early", startTime: "2027-01-01T00:01:00Z" },
      { id: "mid", startTime: "2027-01-01T00:02:00Z" },
    ]);
    expect(sorted.map((observation: any) => observation.id)).toEqual(["early", "mid", "late", "unknown"]);
  });

  test("近期活动或缺少 root 的缺失 parent 归为进行中提示，旧 trace 仍为硬失败", () => {
    const now = Date.parse("2027-01-01T13:05:00Z");
    const recent = [
      { id: "root", parentObservationId: null, isRootObservation: true, startTime: "2027-01-01T12:56:50Z", endTime: "2027-01-01T12:56:50Z" },
      { id: "open-child", parentObservationId: "open-parent", startTime: "2027-01-01T13:04:40Z", endTime: "2027-01-01T13:04:40Z" },
    ];
    const inProgress = auditObservationTree(recent, "trace-1", { now });
    expect(inProgress.likelyInProgress).toBe(true);
    expect(inProgress.pendingParents).toEqual([{ id: "open-child", parentObservationId: "open-parent" }]);
    expect(inProgress.hardMissingParents).toEqual([]);

    const completed = auditObservationTree([
      { id: "root", parentObservationId: null, startTime: "2027-01-01T10:56:50Z", endTime: "2027-01-01T10:56:50Z" },
      { id: "orphan", parentObservationId: "missing", startTime: "2027-01-01T10:57:00Z", endTime: "2027-01-01T10:57:01Z" },
    ], "trace-1", { now });
    expect(completed.likelyInProgress).toBe(false);
    expect(completed.pendingParents).toEqual([]);
    expect(completed.hardMissingParents).toEqual([{ id: "orphan", parentObservationId: "missing" }]);

    const rootless = auditObservationTree([
      { id: "child", parentObservationId: "missing-root", startTime: "2026-01-01T00:00:00Z", endTime: "2026-01-01T00:00:01Z" },
    ], "trace-1", { now });
    expect(rootless.likelyInProgress).toBe(true);
    expect(rootless.pendingParents).toEqual([{ id: "child", parentObservationId: "missing-root" }]);
  });
});
