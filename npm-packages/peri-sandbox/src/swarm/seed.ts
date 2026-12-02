import { createHash } from 'node:crypto';
import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readSync,
  renameSync,
  rmSync,
} from 'node:fs';
import { join } from 'node:path';
import { sandboxIdPattern } from '../instance/options.js';
import { writeAtomic } from './bindings.js';
import { SwarmError } from './errors.js';
import { validateWorkspacePath, writeStagedSeedFile } from './files.js';

export const MAX_SEED_BODY_BYTES = 6 * 1024 * 1024;
const MAX_FILES = 50;
const MAX_BYTES = 4 * 1024 * 1024;
const MAX_ENCODED_FILE_BYTES = Math.ceil(MAX_BYTES / 3) * 4;
const MAX_RECEIPT_BYTES = 4096;
const SEED_RECEIPT = '.seed-receipt.json';
const SEED_DEADLINE_MS = 29_000;

export function isSeedEnvironment(id: string): boolean {
  return id.startsWith('env_tpl_');
}

interface SeedFile {
  readonly path: string;
  readonly components: readonly string[];
  readonly bytes: Buffer;
}

export interface SeedReceipt {
  readonly version: 1;
  readonly sandboxId: string;
  readonly logicalEnvId: string;
  readonly seedSha256: string;
  readonly fileCount: number;
  readonly totalBytes: number;
}

interface CreateSeed {
  readonly mode: 'create';
  readonly seedSha256: string;
  readonly fileCount: number;
  readonly totalBytes: number;
  readonly files: readonly SeedFile[];
}

export type SeedRequest =
  | CreateSeed
  | {
      readonly mode: 'attach' | 'abort';
      readonly seedSha256: string;
      readonly sandboxId: string;
    };

export function seedUnavailable(): SwarmError {
  return new SwarmError('seed_unavailable', 'sandbox seed could not be confirmed.');
}

function invalidSeed(): never {
  throw new SwarmError('invalid_request', 'invalid sandbox seed request.');
}

function tooLarge(): never {
  throw new SwarmError('file_too_large', 'sandbox seed exceeds its size budget.');
}

function record(value: unknown): Record<string, unknown> | undefined {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return undefined;
  return value as Record<string, unknown>;
}

function exactKeys(object: Record<string, unknown>, names: readonly string[]): boolean {
  return Object.keys(object).length === names.length && names.every((name) => Object.hasOwn(object, name));
}

function isDigest(value: unknown): value is string {
  return typeof value === 'string' && value.length === 64 && !/[^0-9a-f]/.test(value);
}

function count(value: unknown, max: number): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 && value <= max;
}

function seedFile(value: unknown): SeedFile {
  const file = record(value);
  if (
    file === undefined ||
    !exactKeys(file, ['path', 'data']) ||
    typeof file.path !== 'string' ||
    typeof file.data !== 'string'
  )
    invalidSeed();
  const components = validateWorkspacePath(file.path);
  if (
    components[0]?.toLowerCase() === 'outputs' ||
    ['claude.md', 'agents.md'].includes(components.at(-1)?.toLowerCase() ?? '') ||
    components.some(
      (part) => part.length > 255 || !/^[A-Za-z0-9_]/.test(part) || /[^A-Za-z0-9._-]/.test(part) || part.endsWith('.'),
    )
  )
    invalidSeed();
  if (file.data.length > MAX_ENCODED_FILE_BYTES) tooLarge();
  const bytes = Buffer.from(file.data, 'base64');
  if (bytes.toString('base64') !== file.data) invalidSeed();
  if (bytes.length > MAX_BYTES) tooLarge();
  return { path: file.path, components, bytes };
}

/** 与 Rust 的 seed transcript 一致，不包含对象容器字节。 */
function seedDigest(files: readonly SeedFile[], totalBytes: number): string {
  const transcript = createHash('sha256').update('peri.swarm.template-seed/v1\0');
  const header = Buffer.alloc(12);
  header.writeUInt32BE(files.length);
  header.writeBigUInt64BE(BigInt(totalBytes), 4);
  transcript.update(header);
  for (const file of files) {
    header.writeUInt32BE(file.path.length);
    header.writeBigUInt64BE(BigInt(file.bytes.length), 4);
    transcript.update(header.subarray(0, 4)).update(file.path, 'ascii').update(header.subarray(4)).update(file.bytes);
  }
  return transcript.digest('hex');
}

export function parseSeedRequest(value: unknown): SeedRequest {
  const body = record(value);
  if (body === undefined || body.version !== 1 || !isDigest(body.seedSha256)) invalidSeed();
  const { mode, seedSha256 } = body;
  if (mode === 'attach' || mode === 'abort') {
    if (
      !exactKeys(body, ['mode', 'version', 'sandboxId', 'seedSha256']) ||
      typeof body.sandboxId !== 'string' ||
      body.sandboxId.length !== 36 ||
      !sandboxIdPattern.test(body.sandboxId)
    )
      invalidSeed();
    return { mode, seedSha256, sandboxId: body.sandboxId };
  }
  if (
    mode !== 'create' ||
    !exactKeys(body, ['mode', 'version', 'seedSha256', 'fileCount', 'totalBytes', 'files']) ||
    !Array.isArray(body.files)
  )
    invalidSeed();
  if (
    body.files.length > MAX_FILES ||
    (typeof body.fileCount === 'number' && body.fileCount > MAX_FILES) ||
    (typeof body.totalBytes === 'number' && body.totalBytes > MAX_BYTES)
  )
    tooLarge();
  if (!count(body.fileCount, MAX_FILES) || !count(body.totalBytes, MAX_BYTES) || body.fileCount !== body.files.length)
    invalidSeed();

  const files: SeedFile[] = [];
  const folded = new Set<string>();
  let totalBytes = 0;
  for (const item of body.files) {
    const file = seedFile(item);
    const lower = file.path.toLowerCase(); // 已验证为 ASCII。
    if ((files.at(-1)?.path ?? '') >= file.path || folded.has(lower)) invalidSeed();
    totalBytes += file.bytes.length;
    if (totalBytes > MAX_BYTES) tooLarge();
    files.push(file);
    folded.add(lower);
  }
  for (const path of folded) {
    for (let split = path.lastIndexOf('/'); split > 0; split = path.lastIndexOf('/', split - 1)) {
      if (folded.has(path.slice(0, split))) invalidSeed();
    }
  }
  if (totalBytes !== body.totalBytes || seedDigest(files, totalBytes) !== seedSha256) invalidSeed();
  return { mode, seedSha256, fileCount: files.length, totalBytes, files };
}

export async function readSeedRequest(request: Request): Promise<SeedRequest> {
  if (request.headers.get('content-type')?.split(';')[0]?.trim().toLowerCase() !== 'application/json') invalidSeed();
  if (Number(request.headers.get('content-length')) > MAX_SEED_BODY_BYTES) tooLarge();
  const reader = request.body?.getReader();
  if (reader === undefined) invalidSeed();
  const bytes = Buffer.allocUnsafe(MAX_SEED_BODY_BYTES);
  let length = 0;
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      if (value.byteLength > MAX_SEED_BODY_BYTES - length) {
        void reader.cancel().catch(() => undefined);
        tooLarge();
      }
      bytes.set(value, length);
      length += value.byteLength;
    }
  } finally {
    reader.releaseLock();
  }
  let body: unknown;
  try {
    body = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, length)));
  } catch {
    invalidSeed();
  }
  return parseSeedRequest(body);
}

function privateDir(path: string): boolean {
  const stat = lstatSync(path, { throwIfNoEntry: false });
  return stat?.isDirectory() === true && (stat.mode & 0o7777) === 0o700 && stat.uid === process.getuid?.();
}

/** 仅从已发布的托管根读私有回执；不读取或重放 workspace 文件。 */
export function readSeedReceipt(root: string, sandboxId: string, logicalEnvId: string): SeedReceipt {
  if (!sandboxIdPattern.test(sandboxId)) throw seedUnavailable();
  const sandbox = join(root, sandboxId);
  if (!privateDir(root) || !privateDir(sandbox) || !privateDir(join(sandbox, 'workspace'))) throw seedUnavailable();
  const fd = openSync(join(sandbox, SEED_RECEIPT), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.nlink !== 1 || (stat.mode & 0o7777) !== 0o600 || stat.uid !== process.getuid?.())
      throw seedUnavailable();
    const bytes = Buffer.alloc(MAX_RECEIPT_BYTES + 1);
    const length = readSync(fd, bytes);
    if (length > MAX_RECEIPT_BYTES || length !== stat.size) throw seedUnavailable();
    const body = record(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, length))));
    if (
      body === undefined ||
      !exactKeys(body, ['version', 'logicalEnvId', 'sandboxId', 'seedSha256', 'fileCount', 'totalBytes']) ||
      body.version !== 1 ||
      body.logicalEnvId !== logicalEnvId ||
      body.sandboxId !== sandboxId ||
      !isDigest(body.seedSha256) ||
      !count(body.fileCount, MAX_FILES) ||
      !count(body.totalBytes, MAX_BYTES)
    )
      throw seedUnavailable();
    return {
      version: 1,
      logicalEnvId,
      sandboxId,
      seedSha256: body.seedSha256,
      fileCount: body.fileCount,
      totalBytes: body.totalBytes,
    };
  } finally {
    closeSync(fd);
  }
}

export type SeedDirectoryId = { dev: bigint; ino: bigint };

/** 新目录只有本次操作可写；整个批次完成前不会发布或登记路由。 */
export async function publishSeed(
  root: string,
  sandboxId: string,
  logicalEnvId: string,
  seed: CreateSeed,
): Promise<{ receipt: SeedReceipt; identity: SeedDirectoryId }> {
  const target = join(root, sandboxId);
  if (
    !privateDir(root) ||
    !sandboxIdPattern.test(sandboxId) ||
    lstatSync(target, { throwIfNoEntry: false }) !== undefined
  )
    throw seedUnavailable();
  const deadline = performance.now() + SEED_DEADLINE_MS;
  const stage = mkdtempSync(join(root, '.seed-'));
  let published = false;
  let writerUnconfirmed = false;
  try {
    mkdirSync(join(stage, 'workspace'), { mode: 0o700 });
    for (const file of seed.files) {
      try {
        await writeStagedSeedFile(stage, ['workspace', ...file.components], file.bytes, deadline);
      } catch (error) {
        writerUnconfirmed = error instanceof SwarmError && error.code === 'write_outcome_unknown';
        throw error;
      }
    }
    const receipt: SeedReceipt = {
      version: 1,
      sandboxId,
      logicalEnvId,
      seedSha256: seed.seedSha256,
      fileCount: seed.fileCount,
      totalBytes: seed.totalBytes,
    };
    writeAtomic(join(stage, SEED_RECEIPT), JSON.stringify(receipt));
    if (lstatSync(target, { throwIfNoEntry: false }) !== undefined) throw seedUnavailable();
    const { dev, ino } = lstatSync(stage, { bigint: true });
    renameSync(stage, target);
    published = true;
    return { receipt, identity: { dev, ino } };
  } finally {
    // 未确认受限子进程退出时保留私有 staging，避免在 writer 仍运行时删除。
    if (!published && !writerUnconfirmed) rmSync(stage, { recursive: true, force: true });
  }
}
