// 读取会话、判定“活执行 / 未知”，再用新键恢复一个丢失宿主的会话。
//
// 用法：
//   PERI_SWARM_API_KEY=... bun run recover <logicalId> [--text "继续"]
//     [--old-key <原幂等键>] [--observe-seconds 3] [--wait-seconds 600]
//
// 事实依据（详见 docs/reference/swarm-agent-integration.md §7）：
// - `sessions.retrieve` 的 `turn.requestId/startedAt` 是唯一的活执行信号；
//   `sessions.list` 不返回 turn。
// - `in_progress` 且 turn 为空时无法区分已死、恢复中或终态写失败，只能按“未知”处理。
// - 同键重试只返回旧回执（existing），不会恢复会话；恢复必须用新键。
// - 旧 turn 被置 failed 不代表没有答案：先读 items，已落库的 assistant 行会保留。
import {
  createClient,
  isOpenTurn,
  listTurns,
  readAllItems,
  readSession,
  sleep,
  submitMessage,
  turnError,
  type PeriSession,
  type TurnView,
} from "./peri.ts";

function usage(): never {
  console.error(
    [
      "usage: bun run recover <logicalId> [--text <text>] [--old-key <key>]",
      "       [--observe-seconds <n>] [--wait-seconds <n>]",
    ].join("\n"),
  );
  process.exit(2);
}

function flag(args: string[], name: string): string | undefined {
  const index = args.indexOf(name);
  if (index === -1) return undefined;
  const value = args[index + 1];
  if (value === undefined) usage();
  return value;
}

function numberFlag(args: string[], name: string, fallback: number): number {
  const raw = flag(args, name);
  if (raw === undefined) return fallback;
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) usage();
  return value;
}

function summarize(session: PeriSession, turns: TurnView[]): void {
  console.log(
    JSON.stringify(
      {
        id: session.id,
        status: session.status,
        state: session.state ?? null,
        rootSessionId: session.rootSessionId ?? null,
        lastItemSeq: session.lastItemSeq ?? null,
        turn: session.turn ?? null,
        openTurns: turns.filter(isOpenTurn).map((turn) => turn.id),
        turns: turns.map((turn) => ({
          id: turn.id,
          status: turn.status,
          error: turnError(turn),
          usage: turn.usage ?? null,
        })),
      },
      null,
      2,
    ),
  );
}

async function waitForTurn(
  client: ReturnType<typeof createClient>,
  sessionId: string,
  turnId: string,
  timeoutMs: number,
): Promise<TurnView> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const turns = await listTurns(client, sessionId);
    const turn = turns.find((candidate) => candidate.id === turnId);
    if (turn !== undefined && !isOpenTurn(turn)) return turn;
    await sleep(1_000);
  }
  throw new Error(`turn ${turnId} did not reach a terminal state`);
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const sessionId = args[0];
  if (sessionId === undefined || sessionId.startsWith("--")) usage();

  const text = flag(args, "--text") ?? "继续";
  const oldKey = flag(args, "--old-key");
  const observeMs = numberFlag(args, "--observe-seconds", 3) * 1_000;
  const waitMs = numberFlag(args, "--wait-seconds", 600) * 1_000;

  const client = createClient();
  const beforeItems = await readAllItems(client, sessionId);
  const beforeSession = await readSession(client, sessionId);
  const beforeTurns = await listTurns(client, sessionId);
  const beforeOpen = beforeTurns.filter(isOpenTurn);

  console.log("── 读取侧状态 ──");
  summarize(beforeSession, beforeTurns);
  console.log(
    JSON.stringify(
      {
        items: beforeItems.map((item) => ({
          seq: item.seq,
          id: item.id,
          kind: item.kind,
          inputId: item.payload.inputId ?? null,
          role: item.payload.role ?? null,
          complete: item.payload.complete ?? null,
        })),
      },
      null,
      2,
    ),
  );

  // 本进程正在执行：等待，绝不能因为沉默就重投。
  if (beforeSession.status === "in_progress" && beforeSession.turn?.requestId) {
    console.log(
      `\n本进程正在执行 turn（requestId=${beforeSession.turn.requestId}）；只等待，不重投。`,
    );
    return;
  }

  if (beforeSession.status !== "in_progress" && beforeOpen.length === 0) {
    console.log("\n没有 in_progress 或 open turn，无需恢复。");
    return;
  }

  // `in_progress` 但没有活 turn：先给一个观察窗口，避免把慢请求误判为死亡。
  if (beforeSession.status === "in_progress") {
    console.log(`\n无活 turn，观察 ${observeMs / 1_000}s…`);
    await sleep(observeMs);
    const again = await readSession(client, sessionId);
    summarize(again, await listTurns(client, sessionId));
    if (again.turn?.requestId) {
      console.log("观察窗口内出现 requestId，按活执行等待；本轮不恢复。");
      return;
    }
  }

  // 演示同键重试：只返回旧回执，不恢复、不执行。
  if (oldKey !== undefined) {
    console.log(`\n同键重试（${oldKey}）：只应返回旧回执。`);
    const replay = await submitMessage(client, sessionId, oldKey, text);
    console.log(JSON.stringify(replay, null, 2));
    const afterReplay = await listTurns(client, sessionId);
    console.log(
      JSON.stringify(
        {
          openTurnsUnchanged: afterReplay
            .filter(isOpenTurn)
            .map((turn) => turn.id),
          note: "同键重试不会结算旧 turn；要恢复必须换新键。",
        },
        null,
        2,
      ),
    );
  }

  // 恢复：必须使用新的 Idempotency-Key。
  const newKey = `recover-${sessionId}-${Date.now()}`;
  console.log(`\n新键恢复（${newKey}），提交新输入…`);
  const receipt = await submitMessage(client, sessionId, newKey, text);
  console.log(JSON.stringify(receipt, null, 2));
  if (receipt.status !== 202) {
    throw new Error(`recovery input was not accepted: HTTP ${receipt.status}`);
  }

  const inputId = receipt.body.inputId;
  if (typeof inputId !== "string") {
    throw new Error("receipt did not carry inputId");
  }
  const expectedTurnId = `turn_input_${inputId}`;

  // 终态复核只信 turns，不信 SSE 终态帧（它可能落在缺口里）。
  const recovered = await waitForTurn(
    client,
    sessionId,
    expectedTurnId,
    waitMs,
  );
  const afterSession = await readSession(client, sessionId);
  const afterTurns = await listTurns(client, sessionId);
  const afterItems = await readAllItems(client, sessionId);
  const oldTurnIds = new Set(beforeOpen.map((turn) => turn.id));

  console.log("\n── 恢复结果 ──");
  console.log(
    JSON.stringify(
      {
        session: {
          status: afterSession.status,
          state: afterSession.state ?? null,
          turn: afterSession.turn ?? null,
        },
        recoveredTurn: {
          id: recovered.id,
          status: recovered.status,
          error: turnError(recovered),
        },
        oldTurns: afterTurns
          .filter((turn) => oldTurnIds.has(turn.id))
          .map((turn) => ({
            id: turn.id,
            status: turn.status,
            error: turnError(turn),
          })),
        itemsBefore: beforeItems.length,
        itemsAfter: afterItems.length,
        note: "旧 turn failed 不代表没有答案：已落库的 assistant item 会保留，未 flush 的流式文本会丢失。不要按正文去重。",
      },
      null,
      2,
    ),
  );
}

main().catch((error: unknown) => {
  console.error(error);
  process.exit(1);
});
