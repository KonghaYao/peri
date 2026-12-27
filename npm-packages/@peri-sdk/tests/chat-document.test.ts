import { describe, expect, test } from "bun:test";
import * as Y from "yjs";
import { ChatDocument } from "../src/view/chat-document";
import { PeriInstance } from "../src/agent/peri-instance";
import { COMPACTION_STATUS } from "../src/state/session-projection";
import type { JsonRpcNotification } from "../src/transport/types";
import type { Transport } from "../src/transport/types";

function update(
  sessionId: string,
  sessionUpdate: string,
  fields: Record<string, unknown>,
  eventId?: string,
): JsonRpcNotification {
  return {
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId,
      update: { sessionUpdate, ...fields },
      ...(eventId ? { _meta: { peri: { eventId } } } : {}),
    },
  };
}

function runningUpdate(requestId: string, kind = "queued", generation = "generation-1"): JsonRpcNotification {
  return {
    jsonrpc: "2.0", method: "session/update",
    params: {
      sessionId: "s1",
      update: { sessionUpdate: "state_update", state: "running" },
      _meta: { "peri.requestId": requestId, "peri.generation": generation, "peri.runKind": kind },
    },
  };
}

function idleUpdate(stopReason: string, requestId?: string): JsonRpcNotification {
  return {
    jsonrpc: "2.0", method: "session/update",
    params: {
      sessionId: "s1",
      update: { sessionUpdate: "state_update", state: "idle", stopReason },
      ...(requestId ? { _meta: { "peri.requestId": requestId } } : {}),
    },
  };
}

function textChunk(sessionId: string, kind: string, messageId: string, text: string, eventId?: string) {
  return update(sessionId, kind, { messageId, content: { type: "text", text } }, eventId);
}

function entries(docs: ChatDocument): Array<Y.Map<unknown>> {
  const root = docs.chat.getMap<unknown>("root");
  const order = root.get("entryOrder") as Y.Array<string>;
  const byId = root.get("entries") as Y.Map<Y.Map<unknown>>;
  return order.toArray().map((id) => byId.get(id)!);
}

function blocks(entry: Y.Map<unknown>): Array<Y.Map<unknown>> {
  const order = entry.get("blockOrder") as Y.Array<string>;
  const byId = entry.get("blocks") as Y.Map<Y.Map<unknown>>;
  return order.toArray().map((id) => byId.get(id)!);
}

function textOf(entry: Y.Map<unknown>, type: string): string {
  return blocks(entry)
    .filter((block) => block.get("type") === type)
    .map((block) => (block.get("text") as Y.Text).toString())
    .join("");
}

const USER_ONE = "00000000-0000-4000-8000-000000000001";
const ASSISTANT_ONE = "00000000-0000-4000-8000-000000000002";
const USER_TWO = "00000000-0000-4000-8000-000000000003";
const ASSISTANT_TWO = "00000000-0000-4000-8000-000000000004";

function agentEvent(sessionId: string, type: string, value?: Record<string, unknown>): JsonRpcNotification {
  return {
    jsonrpc: "2.0",
    method: "peri/agent_event",
    params: { sessionId, event: value ? { type, value } : { type } },
  };
}

describe("ACP to Yjs session documents", () => {
  test("streams user, thought, and answer chunks into ordered Yjs entries", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", "user-1", "Build it"));
    docs.accept(textChunk("s1", "agent_thought_chunk", "assistant-1", "First "));
    docs.accept(textChunk("s1", "agent_thought_chunk", "assistant-1", "inspect"));
    docs.accept(textChunk("s1", "agent_message_chunk", "assistant-1", "Done"));

    expect(docs.chat).toBeInstanceOf(Y.Doc);
    expect(docs.session).toBeInstanceOf(Y.Doc);
    const visible = entries(docs);
    expect(visible.map((entry) => entry.get("role"))).toEqual(["user", "assistant"]);
    expect(textOf(visible[0]!, "text")).toBe("Build it");
    expect(textOf(visible[1]!, "reasoning")).toBe("First inspect");
    expect(textOf(visible[1]!, "text")).toBe("Done");
    expect(blocks(visible[1]!).find((block) => block.get("type") === "text")?.get("text"))
      .toBeInstanceOf(Y.Text);
  });

  test("tool calls keep their identity and a terminal status cannot regress", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", "user-1", "Read README.md"));
    docs.accept(update("s1", "tool_call_update", {
      toolCallId: "call-1", title: "Read", status: "in_progress",
      rawInput: { path: "README.md" },
    }));
    docs.accept(update("s1", "tool_call_update", {
      toolCallId: "call-1", status: "completed", title: "Read",
      content: [{ type: "text", text: "contents" }],
    }));
    docs.accept(update("s1", "tool_call_update", {
      toolCallId: "call-1", status: "in_progress", title: "Read",
    }));

    const root = docs.chat.getMap<unknown>("root");
    const toolCalls = root.get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(toolCalls.size).toBe(1);
    const call = toolCalls.get("call-1")!;
    expect(call.get("toolCallId")).toBe("call-1");
    expect(call.get("name")).toBe("Read");
    expect(call.get("status")).toBe("completed");
  });

  test("a canonical rewind snapshot does not claim an unpaired tool call succeeded", () => {
    const docs = new ChatDocument();
    docs.accept(agentEvent("s1", "rewind_completed", {
      messages: [
        { role: "user", id: USER_ONE, content: "Run a tool" },
        {
          role: "assistant", id: ASSISTANT_ONE,
          content: [{ type: "tool_use", id: "call-without-result", name: "Read" }],
        },
      ],
    }));

    const tools = docs.chat.getMap<unknown>("root").get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(tools.get("call-without-result")?.get("status")).not.toBe("completed");
  });

  test("a new user turn cancels the unfinished assistant and its tool", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "First request"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Working"));
    docs.accept(update("s1", "tool_call_update", {
      toolCallId: "call-in-progress", title: "Read", status: "in_progress",
    }));
    docs.accept(textChunk("s1", "user_message_chunk", USER_TWO, "Second request"));

    const visible = entries(docs);
    const tools = docs.chat.getMap<unknown>("root").get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(visible[1]?.get("status")).toBe("cancelled");
    expect(tools.get("call-in-progress")?.get("status")).toBe("cancelled");
    expect(visible[3]?.get("status")).toBe("pending");
  });

  test("a late chunk from a terminal turn does not create a phantom turn", () => {
    const docs = new ChatDocument();
    docs.accept(runningUpdate("request-1"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Answer"));
    docs.accept(idleUpdate("end_turn", "request-1"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_TWO, "Late old output"));

    expect(entries(docs)).toHaveLength(2);
    expect(textOf(entries(docs)[1]!, "text")).toBe("Answer");
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("activeTurnStatus")).toBe("completed");
  });

  test("rewind keeps the live turn, its request identity, and pending interactions", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Before rewind"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "partial answer"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    const liveTurn = info.get("activeTurnId");
    const liveStatus = info.get("activeTurnStatus");
    const liveRequest = info.get("activeRequestId");
    docs.accept(runningUpdate("request-live"));
    expect(info.get("pendingRequestId")).toBe("request-live");
    const pending = new Y.Map<unknown>();
    pending.set("1", { id: 1, kind: "permission", sessionId: "s1", toolCallId: "call-1" });
    info.set("pendingInteractions", pending);
    info.set("activeTurnInteractionStatus", "awaiting_permission");

    docs.accept(agentEvent("s1", "rewind_completed", { messages: [] }));

    // 范围真的变了：窗口按保留消息刷新（这里为空），但执行状态与未决交互不能跟着清空。
    expect(entries(docs)).toHaveLength(0);
    expect(info.get("activeTurnId")).toBe(liveTurn);
    expect(info.get("activeTurnStatus")).toBe(liveStatus);
    expect(info.get("activeRequestId")).toBe(liveRequest);
    expect(info.get("pendingRequestId")).toBe("request-live");
    expect(info.get("pendingInteractions")).toBe(pending);
    expect(info.get("activeTurnInteractionStatus")).toBe("awaiting_permission");
  });

  test("replayed notifications with an explicit event id do not append text twice", () => {
    const docs = new ChatDocument();
    const first = textChunk("s1", "user_message_chunk", "user-1", "Hello", "event-1");
    const second = textChunk("s1", "agent_message_chunk", "assistant-1", "World", "event-2");
    docs.accept(first);
    docs.accept(second);
    const before = docs.chat.getMap("root").toJSON();

    docs.accept(first);
    docs.accept(second);

    expect(docs.chat.getMap("root").toJSON()).toEqual(before);
    expect(entries(docs)).toHaveLength(2);
  });

  test("ACP replay chunks carrying the same messageId replace prior live text", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", "user-1", "Hello"));
    docs.accept(textChunk("s1", "agent_message_chunk", "assistant-1", "World"));

    // session/resume replays complete message content with the canonical messageId.
    // When the replay capability is negotiated, ACP marks the chunk itself.
    docs.accept(update("s1", "user_message_chunk", {
      messageId: "user-1", content: { type: "text", text: "Hello" },
      _meta: { periReplay: true },
    }));
    docs.accept(update("s1", "agent_message_chunk", {
      messageId: "assistant-1", content: { type: "text", text: "World" },
      _meta: { periReplay: true },
    }));

    const visible = entries(docs);
    expect(visible).toHaveLength(2);
    expect(textOf(visible[0]!, "text")).toBe("Hello");
    expect(textOf(visible[1]!, "text")).toBe("World");
  });

  test("multiple replay chunks of one user message preserve every text block", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "live draft"));
    docs.accept(update("s1", "user_message_chunk", {
      messageId: USER_ONE, content: { type: "text", text: "first " }, _meta: { periReplay: true },
    }));
    docs.accept(update("s1", "user_message_chunk", {
      messageId: USER_ONE, content: { type: "text", text: "second" }, _meta: { periReplay: true },
    }));
    expect(textOf(entries(docs)[0]!, "text")).toBe("first second");
  });

  test("a later replayed user turn completes the prior historical assistant", () => {
    const docs = new ChatDocument();
    const replay = (kind: string, messageId: string, text: string) => update("s1", kind, {
      messageId, content: { type: "text", text }, _meta: { periReplay: true },
    });
    docs.accept(replay("user_message_chunk", USER_ONE, "First"));
    docs.accept(replay("agent_message_chunk", ASSISTANT_ONE, "First reply"));
    docs.accept(replay("user_message_chunk", USER_TWO, "Second"));
    expect(entries(docs)[1]!.get("status")).toBe("completed");
  });

  test("different assistant messageIds in one turn remain separate entries", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Run tool, then answer"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "I will inspect."));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_TWO, "Inspection complete."));

    const visible = entries(docs);
    expect(visible.map((entry) => entry.get("role"))).toEqual(["user", "assistant", "assistant"]);
    expect(textOf(visible[1]!, "text")).toBe("I will inspect.");
    expect(textOf(visible[2]!, "text")).toBe("Inspection complete.");
  });

  test("adjacent identical text blocks in one replayed assistant message both survive", () => {
    const docs = new ChatDocument();
    docs.accept(update("s1", "user_message_chunk", {
      messageId: USER_ONE, content: { type: "text", text: "Echo" },
      _meta: { periReplay: true },
    }));
    for (const part of ["ha", "ha"]) {
      docs.accept(update("s1", "agent_message_chunk", {
        messageId: ASSISTANT_ONE, content: { type: "text", text: part },
        _meta: { periReplay: true },
      }));
    }

    expect(textOf(entries(docs)[1]!, "text")).toBe("haha");
  });

  test("child and replay state updates never change foreground request identity or completion", () => {
    const docs = new ChatDocument();
    const scopes = [
      { _meta: { periReplay: true } },
      { _meta: { peri: { sourceAgentId: "child" } } },
      { updateMeta: { periReplay: true } },
    ];
    const scoped = (frame: JsonRpcNotification, scope: typeof scopes[number]) => {
      const params = frame.params as { _meta?: object; update: object };
      docs.accept({ ...frame, params: {
        ...params, _meta: { ...params._meta, ...scope._meta },
        update: { ...params.update, _meta: scope.updateMeta },
      } });
    };
    docs.accept(runningUpdate("primary"));
    for (const scope of scopes) scoped(runningUpdate("wrong"), scope);
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Answer"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("activeRequestId")).toBe("primary");
    for (const scope of scopes) scoped(idleUpdate("end_turn", "primary"), scope);
    docs.accept(idleUpdate("end_turn"));
    expect(info.get("activeTurnStatus")).toBe("running");
    docs.accept(idleUpdate("end_turn", "primary"));
    expect(info.get("activeTurnStatus")).toBe("completed");
  });

  test("ACP turn completion finalizes the assistant entry without adding a message", () => {
    const docs = new ChatDocument();
    docs.accept(runningUpdate("request-1"));
    docs.accept(textChunk("s1", "user_message_chunk", "user-1", "Question"));
    docs.accept(textChunk("s1", "agent_message_chunk", "assistant-1", "Answer"));
    docs.accept(idleUpdate("end_turn", "request-1"));

    const visible = entries(docs);
    expect(visible).toHaveLength(2);
    expect(visible[1]!.get("status")).toBe("completed");
    expect(textOf(visible[1]!, "text")).toBe("Answer");
  });

  test("max_tokens turn done keeps an incomplete terminal state", () => {
    const docs = new ChatDocument();
    docs.accept(runningUpdate("request-1"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Long answer"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Partial answer"));
    docs.accept(idleUpdate("max_tokens", "request-1"));

    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("activeTurnStatus")).not.toBe("completed");
    expect(entries(docs)[1]!.get("status")).not.toBe("completed");
    expect(textOf(entries(docs)[1]!, "text")).toBe("Partial answer");
  });

  test("a late idle update from an older input request cannot finish the next turn", () => {
    const docs = new ChatDocument();
    docs.accept(runningUpdate("old-request"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "First"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "First reply"));
    docs.accept(runningUpdate("new-request"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_TWO, "Second"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_TWO, "Second reply"));

    docs.accept(idleUpdate("end_turn", "old-request"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("activeTurnStatus")).toBe("running");
    expect(entries(docs).at(-1)?.get("status")).toBe("streaming");

    docs.accept(idleUpdate("end_turn", "new-request"));
    expect(info.get("activeTurnStatus")).toBe("completed");
    expect(entries(docs).at(-1)?.get("status")).toBe("completed");
  });

  test("a late identified done cannot finish a later turn without a tagged running update", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "First"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "First reply"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_TWO, "Second"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_TWO, "Second reply"));

    docs.accept(idleUpdate("end_turn", "old-request"));

    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("activeTurnStatus")).toBe("running");
    expect(entries(docs).at(-1)?.get("status")).toBe("streaming");
  });

  test("cancel requested stops new deltas and done closes the same turn", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Stop"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Before"));
    expect(docs.applyFact({ kind: "turn-cancel", restore: false })).toBe(true);
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, " after"));
    docs.accept(idleUpdate("cancelled"));
    expect(textOf(entries(docs)[1]!, "text")).toBe("Before");
    expect(entries(docs)[1]!.get("status")).toBe("cancelled");
  });

  test("separate Agent session document pairs do not share state", () => {
    const first = new ChatDocument();
    const second = new ChatDocument();
    first.accept(textChunk("s1", "user_message_chunk", "user-1", "Only first"));
    second.accept(textChunk("s2", "user_message_chunk", "user-2", "Only second"));

    expect(textOf(entries(first)[0]!, "text")).toBe("Only first");
    expect(textOf(entries(second)[0]!, "text")).toBe("Only second");
    expect(first.chat).not.toBe(second.chat);
    expect(first.session).not.toBe(second.session);
  });

  test("subagent lifecycle is mirrored as safe task state", () => {
    const docs = new ChatDocument();
    docs.accept(agentEvent("s1", "subagent_started", {
      instance_id: "child-1", agent_name: "reviewer", is_background: true,
    }));
    docs.accept(agentEvent("s1", "subagent_stopped", {
      instance_id: "child-1", agent_name: "reviewer", is_error: true,
      result: "private tool output", subagent_failure: { diagnostic: "private path" },
    }));
    docs.accept(agentEvent("s1", "subagent_started", {
      instance_id: "child-1", agent_name: "reviewer", is_background: true,
    }));

    const root = docs.session.getMap<unknown>("root");
    const tasks = root.get("tasks") as Y.Map<Y.Map<unknown>>;
    expect(tasks.size).toBe(1);
    expect(tasks.get("child-1")?.get("status")).toBe("failed");
    expect(JSON.stringify(root.toJSON())).not.toContain("private tool output");
    expect(JSON.stringify(root.toJSON())).not.toContain("private path");
  });

  test("background task snapshot recovers a missed start and update", () => {
    const docs = new ChatDocument();
    docs.accept({
      jsonrpc: "2.0", method: "peri/unstable_event",
      params: {
        sessionId: "s1", event: "bg-task-snapshot",
        data: {
          revision: 4,
          tasks: [{
            task_id: "bg-1", kind: "workflow", summary: "Build project",
            started_at: "2026-10-04T00:00:00Z", status: "running",
            duration_ms: 0, output_preview: null,
          }],
        },
      },
    });
    docs.accept({
      jsonrpc: "2.0", method: "peri/unstable_event",
      params: {
        sessionId: "s1", event: "bg-task-updated",
        data: { task_id: "bg-1", status: "awaiting_input", revision: 5 },
      },
    });

    const root = docs.session.getMap<unknown>("root");
    const tasks = root.get("tasks") as Y.Map<Y.Map<unknown>>;
    expect(tasks.get("bg-1")?.get("kind")).toBe("background");
    expect(tasks.get("bg-1")?.get("status")).toBe("unobserved:awaiting_input");
    expect((root.get("taskOrder") as Y.Array<string>).toArray()).toEqual(["bg-1"]);
  });

  test("rewind replaces streamed chat with exactly the retained canonical messages", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Keep question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Keep answer"));
    docs.accept(textChunk("s1", "user_message_chunk", USER_TWO, "Remove question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_TWO, "Remove answer"));
    expect(entries(docs)).toHaveLength(4);
    const peer = new Y.Doc();
    Y.applyUpdate(peer, Y.encodeStateAsUpdate(docs.chat));

    const retained = [
      { role: "system", id: "00000000-0000-4000-8000-000000000099", content: "Private system instructions" },
      { role: "user", id: USER_ONE, content: "Keep question" },
      { role: "assistant", id: ASSISTANT_ONE, content: "Keep answer" },
    ];
    docs.accept(agentEvent("s1", "rewind_completed", {
      summary: "Rewound two messages", messages: retained,
    }));

    const visible = entries(docs);
    expect(visible).toHaveLength(2);
    expect(visible.map((entry) => entry.get("role"))).toEqual(["user", "assistant"]);
    expect(textOf(visible[0]!, "text")).toBe("Keep question");
    expect(textOf(visible[1]!, "text")).toBe("Keep answer");
    expect(JSON.stringify(docs.chat.getMap("root").toJSON())).not.toContain("Remove question");
    expect(JSON.stringify(docs.chat.getMap("root").toJSON())).not.toContain("Remove answer");
    expect(JSON.stringify(docs.chat.getMap("root").toJSON())).not.toContain("Private system instructions");
    Y.applyUpdate(peer, Y.encodeStateAsUpdate(docs.chat, Y.encodeStateVector(peer)));
    expect(peer.getMap("root").toJSON()).toEqual(docs.chat.getMap("root").toJSON());
  });

  test("rewind keeps root collection handles for Yjs observers", () => {
    const docs = new ChatDocument();
    const root = docs.chat.getMap<unknown>("root");
    const order = root.get("entryOrder");
    const entriesMap = root.get("entries");
    const toolsMap = root.get("toolCalls");
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Before"));
    docs.accept(agentEvent("s1", "rewind_completed", { messages: [] }));
    expect(root.get("entryOrder")).toBe(order);
    expect(root.get("entries")).toBe(entriesMap);
    expect(root.get("toolCalls")).toBe(toolsMap);
  });

  test("compact keeps the loaded window, live turn, and pending interactions", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Old question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "Old answer"));
    docs.accept(update("s1", "tool_call_update", { toolCallId: "call-live", title: "Read", status: "in_progress" }));
    docs.accept(runningUpdate("request-live"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    const liveTurn = info.get("activeTurnId");
    const liveStatus = info.get("activeTurnStatus");
    const liveRequest = info.get("activeRequestId");
    const pending = new Y.Map<unknown>();
    pending.set("1", { id: 1, kind: "permission", sessionId: "s1", toolCallId: "call-live" });
    info.set("pendingInteractions", pending);
    const before = entries(docs).map((entry) => entry.get("entryId"));

    const committed = [
      { role: "user", id: USER_TWO, content: "Current question" },
      { role: "assistant", id: ASSISTANT_TWO, content: [{ type: "text", text: "Current answer" }] },
    ];
    docs.accept(agentEvent("s1", "compact_completed", {
      summary: "Compacted context", messages: committed,
      trigger: "auto", strategy: "full", affected_count: 2,
      estimated_tokens_saved: 100, files: [], skills: [],
    }));

    // REQ-C02 / A12：模型上下文收缩不等于界面删除历史——已加载窗口逐条保留。
    expect(entries(docs).map((entry) => entry.get("entryId"))).toEqual(before);
    expect(textOf(entries(docs)[0]!, "text")).toBe("Old question");
    expect(textOf(entries(docs)[1]!, "text")).toBe("Old answer");
    expect(JSON.stringify(docs.chat.getMap("root").toJSON())).not.toContain("Current question");
    // Compact 展示语义仍走既有元数据；执行状态与未决交互保留。
    expect(info.get("compactionStatus")).toBe("completed");
    expect(info.get("compaction")).toMatchObject({ status: "completed", trigger: "auto", strategy: "full" });
    expect(info.get("activeTurnId")).toBe(liveTurn);
    expect(info.get("activeTurnStatus")).toBe(liveStatus);
    expect(info.get("activeRequestId")).toBe(liveRequest);
    expect(info.get("pendingRequestId")).toBe("request-live");
    expect(info.get("pendingInteractions")).toBe(pending);
    // 未完成工具保持实时状态，不因 Compact 被批量中止。
    const tools = docs.chat.getMap<unknown>("root").get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(tools.get("call-live")?.get("status")).toBe("running");
  });

  test("compact failure only updates the failure display", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Keep me"));
    docs.accept(update("s1", "tool_call_update", { toolCallId: "call-live", title: "Read", status: "in_progress" }));
    docs.accept(agentEvent("s1", "compact_started"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("compactionStatus")).toBe("running");
    docs.accept(agentEvent("s1", "agent_execution_failed", { message: "provider detail" }));

    // 失败只反映在执行状态上：消息区与工具状态不被清空。
    expect(entries(docs)).toHaveLength(2);
    expect(textOf(entries(docs)[0]!, "text")).toBe("Keep me");
    expect(info.get("activeTurnStatus")).toBe("error");
    const tools = docs.chat.getMap<unknown>("root").get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(tools.get("call-live")?.get("status")).toBe("cancelled");
    // 轮次失败时 Compact 没有上报终态：展示收敛为失败，不能停在 running（A12）。
    expect(info.get("compactionStatus")).toBe(COMPACTION_STATUS.failed);
    expect(info.get("compaction")).toMatchObject({ status: COMPACTION_STATUS.failed });
  });

  test("a manual compact failure converges the compact display (A12)", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Keep me"));
    docs.accept(update("s1", "tool_call_update", { toolCallId: "call-live", title: "Read", status: "in_progress" }));
    docs.accept(agentEvent("s1", "compact_started"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    expect(info.get("compactionStatus")).toBe("running");

    // 手动 Compact 的真实失败载体：pipeline EarlyReturn → CommandFeedback(Error, UiOnly)
    // → AcpEvent::CommandFeedback（peri-acp/src/event/{mod.rs,mapper.rs}），
    // 经 peri/agent_event 以 `{type, value:{level, message, channel}}` 抵达。
    docs.accept(agentEvent("s1", "command_feedback", {
      level: "error", message: "compact produced no effect", channel: "uiOnly",
    }));

    expect(info.get("compactionStatus")).toBe(COMPACTION_STATUS.failed);
    expect(info.get("compaction")).toMatchObject({
      status: COMPACTION_STATUS.failed, message: "compact produced no effect",
    });
    // 失败只更新失败展示：消息区、工具与未决交互不被清空。
    expect(entries(docs)).toHaveLength(2);
    expect(textOf(entries(docs)[0]!, "text")).toBe("Keep me");
    const tools = docs.chat.getMap<unknown>("root").get("toolCalls") as Y.Map<Y.Map<unknown>>;
    expect(tools.get("call-live")?.get("status")).toBe("running");
  });

  test("a cancelled manual compact converges the compact display (A12)", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Keep me"));
    docs.accept(agentEvent("s1", "compact_started"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;

    // 取消不是执行失败：服务端发 Warning「compact cancelled」（compact_pipeline.rs 的
    // PipelineOutcome::Cancelled 分支），SDK 侧同样必须离开 running。
    docs.accept(agentEvent("s1", "command_feedback", {
      level: "warning", message: "compact cancelled", channel: "uiOnly",
    }));

    expect(info.get("compactionStatus")).toBe(COMPACTION_STATUS.cancelled);
    expect(info.get("compaction")).toMatchObject({
      status: COMPACTION_STATUS.cancelled, message: "compact cancelled",
    });
    // 取消同样只更新展示：已加载的窗口逐条保留（user + assistant 占位）。
    expect(entries(docs)).toHaveLength(2);
    expect(textOf(entries(docs)[0]!, "text")).toBe("Keep me");
  });

  test("feedback from another command never rewrites the compact display (A12)", () => {
    const docs = new ChatDocument();
    docs.accept(agentEvent("s1", "compact_started"));
    docs.accept(agentEvent("s1", "compact_completed", {
      trigger: "manual", strategy: "full", affected_count: 2, estimated_tokens_saved: 100,
      messages: [],
    }));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    const compaction = info.get("compaction");

    // 没有进行中的 Compact 时，命令反馈与本展示无关（feedback 不带命令名）。
    docs.accept(agentEvent("s1", "command_feedback", {
      level: "error", message: "/clear failed", channel: "uiOnly",
    }));

    expect(info.get("compactionStatus")).toBe("completed");
    expect(info.get("compaction")).toBe(compaction);
  });

  test("after a compact the live turn keeps streaming into the same entry (REQ-C02)", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", USER_ONE, "Question"));
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, "partial answer"));
    const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
    const liveTurn = info.get("activeTurnId");
    const liveEntry = info.get("activeAssistantEntryId");

    docs.accept(agentEvent("s1", "compact_completed", {
      trigger: "auto", strategy: "full", affected_count: 2, estimated_tokens_saved: 10,
      messages: [{ role: "user", id: USER_TWO, content: "compacted transcript" }],
    }));
    // Compact 之后的流式增量仍落在同一个 turn / 同一条 assistant 条目。
    docs.accept(textChunk("s1", "agent_message_chunk", ASSISTANT_ONE, " continued"));

    expect(entries(docs).map((entry) => entry.get("entryId"))).toEqual([`turn:${USER_ONE}:user`, `turn:${USER_ONE}:assistant`]);
    expect(textOf(entries(docs)[1]!, "text")).toBe("partial answer continued");
    expect(info.get("activeTurnId")).toBe(liveTurn);
    expect(info.get("activeAssistantEntryId")).toBe(liveEntry);
  });

  test("unknown and malformed notifications leave both documents unchanged", () => {
    const docs = new ChatDocument();
    docs.accept(textChunk("s1", "user_message_chunk", "user-1", "Retain me"));
    const chatBefore = docs.chat.getMap("root").toJSON();
    const sessionBefore = docs.session.getMap("root").toJSON();

    docs.accept(update("s1", "future_update", { arbitrary: "value" }));
    docs.accept({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "s1", update: null } });
    docs.accept({ jsonrpc: "2.0", method: "peri/agent_event", params: { sessionId: "s1", event: "{" } });
    docs.accept(agentEvent("s1", "compact_completed", { messages: "[]" }));
    docs.accept(agentEvent("s1", "rewind_completed", { messages: "[]" }));
    docs.accept(agentEvent("s1", "rewind_completed", {
      messages: [{ role: "user", id: "would-replace", content: "bad" }, { role: "assistant" }],
    }));

    expect(docs.chat.getMap("root").toJSON()).toEqual(chatBefore);
    expect(docs.session.getMap("root").toJSON()).toEqual(sessionBefore);
  });
});

class ReplayTransport implements Transport {
  private readonly listeners = new Set<(notification: JsonRpcNotification) => void>();
  readonly calls: Array<{ method: string; params?: unknown }> = [];
  failLoad = false;

  async request<T>(method: string, params?: unknown): Promise<T> {
    this.calls.push({ method, params });
    if (method === "initialize") return { protocolVersion: 2, capabilities: { _meta: { "peri.extensions": true, "peri.eventSchema": 2 } } } as T;
    if (method === "session/new") return { sessionId: "s1" } as T;
    if (method === "session/input/enqueue") {
      const inputId = (params as { inputId: string }).inputId;
      this.emit(agentEvent("s1", "user_input_delivered", { input_id: inputId, generation: "generation-1" }));
      return { results: [{ inputId, state: "delivered" }] } as T;
    }
    if (method === "session/resume") {
      // ACP sends replay notifications before its session/resume response.
      const periLoadGeneration = (params as { loadGeneration: string }).loadGeneration;
      this.emit(update("s1", "user_message_chunk", {
        messageId: "user-1", content: { type: "text", text: "Saved prompt" },
        _meta: { periReplay: true, periLoadGeneration, periEntryId: "s1:user-1" },
      }));
      this.emit(update("s1", "agent_message_chunk", {
        messageId: "assistant-1", content: { type: "text", text: "Saved answer" },
        _meta: { periReplay: true, periLoadGeneration, periEntryId: "s1:assistant-1" },
      }));
      if (this.failLoad) throw new Error("session/resume failed");
      return {} as T;
    }
    if (method === "session/input/snapshot") return { generation: "generation-1" } as T;
    if (method === "session/close") return {} as T;
    throw new Error(`Unexpected ACP request: ${method}`);
  }

  async sendRequest<T>(method: string, params?: unknown): Promise<{ response: Promise<T> }> {
    return { response: this.request<T>(method, params) };
  }
  async notify(): Promise<void> {}
  subscribe(listener: (notification: JsonRpcNotification) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }
  emit(notification: JsonRpcNotification): void {
    for (const listener of this.listeners) listener(notification);
  }
  async *events(): AsyncIterable<JsonRpcNotification> {}
  setRequestHandler(): void {}
  async close(): Promise<void> {}
}

function replayInstance(transport: ReplayTransport) {
  const instance = new PeriInstance({
    resolveSessionPath: async () => "/tmp/workspace",
    acquireHost: async () => ({ transport, close: async () => ({ confirmed: true }) }),
  });
  const docs = new ChatDocument();
  instance.attach((fact) => docs.applyFact(fact));
  return { instance, docs };
}

test("Session projects resume replay and later live ACP events without a stream consumer", async () => {
  const transport = new ReplayTransport();
  const { instance, docs } = replayInstance(transport);
  await instance.bindExisting("s1");

  expect(entries(docs).map((entry) => entry.get("role"))).toEqual(["user", "assistant"]);
  expect(textOf(entries(docs)[0]!, "text")).toBe("Saved prompt");
  expect(textOf(entries(docs)[1]!, "text")).toBe("Saved answer");
  expect(entries(docs)[1]!.get("status")).toBe("completed");
  const info = docs.session.getMap<unknown>("root").get("session") as Y.Map<unknown>;
  expect(info.get("activeTurnId")).toBeFalsy();

  transport.emit(textChunk("s1", "user_message_chunk", "user-2", "Follow up"));
  transport.emit(textChunk("s1", "agent_message_chunk", "assistant-2", "New answer"));
  transport.emit(textChunk("unrelated", "agent_message_chunk", "other", "ignore"));
  expect(textOf(entries(docs)[1]!, "text")).toBe("Saved answer");
  expect(textOf(entries(docs)[3]!, "text")).toBe("New answer");
  expect(entries(docs)).toHaveLength(4);

  const initialize = transport.calls.find((call) => call.method === "initialize")?.params as {
    capabilities?: { _meta?: Record<string, unknown> };
  };
  expect(initialize.capabilities?._meta?.["peri.replay"]).toBe(true);
  await instance.close();
  expect(textOf(entries(docs)[3]!, "text")).toBe("New answer");
  expect(entries(docs)[3]!.get("status")).toBe("cancelled");
  expect(info.get("activeTurnStatus")).toBe("cancelled");
});

test("failed session/resume discards replay from the rejected attempt", async () => {
  const transport = new ReplayTransport();
  transport.failLoad = true;
  const { instance, docs } = replayInstance(transport);
  await expect(instance.bindExisting("s1")).rejects.toThrow("session/resume failed");
  expect(entries(docs)).toHaveLength(0);
  await instance.close();
});

test("real mailbox delivery creates the user entry before assistant output", async () => {
  const transport = new ReplayTransport();
  const { instance, docs } = replayInstance(transport);
  await instance.bindNew({ path: "/tmp/workspace" });
  await instance.send("input-1", "Implement the feature");
  transport.emit(textChunk("s1", "agent_message_chunk", "assistant-1", "Done"));
  expect(entries(docs).map((entry) => entry.get("role"))).toEqual(["user", "assistant"]);
  expect(textOf(entries(docs)[0]!, "text")).toBe("Implement the feature");
  expect(textOf(entries(docs)[1]!, "text")).toBe("Done");
  await instance.close();
});
