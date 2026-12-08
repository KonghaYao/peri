// Peri Swarm Mini 的共享类型与读取辅助。
//
// 官方 openai@7.60.0 的 AgentSession 不包含 Peri 扩展字段，运行时却存在；
// 这里只做类型扩展，不改变 wire 形状。
import OpenAI from "openai";
import type { AgentSession } from "openai/resources/beta/agents/agents";

/** `sessions.retrieve` 的 Peri 扩展字段。 */
export type PeriSession = AgentSession & {
  state?: string;
  rootSessionId?: string;
  lastItemSeq?: number;
  turn?: { requestId: string | null; startedAt: string | null };
};

/** `turns.list` / `turns.retrieve` 中本示例用到的字段。 */
export interface TurnView {
  id: string;
  status: string;
  error?: unknown;
  usage?: unknown;
}

/** `items` 响应体里的原始行（网关扩展，SSE item 帧同形）。 */
export interface RawItem {
  id: string;
  seq: number;
  itemId: string;
  kind: string;
  payload: Record<string, unknown>;
}

export interface ItemsBody {
  items: RawItem[];
  data: unknown[];
  nextCursor: number | null;
  lastItemSeq: number;
  has_more: boolean;
}

export interface SessionPage {
  data: PeriSession[];
  hasMore: boolean;
  nextCursor: string | null;
}

export const OPEN_TURN_STATUSES = new Set(["queued", "in_progress", "waiting"]);

export function createClient(): OpenAI {
  const apiKey = process.env.PERI_SWARM_API_KEY;
  if (!apiKey) {
    throw new Error("PERI_SWARM_API_KEY is required");
  }
  return new OpenAI({
    apiKey,
    baseURL: process.env.PERI_SWARM_BASE_URL ?? "http://127.0.0.1:8080/v1",
  });
}

export function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null
    ? (value as Record<string, unknown>)
    : {};
}

/** SDK 把分页响应体放在 protected `body`；运行时仍是普通属性。 */
export function pageBody(page: unknown): Record<string, unknown> {
  return asRecord(asRecord(page).body);
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function isOpenTurn(turn: TurnView): boolean {
  return OPEN_TURN_STATUSES.has(turn.status);
}

export function turnError(turn: TurnView): unknown {
  return turn.error ?? null;
}

export async function readSession(
  client: OpenAI,
  sessionId: string,
): Promise<PeriSession> {
  return (await client.beta.agents.sessions.retrieve(sessionId)) as PeriSession;
}

export async function listTurns(
  client: OpenAI,
  sessionId: string,
  limit = 50,
): Promise<TurnView[]> {
  const page = await client.beta.agents.sessions.turns.list(sessionId, {
    limit,
    order: "desc",
  });
  return page.data as TurnView[];
}

/** 读取一页原始 item；`after` 接受十进制 seq 或 `itim_` id。 */
export async function readItemsPage(
  client: OpenAI,
  sessionId: string,
  after?: number | string,
): Promise<ItemsBody> {
  const page = await client.beta.agents.sessions.items.list(sessionId, {
    limit: 200,
    order: "asc",
    // 官方类型只接受字符串；网关同时接受十进制 seq 与 `itim_` id。
    ...(after === undefined ? {} : { after: String(after) }),
  });
  const body = pageBody(page);
  return {
    items: (body.items as RawItem[] | undefined) ?? [],
    data: (body.data as unknown[] | undefined) ?? [],
    nextCursor:
      typeof body.nextCursor === "number" ? body.nextCursor : null,
    lastItemSeq:
      typeof body.lastItemSeq === "number" ? body.lastItemSeq : 0,
    has_more: body.has_more === true,
  };
}

/** 全量原始行；只用于小规模观察，超过 `maxItems` 时停止。 */
export async function readAllItems(
  client: OpenAI,
  sessionId: string,
  maxItems = 2000,
): Promise<RawItem[]> {
  const items: RawItem[] = [];
  let after: number | undefined;
  while (items.length < maxItems) {
    const body = await readItemsPage(client, sessionId, after);
    items.push(...body.items);
    if (!body.has_more || body.nextCursor === null) break;
    after = body.nextCursor;
  }
  return items;
}

/** 一页会话；`after` 是上一页末项的 logicalId（排他）。 */
export async function listSessionsPage(
  client: OpenAI,
  after?: string,
): Promise<SessionPage> {
  const page = await client.beta.agents.sessions.list({
    limit: 100,
    order: "desc",
    ...(after === undefined ? {} : { after }),
  });
  const body = pageBody(page);
  const data = page.data as PeriSession[];
  const lastId = data.at(-1)?.id ?? null;
  return {
    data,
    hasMore: body.has_more === true,
    nextCursor:
      typeof body.nextCursor === "string" ? body.nextCursor : lastId,
  };
}

/** 以 `has_more` 判停，按 logicalId 游标翻完全部会话。 */
export async function listAllSessions(client: OpenAI): Promise<PeriSession[]> {
  const sessions: PeriSession[] = [];
  let after: string | undefined;
  for (;;) {
    const page = await listSessionsPage(client, after);
    sessions.push(...page.data);
    if (!page.hasMore) return sessions;
    // 空页但 has_more=true 不应出现；防御性退出，避免死循环。
    if (page.nextCursor === null || page.nextCursor === after) return sessions;
    after = page.nextCursor;
  }
}

export interface Receipt {
  status: number;
  body: Record<string, unknown>;
}

/** 提交一条官方 message；必须用 `.asResponse()` 才能读到 202 收据。 */
export async function submitMessage(
  client: OpenAI,
  sessionId: string,
  idempotencyKey: string,
  text: string,
): Promise<Receipt> {
  const response = await client.beta.agents.sessions.events
    .create(sessionId, {
      events: [
        {
          type: "agent.session.input.message",
          input: [
            {
              role: "user",
              content: [{ type: "input_text", text }],
            },
          ],
        },
      ],
      "Idempotency-Key": idempotencyKey,
    })
    .asResponse();
  const parsed: unknown = await response.json();
  return { status: response.status, body: asRecord(parsed) };
}
