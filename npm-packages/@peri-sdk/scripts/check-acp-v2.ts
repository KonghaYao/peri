// Run with bun scripts/check-acp-v2.ts /path/to/peri. Only the model endpoint is stubbed.
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { Database } from "bun:sqlite";
import { PeriInstance } from "../src/agent/peri-instance";
import type { ChatFact } from "../src/contracts/chat";
import { object, turnCompletion, turnStart } from "../src/state/protocol";
import { JsonRpcTransport } from "../src/transport/json-rpc-transport";
import { ChatDocument } from "../src/view/chat-document";

if (!process.argv[2]) throw new Error("Usage: bun scripts/check-acp-v2.ts /path/to/peri");
const binary = realpathSync(process.argv[2]);
const root = realpathSync(mkdtempSync(join(tmpdir(), "peri-sdk-acp-")));
const database = join(root, "sessions.sqlite");
const settings = join(root, "settings.json");
const home = join(root, "home");
const children = new Set<ChildProcess>();
const cancellationPrompt = "Cancel this SDK turn";
const waitingForModel = Promise.withResolvers<void>();

function client() {
    const observed: {
        start?: ReturnType<typeof turnStart>;
        completed?: ReturnType<typeof turnCompletion>;
        cancelled?: unknown;
    } = {};
    const instance = new PeriInstance({
        resolveSessionPath: async () => root,
        acquireHost: async () => {
            const child = spawn(binary, [
                "--config-file", settings, "--db-path", database, "acp", "--cwd", root,
            ], { cwd: root, env: { ...process.env, HOME: home } });
            children.add(child);
            const ended = new Promise<number | null>((resolve, reject) => {
                child.once("exit", (code) => { children.delete(child); resolve(code); });
                child.once("error", reject);
            });
            child.stderr.pipe(process.stderr, { end: false });
            const transport = new JsonRpcTransport(async (frame) => {
                const request = JSON.parse(frame);
                if (request.method === "session/cancel") observed.cancelled = request.params._meta;
                child.stdin.write(frame + "\n");
            }, async () => {
                child.stdin.end();
                assert.equal(await ended, 0, "Peri exited abnormally");
            });
            createInterface({ input: child.stdout }).on("line", (line) => transport.acceptFrame(line));
            return { transport, close: async () => { await transport.close(); return { confirmed: true }; } };
        },
    });
    const document = new ChatDocument();
    let seed: unknown;
    const done = Promise.withResolvers<Extract<ChatFact, { kind: "turn-complete" }>>();
    instance.attach((fact) => {
        if (fact.kind === "seed-config") seed = fact.response;
        if (fact.kind === "notice" && fact.notification.method === "session/update") {
            const params = object(fact.notification.params);
            observed.start = turnStart(params) ?? observed.start;
            observed.completed = turnCompletion(params) ?? observed.completed;
        }
        if (fact.kind === "turn-complete") done.resolve(fact);
        document.applyFact(fact);
    });
    return {
        instance,
        seed: () => seed as { snapshotToken?: string; _meta?: { periLoadGeneration?: string } },
        transcript: () => JSON.stringify(document.chat.toJSON()),
        async send(text: string) {
            const id = crypto.randomUUID();
            await instance.send(id, text);
            await instance.waitForDelivery(id);
            assert.equal((await done.promise).status, "completed");
            assert.ok(observed.start);
            assert.equal(observed.completed?.requestId, observed.start.requestId);
            assert.ok(this.transcript().includes(text), "Missing user entry");
            assert.ok(this.transcript().includes("SDK response"), "Missing assistant entry");
        },
        async cancelActiveTurn() {
            const id = crypto.randomUUID();
            await instance.send(id, cancellationPrompt);
            await instance.waitForDelivery(id);
            await waitingForModel.promise;
            assert.equal(await instance.cancel(), "requested");
            assert.equal((await done.promise).status, "cancelled");
            assert.ok(observed.start);
            assert.equal(observed.completed?.requestId, observed.start.requestId);
            assert.deepEqual(observed.cancelled, {
                "peri.requestId": observed.start.requestId, "peri.generation": observed.start.generation,
            });
        },
    };
}

// The two real turns have been committed and both hosts have exited. Mark the
// first turn as archived in this temporary database to exercise the earlier page.
function archiveFirstTurn(sessionId: string) {
    const db = new Database(database, { readonly: false, create: false });
    try {
        const second = db.query<{ rowid: number }, [string]>(
            "SELECT rowid FROM messages WHERE thread_id = ? AND role = 'user' ORDER BY rowid LIMIT 1 OFFSET 1",
        ).get(sessionId);
        assert.ok(second, "Missing second user row");
        db.query("UPDATE messages SET excluded = 1 WHERE thread_id = ? AND rowid < ?").run(sessionId, second.rowid);
    } finally {
        db.close();
    }
}

async function verify() {
    const created = client();
    const { sessionId } = await created.instance.bindNew({ path: root });
    await created.instance.setConfigOption("mode", "default");
    await created.send("SDK input");
    await created.instance.close();

    const resumed = client();
    await resumed.instance.bindExisting(sessionId);
    assert.ok(resumed.seed().snapshotToken && resumed.seed()._meta?.periLoadGeneration);
    assert.ok(resumed.transcript().includes("SDK input") && resumed.transcript().includes("SDK response"));
    await resumed.send("Second input");
    await resumed.instance.close();
    console.log("PASS ACP v2 SDK creation, configuration, delivery, close, replay and follow-up");

    archiveFirstTurn(sessionId);
    const paged = client();
    await paged.instance.bindExisting(sessionId);
    assert.ok(!paged.transcript().includes("SDK input"));
    const page = await paged.instance.loadEarlierHistory(10);
    assert.ok(page.applied >= 2);
    assert.ok(paged.transcript().includes("SDK input") && paged.transcript().includes("Second input"));
    await paged.cancelActiveTurn();
    await paged.instance.close();
    console.log("PASS ACP v2 SDK history pagination and cancellation of an active turn");
}

const model = Bun.serve({
    port: 0, hostname: "127.0.0.1",
    async fetch(request) {
        if (!request.url.endsWith("/v1/chat/completions")) return new Response(null, { status: 404 });
        const headers = { "Content-Type": "text/event-stream" };
        if ((await request.text()).includes(cancellationPrompt)) {
            waitingForModel.resolve();
            return new Response(new ReadableStream(), { headers });
        }
        const data = JSON.stringify({
            id: "stub", choices: [{ index: 0, delta: { content: "SDK response" }, finish_reason: "stop" }],
        });
        return new Response("data: " + data + "\n\ndata: [DONE]\n\n", { headers });
    },
});
let deadline: ReturnType<typeof setTimeout> | undefined;
try {
    mkdirSync(home);
    writeFileSync(settings, JSON.stringify({ config: {
        active_alias: "sonnet",
        providers: [{ id: "stub", type: "openai", apiKey: "not-a-secret", baseUrl: "http://127.0.0.1:" + model.port + "/v1" }],
        profiles: { sonnet: { provider: "stub", model: "stub-model" } },
    } }));
    await Promise.race([verify(), new Promise<never>((_, reject) => {
        deadline = setTimeout(() => reject(new Error("SDK probe timed out")), 60_000);
    })]);
} finally {
    clearTimeout(deadline);
    for (const child of children) child.kill();
    await model.stop(true);
    rmSync(root, { force: true, recursive: true });
}
