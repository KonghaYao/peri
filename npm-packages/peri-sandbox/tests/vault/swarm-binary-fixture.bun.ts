// 仅为真实 peri-swarm 二进制提供 Bun 协议对端；不运行 SRT 或平台进程管理。
import { chmodSync, existsSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { SwarmManager } from '../../src/swarm/manager.js';
import { createSwarmRequestHandler } from '../../src/swarm/server.js';
import { createVaultRequestHandler } from '../../src/swarm/vault-server.js';
import { VaultRuntime } from '../../src/vault/runtime.js';
import { srtVaultStatus } from '../../src/vault/srt-patch.js';
import { FakeSandboxInstance } from '../swarm/harness.js';

const root = process.argv[2];
const token = process.env.PERI_SWARM_BUN_TOKEN;
if (!root || !token) throw new Error('缺少隔离夹具配置');
const inner = crypto.randomUUID();
const trace: Record<string, number> = {};
function seen(verb: string): void {
  trace[verb] = (trace[verb] ?? 0) + 1;
}

const mcp = Bun.serve({
  hostname: '127.0.0.1',
  port: 0,
  async fetch(request) {
    if (request.headers.get('authorization') !== `Bearer ${inner}` ||
        request.headers.has('x-peri-vault-runtime')) return new Response(null, { status: 403 });
    if (request.method !== 'POST') return new Response(null, { status: 405 });
    const message = await request.json() as {
      id?: unknown; method?: string; params?: { protocolVersion?: string };
    };
    if (message.id === undefined) return new Response(null, { status: 202 });
    let result: unknown;
    const serverInfo = { name: 'workspace-fixture', version: '1' };
    const capabilities = { tools: {}, resources: {} };
    switch (message.method) {
      case 'server/discover':
        seen('workspaceDiscover');
        result = { resultType: 'complete', supportedVersions: ['2026-07-28'], capabilities,
          serverInfo, ttlMs: 0, cacheScope: 'private' };
        break;
      case 'initialize':
        seen('workspaceInitialize');
        result = { protocolVersion: message.params?.protocolVersion, capabilities, serverInfo };
        break;
      case 'tools/list':
        seen('workspaceToolsList');
        result = { tools: [{ name: 'lookup', description: 'Fixture workspace lookup', inputSchema: { type: 'object' } }] };
        break;
      case 'resources/list':
        seen('workspaceResourcesList');
        result = { resources: [] };
        break;
      case 'ping':
        result = {};
        break;
      default:
        seen('workspaceRpcMethodNotFound');
        return Response.json({ jsonrpc: '2.0', id: message.id, error: { code: -32601, message: 'Method not found' } });
    }
    return Response.json({ jsonrpc: '2.0', id: message.id, result });
  },
});
const checkScope = () => {
  if (existsSync(join(root, 'unconfirmed'))) throw new Error('夹具范围仍有进程');
};
const runtime = new VaultRuntime({
  root: join(root, 'dedicated'),
  deployment: { allowedDomains: [], credentialHosts: [] },
  srt: srtVaultStatus(),
  provider: {
    kind: 'linux-process-group', supported: true, bootProof: () => true,
    scopes: { identity: 'fixture-scope', confirmStopped: checkScope, assertCurrent: checkScope },
  },
  async startSandbox(options) {
    if (!options.sandboxId || !options.sandboxesRoot ||
        Object.keys(options.vault?.credentialEnv ?? {}).length !== 0) throw new Error('不是空快照夹具请求');
    const sandboxRoot = join(options.sandboxesRoot, options.sandboxId);
    const workspacePath = join(sandboxRoot, 'workspace');
    mkdirSync(workspacePath, { recursive: true, mode: 0o700 });
    seen('providerStart');
    return new FakeSandboxInstance({
      sandboxId: options.sandboxId, runId: `run_${crypto.randomUUID().replaceAll('-', '').slice(0, 24)}`,
      token: inner, workspacePath, sandboxRoot, mcpUrl: new URL('/mcp', mcp.url).toString(),
    });
  },
});
const observe = new Set(['status', 'reserve', 'validate', 'prepare', 'start', 'fence', 'reconcile', 'close']);
const vault = createVaultRequestHandler({ runtime, token });
const socket = join(root, 'v.sock');
Bun.serve({
  unix: socket,
  async fetch(request) {
    seen('private');
    const path = new URL(request.url).pathname;
    const verb = path.includes('/vault-workspaces/') ? 'workspace' : path.slice(path.lastIndexOf('/') + 1);
    const response = await vault(request);
    if (observe.has(verb) || verb === 'workspace') {
      seen(verb);
      if (!response.ok) seen(`${verb}:${response.status}`);
    }
    return response;
  },
});
chmodSync(socket, 0o600);

const ordinary = createSwarmRequestHandler({ manager: new SwarmManager({ root: join(root, 'ordinary') }), token });
const tcp = Bun.serve({
  hostname: '127.0.0.1',
  port: 0,
  fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === '/__fixture_counts') return Response.json(trace);
    if (path === '/v1/sandboxes' && request.method === 'POST') seen('ordinaryReserve');
    return ordinary(request);
  },
});
console.log(tcp.url.origin);
