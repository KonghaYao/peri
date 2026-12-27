import { TOOL_PAYLOAD_PREVIEW_CHARS } from "./tool-payloads";

export type RecordValue = Record<string, unknown>;
type SnapshotToolRef = { id: string; bytes: number; preview: string };
type SnapshotBlock = { type: "text" | "reasoning"; text: string }
    | {
        type: "tool";
        id: string;
        name: string;
        arguments?: unknown;
        argumentsRef?: SnapshotToolRef;
        /** 参数超出会话载荷预算，未写内联值；由投影映射为公开 tool error。 */
        argumentsError?: "payload_too_large";
    };
type SnapshotMessage = {
    id: string;
    role: "user" | "assistant" | "tool";
    blocks: SnapshotBlock[];
    toolCallId?: string;
    isError?: boolean;
    resultText?: string;
};

export const object = (value: unknown): RecordValue | null =>
    value !== null && typeof value === "object" && !Array.isArray(value) ? value as RecordValue : null;
export const string = (value: unknown): string | null =>
    typeof value === "string" && value.length > 0 ? value : null;
export const finite = (value: unknown): number | null =>
    typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;

/** Child runs and history never advance the foreground lifecycle. */
function liveState(params: RecordValue | null, state: "running" | "idle") {
    const update = object(params?.update);
    if (update?.sessionUpdate !== "state_update" || update.state !== state) return null;
    const meta = object(params?._meta);
    for (const source of [meta, object(update._meta)]) {
        if (source?.periReplay === true || string(object(source?.peri)?.sourceAgentId)) return null;
    }
    return { update, meta };
}

/** A plain running notification also occurs on return from an interaction. */
export function turnStart(params: RecordValue | null) {
    const meta = liveState(params, "running")?.meta;
    const kind = meta?.["peri.runKind"];
    if (kind !== "queued" && kind !== "execution" && kind !== "continuation") return null;
    const requestId = string(meta?.["peri.requestId"]);
    const generation = string(meta?.["peri.generation"]);
    return requestId && generation ? { kind, requestId, generation } as const : null;
}

/** The initial idle snapshot has no stop reason and cannot end a turn. */
export function turnCompletion(params: RecordValue | null) {
    const live = liveState(params, "idle");
    const stopReason = string(live?.update.stopReason);
    return stopReason ? { stopReason, requestId: string(live?.meta?.["peri.requestId"]) } : null;
}

export function turnExitStatus(stopReason: string): "completed" | "cancelled" | "error" {
    if (stopReason === "cancelled") return "cancelled";
    return stopReason === "max_tokens" || stopReason === "max_turn_requests" || stopReason === "error"
        ? "error" : "completed";
}

/** Keep only displayable text from standard ACP ToolCallContent wrappers. */
export function toolContentText(raw: unknown): string | null {
    if (!Array.isArray(raw)) return null;
    const parts: string[] = [];
    for (const item of raw) {
        const wrapper = object(item);
        if (!wrapper) continue;
        const block = wrapper.type === "content" ? object(wrapper.content) : wrapper;
        if (block?.type === "text" && typeof block.text === "string") parts.push(block.text);
    }
    return parts.length ? parts.join("\n") : null;
}

/** Normalized external payload reference supplied by the runtime. */
export function snapshotToolRef(raw: unknown): SnapshotToolRef | null {
    const ref = object(raw);
    const id = string(ref?.id);
    return ref && id && typeof ref.bytes === "number" && Number.isSafeInteger(ref.bytes) && ref.bytes >= 0
        && typeof ref.preview === "string"
        ? { id, bytes: ref.bytes, preview: ref.preview.slice(0, TOOL_PAYLOAD_PREVIEW_CHARS) } : null;
}

/** Only the frozen budget-error marker is admitted; other runtime text stays out of the document. */
function snapshotArgumentsError(raw: unknown): "payload_too_large" | undefined {
    return raw === "payload_too_large" ? raw : undefined;
}

/** BaseMessage content is a string or a list of standard content blocks. */
function snapshotContentText(raw: unknown): string {
    if (typeof raw === "string") return raw;
    if (!Array.isArray(raw)) return "";
    return raw.flatMap((item) => {
        const block = object(item);
        return block?.type === "text" && typeof block.text === "string" ? [block.text] : [];
    }).join("");
}

const SNAPSHOT_EVENTS = new Set(["state_snapshot", "step_committed", "compact_completed", "rewind_completed"]);

type WireMessage = RecordValue & { id: string; role: SnapshotMessage["role"] | "system" };

/** Reject incomplete snapshots before they can invalidate history or consume payload budgets. */
function isWireMessage(item: unknown): item is WireMessage {
    const message = object(item);
    if (!message || !string(message.id)) return false;
    const { role, content } = message;
    return (role === "user" || role === "assistant" || role === "system" || role === "tool")
        && (typeof content === "string" || Array.isArray(content));
}

/** Admit only public message fields; raw provider blocks and tool payloads stay out of Y.Doc. */
export function decodeSnapshotMessages(raw: unknown): SnapshotMessage[] | null {
    if (!Array.isArray(raw)) return null;
    const messages: SnapshotMessage[] = [];
    for (const message of raw) {
        if (!isWireMessage(message)) return null;
        const { id, role } = message;
        if (role === "system") continue;
        const blocks: SnapshotBlock[] = [];
        if (typeof message.content === "string") {
            if (message.content) blocks.push({ type: "text", text: message.content });
        } else if (Array.isArray(message.content)) {
            for (const rawBlock of message.content) {
                const block = object(rawBlock);
                if (!block) continue;
                if ((block.type === "text" || block.type === "reasoning") && typeof block.text === "string") {
                    if (block.type === "reasoning" && block.visibility !== undefined && block.visibility !== "summary") continue;
                    blocks.push({ type: block.type, text: block.text });
                } else if (block.type === "tool_use") {
                    const callId = string(block.id);
                    const ref = snapshotToolRef(block.argumentsRef);
                    const argsError = snapshotArgumentsError(block.argumentsError);
                    if (callId) blocks.push({ type: "tool", id: callId, name: string(block.name) ?? "Tool",
                        ...(block.input !== undefined ? { arguments: block.input } : {}),
                        ...(ref ? { argumentsRef: ref } : {}),
                        ...(argsError ? { argumentsError: argsError } : {}) });
                }
            }
        }
        if (role === "assistant" && Array.isArray(message.tool_calls)) {
            const toolIds = new Set(blocks.flatMap((block) => block.type === "tool" ? [block.id] : []));
            for (const rawCall of message.tool_calls) {
                const call = object(rawCall);
                const callId = string(call?.id);
                if (callId && !toolIds.has(callId)) {
                    toolIds.add(callId);
                    const ref = snapshotToolRef(call?.argumentsRef);
                    const argsError = snapshotArgumentsError(call?.argumentsError);
                    blocks.push({ type: "tool", id: callId, name: string(call?.name) ?? "Tool",
                        ...(call?.arguments !== undefined ? { arguments: call.arguments } : {}),
                        ...(ref ? { argumentsRef: ref } : {}),
                        ...(argsError ? { argumentsError: argsError } : {}) });
                }
            }
        }
        messages.push({ id, role, blocks,
            ...(role === "tool" ? { toolCallId: string(message.tool_call_id) ?? undefined,
                isError: message.is_error === true, resultText: snapshotContentText(message.content) } : {}),
        });
    }
    return messages;
}

// Schema 2 的类型集合与宿主 AcpEvent 线缆变体对应。
const AGENT_EVENTS = new Set([
    ...SNAPSHOT_EVENTS,
    "user_input_queue_changed", "user_input_delivered", "state_snapshot_meta", "goal_snapshot",
    "attempt_suspended", "subagent_started", "subagent_stopped", "compact_started",
    "background_task_completed", "bg_tool_step", "agent_execution_failed", "context_warning",
    "system_notification", "oauth_needed", "oauth_completed", "oauth_failed", "oauth_restored",
    "llm_retrying", "workflow_progress", "command_feedback",
]);

export function decodeAgentEvent(raw: unknown): { type: string; value: RecordValue | null } | null {
    const event = object(raw);
    const type = string(event?.type);
    const value = object(event?.value);
    // Unit variants such as compact_started carry only a type.
    if (!type || !AGENT_EVENTS.has(type) || (event?.value !== undefined && !value)) return null;
    if (type === "attempt_suspended" && (!string(value?.attempt_id) || !string(value?.agent_id))) return null;
    if (type === "step_committed" && (typeof value?.steps !== "number" || !Number.isSafeInteger(value.steps) || value.steps < 0)) return null;
    if (SNAPSHOT_EVENTS.has(type)) {
        if (!Array.isArray(value?.messages) || !value.messages.every(isWireMessage)) return null;
    }
    return { type, value };
}
