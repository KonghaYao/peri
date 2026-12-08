// 多会话增量观察：会话列表全量分页、每会话 turns/items、SSE 续读与游标落盘。
//
// 用法：
//   PERI_SWARM_API_KEY=... bun run observe [--sessions 6] [--seconds 20]
//     [--state ./swarm-observe-state.json]
//
// 事实依据（详见 docs/reference/swarm-agent-integration.md §6.5、§4.2）：
// - `sessions.list` 的 `after` 是上一页末项的 logicalId（排他），排序键不是时间；
//   `usage` 恒 null；用 `has_more` 判停。
// - `events` 的 `afterSeq` / `Last-Event-ID` 任一出现即回放；全缺为 Tail。
// - 只有持久 item 的 `seq` 推进游标；心跳的 `lastItemSeq` 不是本流位置。
// - `gap` 后流结束，用最后处理的持久 item seq 重连；终态用 `turns.retrieve` 复核。
import { readFile, writeFile } from "node:fs/promises";
import {
  asRecord,
  createClient,
  isOpenTurn,
  listAllSessions,
  listTurns,
  readAllItems,
  readSession,
  sleep,
  type PeriSession,
  type RawItem,
  type TurnView,
} from "./peri.ts";

interface SessionCursor {
  lastSeq: number;
  updatedAt: string;
}

interface ObserveState {
  sessions: Record<string, SessionCursor>;
}

interface ObserveEvent {
  type?: unknown;
  seq?: unknown;
  itemId?: unknown;
  payload?: unknown;
  lastItemSeq?: unknown;
  fromSeq?: unknown;
  toSeq?: unknown;
  turn?: unknown;
  turn_id?: unknown;
}

function flag(args: string[], name: string): string | undefined {
  const index = args.indexOf(name);
  if (index === -1) return undefined;
  const value = args[index + 1];
  if (value === undefined) {
    throw new Error(`${name} needs a value`);
  }
  return value;
}

function numberFlag(args: string[], name: string, fallback: number): number {
  const raw = flag(args, name);
  if (raw === undefined) return fallback;
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) {
    throw new Error(`${name} must be a positive number`);
  }
  return value;
}

async function loadState(path: string): Promise<ObserveState> {
  try {
    const parsed: unknown = JSON.parse(await readFile(path, "utf8"));
    const sessions = asRecord(asRecord(parsed).sessions);
    const state: ObserveState = { sessions: {} };
    for (const [id, value] of Object.entries(sessions)) {
      const cursor = asRecord(value);
      if (typeof cursor.lastSeq === "number") {
        state.sessions[id] = {
          lastSeq: cursor.lastSeq,
          updatedAt:
            typeof cursor.updatedAt === "string" ? cursor.updatedAt : "",
        };
      }
    }
    return state;
  } catch (error) {
    const code = asRecord(error).code;
    if (code === "ENOENT") return { sessions: {} };
    throw error;
  }
}

let writeChain: Promise<void> = Promise.resolve();

function persist(
  path: string,
  state: ObserveState,
  logicalId: string,
  lastSeq: number,
): Promise<void> {
  state.sessions[logicalId] = {
    lastSeq,
    updatedAt: new Date().toISOString(),
  };
  // 串行化写入：并发 worker 各自更新自己的条目，整文件快照按顺序落盘。
  const snapshot = `${JSON.stringify(state, null, 2)}\n`;
  writeChain = writeChain.then(() => writeFile(path, snapshot, "utf8"));
  return writeChain;
}

function turnIdOf(event: ObserveEvent): string | null {
  const turn = asRecord(event.turn);
  if (typeof turn.id === "string") return turn.id;
  if (typeof event.turn_id === "string") return event.turn_id;
  return null;
}

function isGap(event: ObserveEvent): boolean {
  return typeof event.fromSeq === "number" || typeof event.toSeq === "number";
}

function isHeartbeat(event: ObserveEvent): boolean {
  return event.type === undefined && typeof event.lastItemSeq === "number";
}

function persistedItem(
  event: ObserveEvent,
): { seq: number; itemId: string } | null {
  return typeof event.seq === "number" && typeof event.itemId === "string"
    ? { seq: event.seq, itemId: event.itemId }
    : null;
}

function itemSummary(item: RawItem): Record<string, unknown> {
  return {
    seq: item.seq,
    id: item.id,
    kind: item.kind,
    role: item.payload.role ?? null,
    inputId: item.payload.inputId ?? null,
    complete: item.payload.complete ?? null,
  };
}

async function reviewTurns(
  client: ReturnType<typeof createClient>,
  sessionId: string,
  turns: TurnView[],
): Promise<void> {
  // `turns.list` 已带状态；逐条 `turns.retrieve` 只为核对终态，不依赖 SSE 终态帧。
  for (const listed of turns.slice(0, 20)) {
    try {
      const retrieved = await client.beta.agents.sessions.turns.retrieve(
        listed.id,
        { session_id: sessionId },
      );
      if (retrieved.status !== listed.status) {
        console.log(
          `[${sessionId}] WARN turn ${listed.id}: list=${listed.status} retrieve=${retrieved.status}`,
        );
      }
      if (isOpenTurn(listed)) {
        console.log(
          `[${sessionId}] open turn ${listed.id} (${retrieved.status})`,
        );
      }
    } catch (error) {
      console.log(`[${sessionId}] WARN turn ${listed.id} retrieve failed`, error);
    }
  }
}

async function observeSession(
  client: ReturnType<typeof createClient>,
  statePath: string,
  state: ObserveState,
  session: PeriSession,
  seconds: number,
): Promise<void> {
  const id = session.id;
  const before = await readSession(client, id);
  const turns = await listTurns(client, id);
  const items = await readAllItems(client, id);
  const maxSeq = items.reduce((max, item) => Math.max(max, item.seq), 0);

  console.log(
    `[${id}] status=${before.status} state=${before.state ?? null} ` +
      `turn=${before.turn?.requestId ?? null} items=${items.length} turns=${turns.length}`,
  );
  console.log(
    JSON.stringify(
      {
        session: id,
        openTurns: turns.filter(isOpenTurn).map((turn) => turn.id),
        lastItems: items.slice(-5).map(itemSummary),
      },
      null,
      2,
    ),
  );
  await reviewTurns(client, id, turns);

  let cursor = Math.max(state.sessions[id]?.lastSeq ?? 0, maxSeq);
  const seen = new Set<string>();
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), seconds * 1_000);
  let reconnects = 0;

  try {
    while (!controller.signal.aborted) {
      // `events.stream` 必须三个实参；两实参时 query 会被当成 RequestOptions。
      // `afterSeq` 是 Peri 扩展，官方类型没有它。
      const query = { afterSeq: cursor } as unknown as {
        include_obfuscation?: boolean;
      };
      const stream = await client.beta.agents.sessions.events.stream(
        id,
        query,
        { signal: controller.signal },
      );

      for await (const raw of stream) {
        const event = asRecord(raw) as ObserveEvent;
        if (isGap(event)) {
          console.log(
            `[${id}] gap ${String(event.fromSeq)}→${String(event.toSeq)}；用 lastSeq=${cursor} 重连`,
          );
          break;
        }
        if (isHeartbeat(event)) {
          // 心跳只证明 SSE 连接活着；不要用它判断思考/流式进度。
          continue;
        }
        const item = persistedItem(event);
        if (item !== null) {
          const key = `${item.itemId}:${item.seq}`;
          if (seen.has(key) || item.seq <= cursor) continue;
          seen.add(key);
          cursor = Math.max(cursor, item.seq);
          console.log(
            `[${id}] item seq=${item.seq} id=${item.itemId} ` +
              `role=${String(asRecord(event.payload).role ?? "")}`,
          );
          await persist(statePath, state, id, cursor);
          continue;
        }
        const turnId = turnIdOf(event);
        if (turnId !== null && typeof event.type === "string") {
          console.log(`[${id}] ${event.type} turn=${turnId}`);
          if (
            event.type === "turn.completed" ||
            event.type === "turn.failed" ||
            event.type === "agent.session.idle" ||
            event.type === "agent.session.failed"
          ) {
            // 终态复核以 turns.retrieve 为准。
            const verified = await client.beta.agents.sessions.turns.retrieve(
              turnId,
              { session_id: id },
            );
            console.log(
              `[${id}] verified turn ${turnId} status=${verified.status}`,
            );
          }
        }
      }
      if (controller.signal.aborted) break;
      reconnects += 1;
      if (reconnects > 20) {
        console.log(`[${id}] too many reconnects; stop`);
        break;
      }
      await sleep(500);
    }
  } catch (error) {
    if (!controller.signal.aborted) {
      console.log(`[${id}] stream error`, error);
    }
  } finally {
    clearTimeout(timer);
  }

  await persist(statePath, state, id, cursor);
  const after = await listTurns(client, id);
  await reviewTurns(client, id, after);
  console.log(`[${id}] done; cursor=${cursor}`);
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);
  const desired = Math.max(1, Math.floor(numberFlag(args, "--sessions", 6)));
  const seconds = numberFlag(args, "--seconds", 20);
  const statePath = flag(args, "--state") ?? "swarm-observe-state.json";

  const client = createClient();
  const state = await loadState(statePath);
  const sessions = await listAllSessions(client);
  console.log(`sessions.list: ${sessions.length} 个会话（全量分页）`);

  if (sessions.length < 6) {
    console.log(
      "提示：当前少于 6 个会话；示例仍会并发观察全部会话。",
    );
  }
  const selected = [...sessions]
    .sort((left, right) => (left.id < right.id ? -1 : 1))
    .slice(0, desired);
  console.log(
    `并发观察 ${selected.length} 个会话；每个会话 ${seconds}s，游标写入 ${statePath}`,
  );

  await Promise.all(
    selected.map((session) =>
      observeSession(client, statePath, state, session, seconds),
    ),
  );
  console.log("done");
}

main().catch((error: unknown) => {
  console.error(error);
  process.exit(1);
});
