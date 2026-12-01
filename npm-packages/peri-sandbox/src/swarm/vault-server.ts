/**
 * Private vault control surface over a Unix domain socket.
 *
 * This listener is the only place that accepts dedicated `env_vlt_` runs and
 * the only place that receives decrypted credential material. It requires the
 * deployment bridge Bearer (timing-safe), the `x-peri-vault-runtime: 1`
 * handshake, a verified SRT vault patch and a provider that can carry values
 * over the inherited FD. The TCP swarm surface never registers these routes.
 */
import { timingSafeEqual } from 'node:crypto';
import { chmodSync, lstatSync, mkdirSync, statSync, unlinkSync } from 'node:fs';
import { createConnection } from 'node:net';
import { dirname, isAbsolute, resolve } from 'node:path';
import {
  MAX_VAULT_PLAN_JSON_BYTES,
  MAX_VAULT_FRAME_BYTES,
  MAX_VAULT_JSON_BYTES,
  VAULT_RUNTIME_VERSION,
  isVaultLogicalEnvId,
  type VaultPlanRequest,
} from '../vault/credentials.js';
import { VaultRuntime, VaultRuntimeError } from '../vault/runtime.js';
import { SwarmError } from './errors.js';
import { forwardSandboxMcp, trackResponseBody } from './forward.js';

export const DEFAULT_VAULT_SOCKET_PATH = '/run/peri-vault/v.sock';
export const VAULT_RUNTIME_HEADER = 'x-peri-vault-runtime';
/** `sun_path` is 104 bytes on macOS and 108 on Linux; keep a portable margin. */
const MAX_SOCKET_PATH_BYTES = 100;
const SOCKET_CONNECT_TIMEOUT_MS = 500;

const JSON_HEADERS = { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' };
const MCP_REQUEST_HEADERS = [
  'accept',
  'content-type',
  'last-event-id',
  'mcp-method',
  'mcp-name',
  'mcp-protocol-version',
  'mcp-session-id',
];
const MCP_RESPONSE_HEADERS = ['allow', 'content-type', 'mcp-protocol-version', 'mcp-session-id', 'retry-after'];

function pickHeaders(source: Headers, names: readonly string[]): Headers {
  const headers = new Headers();
  for (const name of names) {
    const value = source.get(name);
    if (value !== null) headers.set(name, value);
  }
  return headers;
}

export interface VaultServerOptions {
  readonly runtime: VaultRuntime;
  /** Existing bridge Bearer; the private socket never runs without it. */
  readonly token: string;
  readonly socketPath: string;
}

export interface VaultServer {
  readonly socketPath: string;
  /** Canonical marker for tests/logs; never includes a token. */
  readonly handler: VaultRequestHandler;
  stop(): void;
}

export type VaultRequestHandler = (request: Request) => Promise<Response>;

/** Resolve `PERI_SWARM_BUN_VAULT_SOCKET`, defaulting to the deployment path. */
export function resolveVaultSocketPath(value?: string): string {
  const raw = value === undefined || value.trim().length === 0 ? DEFAULT_VAULT_SOCKET_PATH : value.trim();
  if (!isAbsolute(raw) || resolve(raw) !== raw)
    throw new SwarmError('invalid_config', 'PERI_SWARM_BUN_VAULT_SOCKET must be a normalized absolute path.');
  if (/\s/.test(raw) || raw.includes('\0'))
    throw new SwarmError('invalid_config', 'PERI_SWARM_BUN_VAULT_SOCKET must not contain whitespace or NUL.');
  if (Buffer.byteLength(raw) > MAX_SOCKET_PATH_BYTES)
    throw new SwarmError('invalid_config', 'PERI_SWARM_BUN_VAULT_SOCKET is too long for a Unix socket path.');
  return raw;
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: JSON_HEADERS });
}

function errorResponse(status: number, code: string, message: string): Response {
  return jsonResponse(status, { error: { code, message } });
}

function tokenMatches(request: Request, expected: Buffer): boolean {
  const header = request.headers.get('authorization');
  if (header === null || !header.startsWith('Bearer ')) return false;
  const actual = Buffer.from(header.slice('Bearer '.length));
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

function methodNotAllowed(allow: string): Response {
  return new Response(JSON.stringify({ error: { code: 'method_not_allowed', message: 'method not allowed.' } }), {
    status: 405,
    headers: { ...JSON_HEADERS, allow },
  });
}

function decodeSegment(value: string): string | null {
  try {
    return decodeURIComponent(value);
  } catch {
    return null;
  }
}

function isJsonContent(request: Request): boolean {
  const header = request.headers.get('content-type');
  return header !== null && header.trim().toLowerCase().startsWith('application/json');
}

/** Read at most `limit` bytes; `null` means the body exceeded the bound. */
async function readBounded(request: Request, limit: number): Promise<Buffer | null> {
  const declared = request.headers.get('content-length');
  if (declared !== null) {
    const length = Number(declared);
    if (!Number.isSafeInteger(length) || length < 0 || length > limit) return null;
  }
  const body = request.body;
  if (body === null) return Buffer.alloc(0);
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      total += chunk.value.byteLength;
      if (total > limit) {
        await reader.cancel().catch(() => undefined);
        return null;
      }
      chunks.push(chunk.value);
    }
  } catch {
    return null;
  }
  return Buffer.concat(
    chunks.map((chunk) => Buffer.from(chunk)),
    total,
  );
}

function objectBody(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

async function readJsonObject(
  request: Request,
  limit = MAX_VAULT_JSON_BYTES,
): Promise<Record<string, unknown> | Response> {
  if (!isJsonContent(request))
    return errorResponse(415, 'invalid_request', 'vault control bodies must be application/json.');
  const raw = await readBounded(request, limit);
  if (raw === null) return errorResponse(413, 'invalid_request', 'vault control body is too large.');
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw.toString('utf8'));
  } catch {
    return errorResponse(400, 'invalid_request', 'vault control body must be JSON.');
  }
  const body = objectBody(parsed);
  if (body === null) return errorResponse(400, 'invalid_request', 'vault control body must be a JSON object.');
  return body;
}

function stringField(body: Record<string, unknown>, name: string): string {
  const value = body[name];
  if (typeof value !== 'string') throw new VaultRuntimeError(422, 'vault_plan_invalid', `${name} must be a string.`);
  return value;
}

function optionalStringField(body: Record<string, unknown>, name: string): string | undefined {
  const value = body[name];
  if (value === undefined) return undefined;
  if (typeof value !== 'string') throw new VaultRuntimeError(422, 'vault_plan_invalid', `${name} must be a string.`);
  return value;
}

function numberField(body: Record<string, unknown>, name: string): number {
  const value = body[name];
  if (typeof value !== 'number')
    throw new VaultRuntimeError(422, 'vault_plan_invalid', `${name} must be a positive integer.`);
  return value;
}

function optionalNumberField(body: Record<string, unknown>, name: string): number | undefined {
  const value = body[name];
  if (value === undefined) return undefined;
  if (typeof value !== 'number')
    throw new VaultRuntimeError(422, 'vault_plan_invalid', `${name} must be a non-negative integer.`);
  return value;
}

function headerField(request: Request, name: string): string {
  const value = request.headers.get(name);
  if (value === null || value.length === 0)
    throw new VaultRuntimeError(422, 'vault_plan_invalid', `${name} is required.`);
  return value;
}

function mapError(error: unknown): Response {
  if (error instanceof VaultRuntimeError) return errorResponse(error.status, error.code, error.message);
  if (error instanceof SwarmError) return errorResponse(400, error.code, error.message);
  // Fixed text only: an unexpected error may carry provider detail that is not
  // part of the vault contract.
  console.error(JSON.stringify({ event: 'vault_request_failed' }));
  return errorResponse(500, 'vault_unavailable', 'unexpected vault runtime error.');
}

/**
 * Build the handler. The caller owns the socket; `startVaultServer` adds the
 * filesystem/listener checks around this pure request projection.
 */
export function createVaultRequestHandler(options: { runtime: VaultRuntime; token: string }): VaultRequestHandler {
  if (options.token.length === 0) throw new SwarmError('invalid_config', 'vault control requires a non-empty token.');
  const runtime = options.runtime;
  const expectedToken = Buffer.from(options.token);

  function runtimeMismatch(request: Request): Response | null {
    const value = request.headers.get(VAULT_RUNTIME_HEADER);
    if (value === String(VAULT_RUNTIME_VERSION)) return null;
    return errorResponse(409, 'vault_runtime_mismatch', 'request does not carry vault_runtime=1.');
  }

  function unavailable(): Response | null {
    if (!runtime.bootConfirmed)
      return errorResponse(503, 'vault_stop_unconfirmed', 'the provider did not confirm the previous Vault boot stopped.');
    return runtime.available ? null : errorResponse(503, 'vault_unavailable', 'vault runtime is not available.');
  }

  async function handshake(): Promise<Response> {
    const srt = runtime.srtStatus;
    // The private surface is only usable when the reviewed SRT patch is
    // installed and the provider can carry values over the inherited FD.
    // Refuse with a fixed code instead of advertising a half-working runtime.
    if (!runtime.providerSupported)
      return errorResponse(503, 'vault_provider_unsupported', 'this provider cannot prove Vault process termination.');
    if (!srt.available)
      return errorResponse(
        503,
        srt.reason === 'patch_mismatch'
          ? 'vault_patch_mismatch'
          : srt.reason === 'patch_missing'
            ? 'vault_patch_missing'
            : 'vault_unavailable',
        'the reviewed SRT vault patch is not usable.',
      );
    const denied = unavailable();
    if (denied !== null) return denied;
    return jsonResponse(200, {
      vault_runtime: VAULT_RUNTIME_VERSION,
      bootId: runtime.bootId,
      fenceEpoch: runtime.fenceEpoch,
      provider: runtime.providerKind,
      providerSupported: runtime.providerSupported,
      bootConfirmed: runtime.bootConfirmed,
      available: runtime.available,
      srt: {
        available: srt.available,
        reason: srt.reason,
        version: srt.version,
        fingerprint: srt.fingerprint,
      },
    });
  }

  async function validate(request: Request): Promise<Response> {
    const body = await readJsonObject(request, MAX_VAULT_PLAN_JSON_BYTES);
    if (body instanceof Response) return body;
    const plan = runtime.validate(body as unknown as VaultPlanRequest);
    return jsonResponse(200, { vault_runtime: VAULT_RUNTIME_VERSION, plan });
  }

  async function reserve(request: Request, logicalEnvId: string): Promise<Response> {
    const body = await readJsonObject(request);
    if (body instanceof Response) return body;
    return jsonResponse(
      200,
      runtime.reserve({
        logicalEnvId,
        bootId: stringField(body, 'bootId'),
        generation: numberField(body, 'generation'),
        operationId: stringField(body, 'operationId'),
        sessionId: stringField(body, 'sessionId'),
        rootId: stringField(body, 'rootId'),
      }),
    );
  }

  async function prepare(request: Request, logicalEnvId: string): Promise<Response> {
    const body = await readJsonObject(request, MAX_VAULT_PLAN_JSON_BYTES);
    if (body instanceof Response) return body;
    const plan = objectBody(body.plan);
    if (plan === null) return errorResponse(400, 'invalid_request', 'plan must be a JSON object.');
    return jsonResponse(
      200,
      runtime.prepare({
        logicalEnvId,
        bootId: stringField(body, 'bootId'),
        fenceEpoch: numberField(body, 'fenceEpoch'),
        operationId: stringField(body, 'operationId'),
        sandboxId: stringField(body, 'sandboxId'),
        sessionId: stringField(body, 'sessionId'),
        rootId: stringField(body, 'rootId'),
        generation: numberField(body, 'generation'),
        plan,
      }),
    );
  }

  async function start(request: Request, logicalEnvId: string): Promise<Response> {
    const contentType = request.headers.get('content-type');
    if (contentType === null || !contentType.trim().toLowerCase().startsWith('application/octet-stream'))
      return new Response(JSON.stringify({ error: { code: 'invalid_request', message: 'start body is a frame.' } }), {
        status: 415,
        headers: JSON_HEADERS,
      });
    const frame = await readBounded(request, MAX_VAULT_FRAME_BYTES);
    if (frame === null) return errorResponse(413, 'invalid_request', 'vault start frame is too large.');
    try {
      const view = await runtime.start({
        logicalEnvId,
        permitId: headerField(request, 'x-peri-vault-permit'),
        operationId: headerField(request, 'x-peri-vault-operation'),
        generation: Number(headerField(request, 'x-peri-vault-generation')),
        frame,
      });
      return jsonResponse(200, view);
    } finally {
      frame.fill(0);
    }
  }

  async function fence(request: Request, logicalEnvId: string): Promise<Response> {
    const body = await readJsonObject(request);
    if (body instanceof Response) return body;
    const generation = optionalNumberField(body, 'generation');
    const operationId = optionalStringField(body, 'operationId');
    return jsonResponse(
      200,
      await runtime.fence({
        logicalEnvId,
        bootId: stringField(body, 'bootId'),
        fenceEpoch: numberField(body, 'fenceEpoch'),
        ...(generation === undefined ? {} : { generation }),
        ...(operationId === undefined ? {} : { operationId }),
      }),
    );
  }

  function reservationIdentity(body: Record<string, unknown>) {
    return {
      operationId: optionalStringField(body, 'operationId'),
      sessionId: optionalStringField(body, 'sessionId'),
      rootId: optionalStringField(body, 'rootId'),
      sandboxId: optionalStringField(body, 'sandboxId'),
      workspacePath: optionalStringField(body, 'workspacePath'),
    };
  }

  async function reconcile(request: Request, logicalEnvId: string): Promise<Response> {
    const body = await readJsonObject(request, MAX_VAULT_PLAN_JSON_BYTES);
    if (body instanceof Response) return body;
    const runId = optionalStringField(body, 'runId');
    return jsonResponse(
      200,
      runtime.reconcile({
        logicalEnvId,
        bootId: stringField(body, 'bootId'),
        fenceEpoch: numberField(body, 'fenceEpoch'),
        generation: numberField(body, 'generation'),
        ...reservationIdentity(body),
        plan: body.plan,
        ...(runId === undefined ? {} : { runId }),
      }),
    );
  }

  async function close(request: Request, logicalEnvId: string): Promise<Response> {
    const body = await readJsonObject(request);
    if (body instanceof Response) return body;
    return jsonResponse(
      200,
      await runtime.close({
        logicalEnvId,
        generation: optionalNumberField(body, 'generation'),
        fenceEpoch: optionalNumberField(body, 'fenceEpoch'),
        bootId: optionalStringField(body, 'bootId'),
        ...reservationIdentity(body),
      }),
    );
  }

  async function hold(request: Request, logicalEnvId: string, verb: 'hold' | 'renew' | 'release'): Promise<Response> {
    const body = await readJsonObject(request);
    if (body instanceof Response) return body;
    const view = runtime.hold(verb, {
      logicalEnvId,
      bootId: stringField(body, 'bootId'),
      generation: numberField(body, 'generation'),
      runId: stringField(body, 'runId'),
      inputId: stringField(body, 'inputId'),
    });
    return view === null ? new Response(null, { status: 204, headers: JSON_HEADERS }) : jsonResponse(200, view);
  }

  async function workspace(request: Request, sandboxId: string, generation: number, runId: string): Promise<Response> {
    const { instance, signal, release } = runtime.beginWorkspaceRequest(sandboxId, generation, runId);
    const abort = AbortSignal.any([signal, request.signal]);
    try {
      const response = await forwardSandboxMcp({ mcpUrl: instance.mcpUrl, innerToken: instance.token }, request, {
        signal: abort,
        headers: pickHeaders(request.headers, MCP_REQUEST_HEADERS),
      });
      if (abort.aborted || (response.status >= 300 && response.status < 400)) {
        await response.body?.cancel().catch(() => undefined);
        throw new Error('sandbox MCP response not available.');
      }
      const headers = pickHeaders(response.headers, MCP_RESPONSE_HEADERS);
      headers.set('cache-control', 'no-store');
      return trackResponseBody(new Response(response.body, { status: response.status, headers }), release, abort);
    } catch {
      release();
      return errorResponse(502, 'vault_mcp_unavailable', 'dedicated workspace MCP request failed.');
    }
  }

  function authorize(request: Request): Response | null {
    if (!tokenMatches(request, expectedToken))
      return errorResponse(401, 'unauthorized', 'missing or invalid bearer token.');
    return runtimeMismatch(request);
  }

  function status(url: URL, logicalEnvId: string): Response {
    const operation = url.searchParams.get('operation');
    return jsonResponse(200, runtime.status(logicalEnvId, operation === null ? undefined : operation));
  }

  return async (request: Request): Promise<Response> => {
    try {
      const url = new URL(request.url);
      const path = url.pathname;
      if (path === '/internal/v1/vault-runtime') {
        if (request.method !== 'GET') return methodNotAllowed('GET');
        return authorize(request) ?? (await handshake());
      }
      if (path === '/internal/v1/vault-runtime/reconcile') {
        if (request.method !== 'POST') return methodNotAllowed('POST');
        const denied = authorize(request);
        if (denied !== null) return denied;
        const body = await readJsonObject(request);
        if (body instanceof Response) return body;
        return jsonResponse(200, runtime.reconcileBoot(stringField(body, 'bootId'), numberField(body, 'fenceEpoch')));
      }
      if (path === '/internal/v1/vault-sandboxes/status') {
        if (request.method !== 'GET') return methodNotAllowed('GET');
        const denied = authorize(request);
        if (denied !== null) return denied;
        const operation = url.searchParams.get('operation');
        const session = url.searchParams.get('session');
        if (operation !== null && session === null) return jsonResponse(200, runtime.statusByOperation(operation));
        if (session !== null && operation === null) return jsonResponse(200, runtime.statusBySession(session));
        return errorResponse(422, 'vault_plan_invalid', 'one operation or session id is required.');
      }
      const mcp = /^\/internal\/v1\/vault-workspaces\/(sbx_[a-f0-9]{32})\/([1-9][0-9]*)\/([^/]+)\/mcp$/.exec(path);
      if (mcp !== null) {
        if (!['POST', 'GET', 'DELETE'].includes(request.method)) return methodNotAllowed('POST, GET, DELETE');
        const denied = authorize(request) ?? unavailable();
        if (denied !== null) return denied;
        const runId = decodeSegment(mcp[3] ?? '');
        if (runId === null) return errorResponse(400, 'invalid_request', 'runId is not valid URL encoding.');
        return await workspace(request, mcp[1] ?? '', Number(mcp[2]), runId);
      }
      const match =
        /^\/internal\/v1\/vault-sandboxes\/([^/]+)\/(validate|reserve|prepare|start|fence|reconcile|close|status|hold|renew|release)$/.exec(
          path,
        );
      if (match === null) return errorResponse(404, 'not_found', 'route not found.');
      const logicalEnvId = decodeSegment(match[1] ?? '');
      if (logicalEnvId === null)
        return errorResponse(400, 'invalid_request', 'logicalEnvId is not valid URL encoding.');
      if (!isVaultLogicalEnvId(logicalEnvId))
        return errorResponse(400, 'invalid_logical_env_id', 'logicalEnvId is not a vault environment id.');
      const verb = match[2];
      if (verb === 'status') {
        if (request.method !== 'GET') return methodNotAllowed('GET');
      } else if (request.method !== 'POST') {
        return methodNotAllowed('POST');
      }
      const denied = authorize(request);
      if (denied !== null) return denied;
      if (verb !== 'status' && verb !== 'fence' && verb !== 'close' && verb !== 'release') {
        const disabled = unavailable();
        if (disabled !== null) return disabled;
      }
      switch (verb) {
        case 'validate':
          return await validate(request);
        case 'reserve':
          return await reserve(request, logicalEnvId);
        case 'prepare':
          return await prepare(request, logicalEnvId);
        case 'start':
          return await start(request, logicalEnvId);
        case 'fence':
          return await fence(request, logicalEnvId);
        case 'reconcile':
          return await reconcile(request, logicalEnvId);
        case 'close':
          return await close(request, logicalEnvId);
        case 'status':
          return status(url, logicalEnvId);
        case 'hold':
        case 'renew':
        case 'release':
          return await hold(request, logicalEnvId, verb);
        default:
          return errorResponse(404, 'not_found', 'route not found.');
      }
    } catch (error) {
      return mapError(error);
    }
  };
}

/**
 * Create the private 0700 directory or validate the existing one. A symlink,
 * a foreign owner or loose permissions are refused before a socket is created.
 */
function ensureSocketDirectory(socketPath: string): void {
  const directory = dirname(socketPath);
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  const entry = lstatSync(directory);
  if (entry.isSymbolicLink() || !entry.isDirectory())
    throw new SwarmError('invalid_config', 'vault socket directory must be a real directory.');
  const uid = process.getuid?.();
  if (uid !== undefined && entry.uid !== uid)
    throw new SwarmError('invalid_config', 'vault socket directory must be owned by the runtime user.');
  if ((entry.mode & 0o077) !== 0)
    throw new SwarmError('invalid_config', 'vault socket directory must be private (0700).');
}

async function socketIsStale(path: string): Promise<boolean> {
  return await new Promise<boolean>((resolve) => {
    const socket = createConnection({ path });
    let settled = false;
    const finish = (stale: boolean): void => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(stale);
    };
    socket.once('connect', () => finish(false));
    socket.once('error', (error: NodeJS.ErrnoException) => finish(error.code === 'ECONNREFUSED'));
    socket.setTimeout(SOCKET_CONNECT_TIMEOUT_MS, () => finish(false));
  });
}

/** Remove only a confirmed stale socket owned by this user; never a live one. */
async function clearStaleSocket(socketPath: string): Promise<void> {
  const entry = lstatSync(socketPath, { throwIfNoEntry: false });
  if (entry === undefined) return;
  if (entry.isSymbolicLink() || !entry.isSocket())
    throw new SwarmError('conflict', 'vault socket path exists and is not a Unix socket.');
  const uid = process.getuid?.();
  if (uid !== undefined && entry.uid !== uid)
    throw new SwarmError('conflict', 'vault socket path is owned by another user.');
  if (!(await socketIsStale(socketPath)))
    throw new SwarmError('conflict', 'the existing Vault socket was not confirmed stale.');
  const current = lstatSync(socketPath, { throwIfNoEntry: false });
  if (!current?.isSocket() || current.dev !== entry.dev || current.ino !== entry.ino || current.uid !== entry.uid)
    throw new SwarmError('conflict', 'the Vault socket changed during the stale check.');
  unlinkSync(socketPath);
}

/**
 * Start the private listener.
 *
 * `Bun.serve({unix})` creates the socket with the process umask (0755 in the
 * tested Bun build); the mode is tightened to 0600 and verified before the
 * server is returned. The TCP listener never calls this function.
 */
export async function startVaultServer(options: VaultServerOptions): Promise<VaultServer> {
  if (typeof Bun === 'undefined')
    throw new SwarmError('unsupported_environment', 'the vault control socket requires the Bun runtime.');
  const socketPath = resolveVaultSocketPath(options.socketPath);
  ensureSocketDirectory(socketPath);
  await clearStaleSocket(socketPath);
  const handler = createVaultRequestHandler({ runtime: options.runtime, token: options.token });
  const server = Bun.serve({
    unix: socketPath,
    fetch: (request, server) => {
      if (new URL(request.url).pathname.startsWith('/internal/v1/vault-workspaces/')) server.timeout(request, 255);
      return handler(request);
    },
  });
  try {
    chmodSync(socketPath, 0o600);
    const entry = lstatSync(socketPath);
    if (!entry.isSocket() || (entry.mode & 0o777) !== 0o600)
      throw new SwarmError('invalid_config', 'vault socket permissions are not 0600.');
    const uid = process.getuid?.();
    if (uid !== undefined && entry.uid !== uid)
      throw new SwarmError('invalid_config', 'vault socket owner does not match the runtime user.');
    const inode = entry.ino;
    return {
      socketPath,
      handler,
      stop: () => {
        server.stop(true);
        const current = lstatSync(socketPath, { throwIfNoEntry: false });
        if (current !== undefined && current.isSocket() && current.ino === inode) unlinkSync(socketPath);
      },
    };
  } catch (error) {
    server.stop(true);
    throw error;
  }
}

/** True when the parent directory of `socketPath` already exists (Compose pre-creates it). */
export function vaultSocketParentExists(socketPath: string): boolean {
  try {
    return statSync(dirname(resolveVaultSocketPath(socketPath))).isDirectory();
  } catch {
    return false;
  }
}
