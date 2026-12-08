import { expect, test } from "bun:test";
import type { ChatFact, ChatFactEnvelope, ChatFactObserver } from "../src/contracts/chat";
import { ChatViewReplayOverflowError } from "../src/chat/errors";
import { ChatFactHub } from "../src/chat/fact-hub";

test("attached views receive the complete oversized binding followed by live events", () => {
    const hub = new ChatFactHub("chat");
    const revisions: number[] = [];
    const received: ChatFactEnvelope[] = [];
    const observer: ChatFactObserver = {
        onBinding(target, initial) {
            revisions.push(target.bindingRevision);
            received.push(...initial);
        },
        onFact(envelope) { received.push(envelope); },
        onClosed() {},
    };
    hub.subscribe(observer);
    hub.bind({ chatId: "chat", sessionId: "first", bindingRevision: 1 }, []);
    const history: ChatFact = {
        kind: "history-batch",
        notifications: [{
            jsonrpc: "2.0", method: "session/update", params: { content: "x".repeat(4 * 1024 * 1024) },
        }],
    };
    const initial: ChatFact = { kind: "seed-config", response: {} };
    const live: ChatFact = { kind: "run-state", running: true, executionBlocked: false };
    hub.bind({ chatId: "chat", sessionId: "second", bindingRevision: 2 }, [history, initial]);
    expect(() => hub.subscribe({ ...observer })).toThrow(ChatViewReplayOverflowError);
    expect(() => hub.subscribe(observer)).toThrow(ChatViewReplayOverflowError);
    hub.push(live);

    expect(revisions).toEqual([1, 2]);
    expect(received.map(e => [e.bindingRevision, e.sequence, e.fact.kind])).toEqual([
        [2, 1, "history-batch"], [2, 2, "seed-config"], [2, 3, "run-state"],
    ]);
    expect(received[0].fact).toBe(history);
});
