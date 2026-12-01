import type { SwarmSandboxEntry } from './manager.js';

/** Hop-by-hop, outer-auth and browser-scoped headers that must not reach the inner MCP endpoint. */
const STRIPPED_REQUEST_HEADERS = [
  'authorization',
  'connection',
  'content-length',
  'cookie',
  'host',
  'keep-alive',
  'origin',
  'proxy-authenticate',
  'proxy-authorization',
  'te',
  'trailer',
  'transfer-encoding',
  'upgrade',
  'x-peri-sandbox-token',
  'x-peri-swarm-token',
  'x-rivet-token',
];

/**
 * Forward an outer HTTP MCP request to the instance's loopback endpoint.
 *
 * The outer `Authorization` belongs to the swarm server, so it is replaced by
 * the inner instance token. The response is returned as-is, preserving status,
 * headers and streaming bodies (including `subscriptions/listen` SSE).
 */
export async function forwardSandboxMcp(
  entry: Pick<SwarmSandboxEntry, 'mcpUrl' | 'innerToken'>,
  request: Request,
  privateRoute?: { signal: AbortSignal; headers: Headers },
): Promise<Response> {
  const headers = privateRoute?.headers ?? new Headers(request.headers);
  for (const name of STRIPPED_REQUEST_HEADERS) headers.delete(name);
  headers.set('authorization', `Bearer ${entry.innerToken}`);
  const bodyless = request.method === 'GET' || request.method === 'HEAD';
  const init: RequestInit & { duplex?: 'half'; proxy?: false } = {
    method: request.method,
    headers,
    redirect: 'manual',
    signal: privateRoute?.signal ?? request.signal,
    ...(privateRoute === undefined ? {} : { proxy: false as const }),
    ...(bodyless || request.body === null ? {} : { body: request.body, duplex: 'half' }),
  };
  return await fetch(entry.mcpUrl, init);
}

/** 响应消费完成、断开或取消之前，维持本次代理的 in-flight pin。 */
export function trackResponseBody(response: Response, release: () => void, signal?: AbortSignal): Response {
  const body = response.body;
  if (body === null) {
    release();
    return response;
  }
  const reader = body.getReader();
  let finished = false;
  let abort: (() => void) | undefined;
  const finish = (): void => {
    if (finished) return;
    finished = true;
    if (abort !== undefined) signal?.removeEventListener('abort', abort);
    release();
  };
  const stream = new ReadableStream<Uint8Array>(
    {
      start(controller) {
        abort = () => {
          void reader.cancel().catch(() => undefined).finally(finish);
          controller.close();
        };
        if (signal?.aborted) abort();
        else signal?.addEventListener('abort', abort, { once: true });
      },
      async pull(controller) {
        try {
          const chunk = await reader.read();
          if (finished) return;
          if (chunk.done) {
            finish();
            controller.close();
            return;
          }
          controller.enqueue(chunk.value);
        } catch (error) {
          if (finished) return;
          finish();
          controller.error(signal === undefined ? error : new Error('sandbox MCP stream failed.'));
        }
      },
      async cancel(reason) {
        if (abort !== undefined) signal?.removeEventListener('abort', abort);
        try {
          await reader.cancel(signal === undefined ? reason : undefined);
        } catch (error) {
          if (signal === undefined) throw error;
        } finally {
          finish();
        }
      },
    },
    signal === undefined ? undefined : { highWaterMark: 0 },
  );
  return new Response(stream, {
    status: response.status,
    statusText: signal === undefined ? response.statusText : '',
    headers: response.headers,
  });
}
