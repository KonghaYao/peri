import type { JsonRpcNotification } from "../src/transport/types";

export function agentEvent(type: string, value: Record<string, unknown>): JsonRpcNotification {
  return {
    method: "peri/agent_event",
    params: { sessionId: "session-new", event: { type, value } },
  };
}

export function runningUpdate(requestId: string, kind = "queued", generation = "generation-1"): JsonRpcNotification {
  return {
    jsonrpc: "2.0", method: "session/update",
    params: {
      sessionId: "session-new",
      update: { sessionUpdate: "state_update", state: "running" },
      _meta: { "peri.requestId": requestId, "peri.generation": generation, "peri.runKind": kind },
    },
  };
}

export function idleUpdate(stopReason: string, requestId?: string): JsonRpcNotification {
  return {
    method: "session/update",
    params: {
      sessionId: "session-new",
      update: { sessionUpdate: "state_update", state: "idle", stopReason },
      _meta: { "peri.pendingContinuation": false, ...(requestId ? { "peri.requestId": requestId } : {}) },
    },
  };
}

export function sessionUpdate(update: Record<string, unknown>, sessionId = "session-new"): JsonRpcNotification {
  return { method: "session/update", params: { sessionId, update } };
}
