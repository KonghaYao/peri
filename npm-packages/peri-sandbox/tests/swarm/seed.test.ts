import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';
import test, { type TestContext } from 'node:test';
import { deriveSandboxId } from '../../src/instance/options.js';
import { SwarmManager } from '../../src/swarm/manager.js';
import { MAX_SEED_BODY_BYTES, parseSeedRequest } from '../../src/swarm/seed.js';
import { createSwarmRequestHandler } from '../../src/swarm/server.js';
import { createFakeStarter, temporarySwarmRoot } from './harness.js';

const FIXTURE_AUTH = 'fixture-only';
const EMPTY = '808dd94a42f8aec187f2a1f12d3587cf355834afde1f2cdb80c6b5a98d04d04c';
const ONE = '369eab5c6e21cfd461288dcbace0f250fc76b9f0a5e63f186e75e3c70aa645d4';
const TWO = '81142ff030a10f9be785c9e8cfc79f09af038788d9986b242dc4e881c2eb2e95';
const A = { path: '/workspace/a.txt', data: 'aGVsbG8=' };
const B = { path: '/workspace/b.bin', data: 'AAH/' };
const MIB4 = 4 * 1024 * 1024;
type FileInput = { path: string; data: string };

function body(files: readonly FileInput[], seedSha256: string) {
  return {
    mode: 'create',
    version: 1,
    seedSha256,
    fileCount: files.length,
    totalBytes: files.reduce((size, file) => size + Buffer.from(file.data, 'base64').length, 0),
    files,
  };
}

// 生成大批量测试的 transcript；小向量仍使用 Rust 侧同样硬编码的摘要。
function generatedBody(files: readonly FileInput[]) {
  const payload = body(files, '');
  const uint = (value: number, bytes: 4 | 8) => {
    const buf = Buffer.alloc(bytes);
    if (bytes === 4) buf.writeUInt32BE(value);
    else buf.writeBigUInt64BE(BigInt(value));
    return buf;
  };
  payload.seedSha256 = createHash('sha256')
    .update(
      Buffer.concat([
        Buffer.from('peri.swarm.template-seed/v1\0'),
        uint(payload.fileCount, 4),
        uint(payload.totalBytes, 8),
        ...files.flatMap((file) => {
          const data = Buffer.from(file.data, 'base64');
          return [uint(file.path.length, 4), Buffer.from(file.path), uint(data.length, 8), data];
        }),
      ]),
    )
    .digest('hex');
  return payload;
}

function fixture(t: TestContext) {
  const fake = createFakeStarter();
  const manager = new SwarmManager({ root: temporarySwarmRoot(t), startSandbox: fake.start });
  const handler = createSwarmRequestHandler({ manager, token: FIXTURE_AUTH });
  t.after(async () => {
    await manager.closeAll();
  });
  return { manager, handler, fake };
}

function request(id: string, value: unknown, authenticated = true) {
  return new Request(`http://127.0.0.1/v1/sandboxes/${id}/seed`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      ...(authenticated ? { authorization: `Bearer ${FIXTURE_AUTH}` } : {}),
    },
    body: JSON.stringify(value),
  });
}

function control(mode: 'attach' | 'abort', id: string, seedSha256: string) {
  return { version: 1, mode, sandboxId: deriveSandboxId(id), seedSha256 };
}

test('Rust 的空集、文本、含 NUL 二进制三组固定摘要在桥侧完全一致', () => {
  for (const [files, digest] of [
    [[], EMPTY],
    [[A], ONE],
    [[A, B], TWO],
  ] as const) {
    const parsed = parseSeedRequest(body(files, digest));
    assert.equal(parsed.seedSha256, digest);
    assert.equal(parsed.mode, 'create');
    if (parsed.mode === 'create') assert.equal(parsed.fileCount, files.length);
  }
  assert.throws(() => parseSeedRequest(body([A, B], ONE)), /invalid sandbox seed request/);
});

test('发布时 workspace 已冷态安置，重复 create 和重启 attach 都不补写', async (t) => {
  const { manager, handler, fake } = fixture(t);
  const id = 'env_tpl_binary';
  const seed = body([A, B], TWO);
  const created = await handler(request(id, seed));
  assert.equal(created.status, 200);
  const workspace = join(manager.root, deriveSandboxId(id), 'workspace');
  assert.deepEqual(await created.json(), {
    version: 1,
    sandboxId: deriveSandboxId(id),
    logicalEnvId: id,
    seedSha256: TWO,
    fileCount: 2,
    totalBytes: 8,
    workspacePath: workspace,
  });
  assert.equal(manager.describe(id)?.state, 'reserved');
  assert.equal(manager.describe(id)?.runId, null);
  assert.equal(fake.calls.length, 0);
  assert.deepEqual(readFileSync(join(workspace, 'b.bin')), Buffer.from([0, 1, 255]));
  assert.equal(statSync(workspace).mode & 0o777, 0o700);
  assert.equal(statSync(join(workspace, 'b.bin')).mode & 0o777, 0o600);
  assert.deepEqual(readdirSync(dirname(workspace)).sort(), ['.seed-receipt.json', 'workspace']);
  const receipt = join(dirname(workspace), '.seed-receipt.json');
  assert.equal(statSync(receipt).mode & 0o777, 0o600);
  assert.ok(!('workspacePath' in JSON.parse(readFileSync(receipt, 'utf8'))));

  writeFileSync(join(workspace, 'b.bin'), Buffer.from([2]));
  assert.equal((await handler(request(id, seed))).status, 200);
  const restarted = new SwarmManager({ root: manager.root, startSandbox: fake.start });
  t.after(async () => {
    await restarted.closeAll();
  });
  assert.equal(restarted.canStart(id), false);
  await assert.rejects(() => restarted.reserve(id), /seed could not be confirmed/);
  const onRestart = createSwarmRequestHandler({ manager: restarted, token: FIXTURE_AUTH });
  assert.equal((await onRestart(request(id, control('abort', id, TWO)))).status, 503);
  assert.equal((await onRestart(request(id, control('attach', id, ONE)))).status, 503);
  assert.equal((await onRestart(request(id, control('attach', id, TWO)))).status, 200);
  assert.equal(restarted.canStart(id), true);
  assert.deepEqual(readFileSync(join(workspace, 'b.bin')), Buffer.from([2]));
  rmSync(receipt);
  await assert.rejects(() => restarted.ensure(id), /seed could not be confirmed/);
  assert.equal(fake.calls.length, 0);
});

test('绑定写失败时移除本次 seed，不保留路由；重试可重新发布', async (t) => {
  const { manager, handler } = fixture(t);
  const id = 'env_tpl_binding-failure';
  const sandbox = join(manager.root, deriveSandboxId(id));
  const bindingsPath = join(manager.root, 'bindings.json');
  mkdirSync(bindingsPath);
  assert.equal((await handler(request(id, body([A], ONE)))).status, 503);
  assert.equal(existsSync(sandbox), false);
  assert.equal(manager.binding(id), undefined);
  assert.equal(manager.reservation(id), undefined);

  rmSync(bindingsPath, { recursive: true });
  await manager.reserve('unrelated');
  assert.equal(new SwarmManager({ root: manager.root }).binding(id), undefined);
  assert.equal((await handler(request(id, body([A], ONE)))).status, 200);
  assert.equal(readFileSync(join(sandbox, 'workspace', 'a.txt'), 'utf8'), 'hello');
});

test('关闭等待已登记的 seed，并在快照前关闭新 seed 入口', async (t) => {
  const { manager } = fixture(t);
  const id = 'env_tpl_admitted';
  const first = manager.seed(id, parseSeedRequest(body([A], ONE)));
  const closed = manager.closeAll();
  await assert.rejects(manager.seed('env_tpl_after_shutdown', parseSeedRequest(body([], EMPTY))));
  assert.equal((await first)?.seedSha256, ONE);
  await closed;
  assert.equal(manager.reservation(id), undefined);
  assert.equal(manager.binding(id)?.sandboxId, deriveSandboxId(id));
  assert.equal(existsSync(join(manager.root, deriveSandboxId('env_tpl_after_shutdown'))), false);
});

test('完成 50 文件与 4 MiB 批次，包括 4096 字节逻辑路径', async (t) => {
  const { manager, handler, fake } = fixture(t);
  const longPath = `/workspace/${[...Array<string>(15).fill('a'.repeat(255)), 'b'.repeat(245)].join('/')}`;
  assert.equal(longPath.length, 4096);
  const bytes = Buffer.alloc(MIB4, 0xff);
  const files = Array.from({ length: 49 }, (_, index) => ({
    path: `/workspace/f${String(index).padStart(2, '0')}`,
    data: '',
  }));
  files.unshift({ path: longPath, data: bytes.toString('base64') });
  const payload = generatedBody(files);
  assert.ok(Buffer.byteLength(JSON.stringify(payload)) < MAX_SEED_BODY_BYTES);
  const response = await handler(request('env_tpl_maximum', payload));
  assert.equal(response.status, 200);
  const result = (await response.json()) as { fileCount: number; totalBytes: number; workspacePath: string };
  assert.equal(result.fileCount, 50);
  assert.equal(result.totalBytes, MIB4);
  assert.equal(fake.calls.length, 0);
  assert.equal(readdirSync(result.workspacePath).length, 50);
  assert.ok(readdirSync(manager.root).every((name) => !name.startsWith('.seed-')));
});

test('非法布局、base64、字段、计数或摘要拒绝整批，且从未写入 staging', async (t) => {
  const { manager, handler, fake } = fixture(t);
  const second = (path: string, data = '') => body([A, { path, data }], TWO);
  const malformed = [
    body([B, A], TWO),
    second('/workspace/A.TXT'),
    second('/workspace/a.txt/b'),
    ...[
      '/workspace/.codex/a',
      '/workspace/b/AGENTS.md',
      '/workspace/Outputs/b',
      '/workspace/b.',
      '/workspace/é',
      '/workspace/b/../c',
      '/workspace/b\n',
      `/workspace/${'x'.repeat(256)}`,
    ].map((path) => second(path)),
    ...['YR==', 'YQ', 'Y Q=', '_w==', '===A'].map((data) => second('/workspace/b.txt', data)),
    { ...body([A], ONE), fileCount: 2 },
    { ...body([A], ONE), totalBytes: 0 },
    { ...body([A], ONE), seedSha256: EMPTY },
    { ...body([A], ONE), version: 2 },
    { ...body([A], ONE), extraFixtureKey: 'fixture-data' },
    { ...control('attach', 'env_tpl_bad', ONE), files: [] },
  ];
  for (const value of malformed) {
    const response = await handler(request('env_tpl_bad', value));
    assert.equal(response.status, 400);
    assert.equal(((await response.json()) as { error: { code: string } }).error.code, 'invalid_request');
    assert.deepEqual(readdirSync(manager.root), []);
  }
  for (const value of [
    body(
      Array.from({ length: 51 }, (_, i) => ({ path: `/workspace/f${i}`, data: '' })),
      EMPTY,
    ),
    { ...body([{ path: '/workspace/a', data: Buffer.alloc(MIB4 + 1).toString('base64') }], EMPTY), totalBytes: MIB4 },
    { ...body([{ path: '/workspace/a', data: Buffer.alloc(MIB4).toString('base64') }, B], EMPTY), totalBytes: MIB4 },
  ]) {
    assert.equal((await handler(request('env_tpl_bad', value))).status, 413);
    assert.deepEqual(readdirSync(manager.root), []);
  }
  assert.equal(fake.calls.length, 0);
});

test('真实读取流也受 6 MiB 限制，不信任 Content-Length', async (t) => {
  const { manager, handler } = fixture(t);
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array(MAX_SEED_BODY_BYTES));
      controller.enqueue(new Uint8Array(1));
      controller.close();
    },
  });
  const req = new Request('http://127.0.0.1/v1/sandboxes/env_tpl_stream/seed', {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'content-length': '1', authorization: `Bearer ${FIXTURE_AUTH}` },
    body: stream,
    duplex: 'half',
  } as RequestInit);
  assert.equal((await handler(req)).status, 413);
  assert.deepEqual(readdirSync(manager.root), []);
});

test('补偿只清理由同一进程确认、未开始且未附着的目录', async (t) => {
  const { manager, handler } = fixture(t);
  const id = 'env_tpl_abort';
  assert.equal((await handler(request(id, body([A], ONE), false))).status, 401);
  assert.equal((await handler(request(id, body([A], ONE)))).status, 200);
  const root = join(manager.root, deriveSandboxId(id));
  assert.equal((await handler(request(id, control('abort', id, TWO)))).status, 503);
  assert.equal(existsSync(root), true);
  assert.equal((await handler(request(id, control('abort', id, ONE)))).status, 204);
  assert.equal(existsSync(root), false);
  assert.equal(manager.describe(id), undefined);

  const active = 'env_tpl_active';
  assert.equal((await handler(request(active, body([], EMPTY)))).status, 200);
  await manager.ensure(active);
  assert.equal((await handler(request(active, control('abort', active, EMPTY)))).status, 503);
  assert.equal(manager.describe(active)?.state, 'ready');

  const attached = 'env_tpl_attached';
  assert.equal((await handler(request(attached, body([], EMPTY)))).status, 200);
  assert.equal((await handler(request(attached, control('attach', attached, EMPTY)))).status, 200);
  assert.equal((await handler(request(attached, control('abort', attached, EMPTY)))).status, 503);
  await assert.rejects(() => manager.close(attached, { deleteData: true }), /seed could not be confirmed/);
  await manager.close(attached);
  assert.ok(existsSync(join(manager.root, deriveSandboxId(attached), 'workspace')));

  const unknown = 'env_tpl_unknown';
  const foreign = join(manager.root, deriveSandboxId(unknown));
  const target = join(manager.root, 'other');
  mkdirSync(target, { mode: 0o700 });
  symlinkSync(target, foreign);
  for (const value of [body([], EMPTY), control('abort', unknown, EMPTY)]) {
    assert.equal((await handler(request(unknown, value))).status, 503);
    assert.ok(existsSync(target));
  }
});
