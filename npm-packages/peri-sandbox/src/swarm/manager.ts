import { lstatSync, mkdirSync, realpathSync, rmSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { isAbsolute, join, resolve } from 'node:path';
import { deriveSandboxId } from '../instance/options.js';
import { startSandbox } from '../instance/start.js';
import { SandboxError, type SandboxInstance, type StartSandboxOptions } from '../instance/types.js';
import { type SwarmBinding, SwarmBindingsStore } from './bindings.js';
import { assertLogicalEnvId, SwarmError } from './errors.js';
import {
  isSeedEnvironment,
  publishSeed,
  readSeedReceipt,
  type SeedDirectoryId,
  type SeedReceipt,
  type SeedRequest,
  seedUnavailable,
} from './seed.js';

/** Default persistence root for local swarm sandboxes. */
export function defaultSwarmSandboxesRoot(): string {
  return join(homedir(), '.peri-swarm', 'sandboxes');
}

/** Resolve `PERI_SWARM_SANDBOXES_ROOT`; empty values fall back to the default root. */
export function resolveSwarmSandboxesRoot(value?: string): string {
  if (value === undefined || value.length === 0) return defaultSwarmSandboxesRoot();
  if (!isAbsolute(value)) throw new SwarmError('invalid_config', 'PERI_SWARM_SANDBOXES_ROOT must be an absolute path.');
  return resolve(value);
}

/** Default idle-reclaim threshold: 30 minutes without a proxied request. */
export const DEFAULT_SWARM_IDLE_MS = 30 * 60_000;

/**
 * Resolve `PERI_SWARM_IDLE_MS`: a non-negative integer in milliseconds.
 * An unset or empty value keeps the default; `0` disables idle reclaim.
 */
export function resolveSwarmIdleMs(value?: string): number {
  if (value === undefined || value.trim().length === 0) return DEFAULT_SWARM_IDLE_MS;
  const trimmed = value.trim();
  if (!/^\d+$/.test(trimmed))
    throw new SwarmError('invalid_config', 'PERI_SWARM_IDLE_MS must be a non-negative integer (milliseconds).');
  const idleMs = Number(trimmed);
  if (!Number.isSafeInteger(idleMs)) throw new SwarmError('invalid_config', 'PERI_SWARM_IDLE_MS is too large.');
  return idleMs;
}

/** Sweep cadence derived from the threshold: a quarter window, clamped to 250 ms…30 s. */
export function idleSweepIntervalMs(idleMs: number): number {
  if (idleMs <= 0) return 0;
  return Math.min(Math.max(Math.floor(idleMs / 4), 250), 30_000);
}

/** Create and verify the private root; returns the canonical path used by every sandbox. */
export function prepareSwarmRoot(root: string): string {
  mkdirSync(root, { recursive: true, mode: 0o700 });
  const entry = lstatSync(root);
  if (entry.isSymbolicLink() || !statSync(root).isDirectory())
    throw new SwarmError('invalid_config', `sandboxes root must be a real directory: ${root}`);
  if (statSync(root).mode & 0o077)
    throw new SwarmError('invalid_config', `sandboxes root must be private (0700): ${root}`);
  return realpathSync(root);
}

/** One logical environment mapped to a running sandbox instance. */
export interface SwarmSandboxEntry {
  readonly logicalEnvId: string;
  readonly sandboxId: string;
  readonly runId: string;
  readonly workspacePath: string;
  readonly mcpUrl: string;
  /** Inner MCP bearer token; memory only, never persisted or exposed over HTTP. */
  readonly innerToken: string;
  readonly instance: SandboxInstance;
  tasksBusy?: () => boolean;
  /** Last proxied request (or start) for this environment; drives idle reclaim. */
  lastUsedAt: Date;
}

/** A logical environment whose sandbox identity is allocated but not started. */
export type SwarmReservationState = 'reserved' | 'starting' | 'failed';

export interface SwarmReservation {
  readonly logicalEnvId: string;
  readonly sandboxId: string;
  readonly workspacePath: string;
  readonly lastRunId: string | null;
  state: SwarmReservationState;
  lastUsedAt: Date;
  lastError: { code: string; message: string } | null;
}

/** Externally visible lifecycle of one logical environment. */
export interface SwarmSandboxDescription {
  readonly logicalEnvId: string;
  readonly sandboxId: string;
  readonly state: SwarmReservationState | 'ready' | 'stopped';
  readonly runId: string | null;
  readonly workspacePath: string;
  readonly lastUsedAt: string;
  readonly lastError: { code: string; message: string } | null;
}

export interface SwarmManagerOptions {
  /** Deployment root; defaults to `defaultSwarmSandboxesRoot()`. */
  readonly root?: string;
  /** Test seam; defaults to `startSandbox()`. */
  readonly startSandbox?: (options: StartSandboxOptions) => Promise<SandboxInstance>;
  readonly now?: () => Date;
  /** Idle threshold in milliseconds; `0` disables reclaim. Defaults to 30 minutes. */
  readonly idleMs?: number;
}

export interface CloseSwarmSandboxResult {
  readonly found: boolean;
  readonly closed: boolean;
  readonly deletedData: boolean;
}

/** Outcome of one idle sweep; inFlight includes proxied requests and unfinished provider tasks. */
export interface SwarmIdleSweepResult {
  readonly reclaimed: readonly string[];
  readonly inFlight: readonly string[];
}

/**
 * Process-local registry: logical environment id → one started sandbox.
 *
 * `reserve()` allocates (or reuses) the sandbox identity without starting SRT;
 * `ensure()` singles-flights concurrent starts. Closing stops the instance and
 * keeps `<root>/<sandboxId>`; only `deleteData: true` removes persisted data.
 *
 * Idle reclaim uses the same close path. A running environment is reclaimed only
 * when it is `ready`, has no proxied MCP request in flight and has not been used
 * for `idleMs`; the binding (and the workspace directory) survives.
 */
export class SwarmManager {
  readonly root: string;
  readonly idleMs: number;
  private readonly startSandbox: (options: StartSandboxOptions) => Promise<SandboxInstance>;
  private readonly bindings: SwarmBindingsStore;
  private readonly now: () => Date;
  private readonly entries = new Map<string, SwarmSandboxEntry>();
  private readonly reservations = new Map<string, SwarmReservation>();
  private readonly starting = new Map<string, Promise<SwarmSandboxEntry>>();
  /** Proxied MCP requests currently being handled per logical environment. */
  private readonly inFlight = new Map<string, number>();
  /** Idle reclaim, explicit stop and delete serialize on the same workspace. */
  private readonly closing = new Map<string, Promise<CloseSwarmSandboxResult>>();
  /** File writes holding the deletion barrier of one logical environment. */
  private readonly writesInFlight = new Map<string, { count: number; waiters: Array<() => void> }>();
  private readonly seeding = new Map<string, Promise<unknown>>();
  private shuttingDown = false;
  /** 只有本进程刚发布、从未附着、启动或接受普通文件写入的目录可以补偿。 */
  private readonly abortableSeeds = new Map<string, SeedDirectoryId>();

  constructor(options: SwarmManagerOptions = {}) {
    this.root = prepareSwarmRoot(resolveSwarmSandboxesRoot(options.root));
    this.idleMs = options.idleMs ?? DEFAULT_SWARM_IDLE_MS;
    if (!Number.isSafeInteger(this.idleMs) || this.idleMs < 0)
      throw new SwarmError('invalid_config', 'idleMs must be a non-negative integer.');
    this.startSandbox = options.startSandbox ?? startSandbox;
    this.now = options.now ?? (() => new Date());
    this.bindings = new SwarmBindingsStore(this.root);
  }

  get(logicalEnvId: string): SwarmSandboxEntry | undefined {
    return this.entries.get(logicalEnvId);
  }

  reservation(logicalEnvId: string): SwarmReservation | undefined {
    return this.reservations.get(logicalEnvId);
  }

  binding(logicalEnvId: string): SwarmBinding | undefined {
    return this.bindings.get(logicalEnvId);
  }

  /** Whether a real MCP request may start this environment. */
  canStart(logicalEnvId: string): boolean {
    if (this.reservations.has(logicalEnvId) || this.starting.has(logicalEnvId)) return true;
    // 重启后必须重新核对持久快照及回执，不能用裸绑定启动。
    if (isSeedEnvironment(logicalEnvId)) return false;
    // A binding without a run id is a reservation that survived a restart; a
    // binding with a run id was started before and stays stopped (S7).
    return this.bindings.get(logicalEnvId)?.lastRunId === null;
  }

  /**
   * Mark the begin of a proxied MCP request.
   *
   * The environment clock restarts here, and the counter keeps idle reclaim away
   * until [`endRequest`] runs (also when the request fails or its body streams).
   */
  beginRequest(logicalEnvId: string): void {
    this.inFlight.set(logicalEnvId, (this.inFlight.get(logicalEnvId) ?? 0) + 1);
    this.touch(logicalEnvId);
  }

  /** Mark the end of a proxied MCP request; the idle window starts from here. */
  endRequest(logicalEnvId: string): void {
    const remaining = (this.inFlight.get(logicalEnvId) ?? 0) - 1;
    if (remaining > 0) this.inFlight.set(logicalEnvId, remaining);
    else this.inFlight.delete(logicalEnvId);
    this.touch(logicalEnvId);
  }

  /** Current number of proxied MCP requests for this environment. */
  inFlightCount(logicalEnvId: string): number {
    return this.inFlight.get(logicalEnvId) ?? 0;
  }

  /** Wait for pending close operations, including a delete queued behind idle reclaim. */
  async whenCloseSettled(logicalEnvId: string): Promise<void> {
    let pending = this.closing.get(logicalEnvId);
    while (pending !== undefined) {
      await pending.catch(() => undefined);
      pending = this.closing.get(logicalEnvId);
    }
  }

  /**
   * Reserve the environment against deletion while one file write runs.
   *
   * The count is incremented synchronously, so a concurrent `close` either sees
   * this write and waits for it, or already holds `closing` — then this acquire
   * waits for the close and the write re-checks its binding afterwards. A
   * delete that lost the race therefore waits instead of removing the workspace
   * under a running writer. The returned release is idempotent and wakes every
   * waiter once the last write settles.
   */
  async acquireWorkspaceWrite(logicalEnvId: string): Promise<() => void> {
    while (this.closing.has(logicalEnvId)) await this.whenCloseSettled(logicalEnvId);
    if (this.seeding.has(logicalEnvId)) throw seedUnavailable();
    this.abortableSeeds.delete(logicalEnvId);
    const existing = this.writesInFlight.get(logicalEnvId);
    const state = existing ?? { count: 0, waiters: [] as Array<() => void> };
    if (existing === undefined) this.writesInFlight.set(logicalEnvId, state);
    state.count += 1;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      state.count -= 1;
      if (state.count > 0) return;
      this.writesInFlight.delete(logicalEnvId);
      for (const waiter of state.waiters) waiter();
      state.waiters.length = 0;
    };
  }

  /** Resolve once no file write holds this environment, or when none is running. */
  private writesSettled(logicalEnvId: string): Promise<void> {
    const state = this.writesInFlight.get(logicalEnvId);
    if (state === undefined || state.count === 0) return Promise.resolve();
    return new Promise<void>((resolve) => state.waiters.push(resolve));
  }

  /**
   * Close every running environment that is `ready`, has no request in flight
   * and has been idle for at least `idleMs`. Workspace data and bindings stay.
   *
   * Returns the reclaimed ids, plus the ids past the threshold that were kept
   * because a proxied request or provider task was still in flight.
   */
  async sweepIdle(): Promise<SwarmIdleSweepResult> {
    if (this.idleMs <= 0) return { reclaimed: [], inFlight: [] };
    const now = this.now().getTime();
    const reclaimed: string[] = [];
    const inFlight: string[] = [];
    const pending: Promise<void>[] = [];
    for (const [logicalEnvId, entry] of [...this.entries]) {
      if (entry.instance.state !== 'ready' || this.closing.has(logicalEnvId)) continue;
      if (now - entry.lastUsedAt.getTime() < this.idleMs) continue;
      if ((this.inFlight.get(logicalEnvId) ?? 0) > 0 || entry.tasksBusy?.()) {
        inFlight.push(logicalEnvId);
        continue;
      }
      pending.push(
        this.reclaim(logicalEnvId).then((closed) => {
          if (closed) reclaimed.push(logicalEnvId);
        }),
      );
    }
    await Promise.all(pending);
    return { reclaimed, inFlight };
  }

  /** 已发布的 seeded workspace 丢失时不允许普通文件 writer 重建。 */
  verifySeedWorkspace(logicalEnvId: string): void {
    if (!isSeedEnvironment(logicalEnvId) || this.describe(logicalEnvId) === undefined) return;
    try {
      readSeedReceipt(this.root, deriveSandboxId(logicalEnvId), logicalEnvId);
    } catch {
      throw seedUnavailable();
    }
  }

  /** External state for `GET`/`POST`; `undefined` means "no such environment". */
  describe(logicalEnvId: string): SwarmSandboxDescription | undefined {
    const entry = this.entries.get(logicalEnvId);
    if (entry !== undefined) {
      return {
        logicalEnvId,
        sandboxId: entry.sandboxId,
        state: 'ready',
        runId: entry.runId,
        workspacePath: entry.workspacePath,
        lastUsedAt: entry.lastUsedAt.toISOString(),
        lastError: null,
      };
    }
    const reservation = this.reservations.get(logicalEnvId);
    if (reservation !== undefined) {
      return {
        logicalEnvId,
        sandboxId: reservation.sandboxId,
        state: reservation.state,
        runId: reservation.lastRunId,
        workspacePath: reservation.workspacePath,
        lastUsedAt: reservation.lastUsedAt.toISOString(),
        lastError: reservation.lastError,
      };
    }
    const binding = this.bindings.get(logicalEnvId);
    if (binding === undefined) return undefined;
    return {
      logicalEnvId,
      sandboxId: binding.sandboxId,
      state: binding.lastRunId === null ? 'reserved' : 'stopped',
      runId: binding.lastRunId,
      workspacePath: binding.workspacePath,
      lastUsedAt: binding.lastUsedAt,
      lastError: null,
    };
  }

  /** 只通过校验回执的窄入口操作预置沙箱；不启动 SRT。 */
  async seed(
    logicalEnvId: string,
    request: SeedRequest,
  ): Promise<(SeedReceipt & { workspacePath: string }) | undefined> {
    assertLogicalEnvId(logicalEnvId);
    if (
      this.shuttingDown ||
      !isSeedEnvironment(logicalEnvId) ||
      this.seeding.has(logicalEnvId) ||
      this.closing.has(logicalEnvId)
    )
      throw seedUnavailable();
    const operation = this.seedUnderGuard(logicalEnvId, request);
    this.seeding.set(logicalEnvId, operation);
    try {
      return await operation;
    } finally {
      this.seeding.delete(logicalEnvId);
    }
  }

  private async seedUnderGuard(
    logicalEnvId: string,
    request: SeedRequest,
  ): Promise<(SeedReceipt & { workspacePath: string }) | undefined> {
    const sandboxId = deriveSandboxId(logicalEnvId);
    const root = join(this.root, sandboxId);
    const workspacePath = join(root, 'workspace');
    const binding = this.bindings.get(logicalEnvId);
    const current = this.describe(logicalEnvId);
    if (
      (current !== undefined && (current.sandboxId !== sandboxId || current.workspacePath !== workspacePath)) ||
      (request.mode !== 'create' && request.sandboxId !== sandboxId)
    )
      throw seedUnavailable();

    const onDisk = lstatSync(root, { throwIfNoEntry: false, bigint: true });
    let receipt: SeedReceipt;
    let published: SeedDirectoryId | undefined;
    if (request.mode === 'create' && onDisk === undefined && current === undefined) {
      const result = await publishSeed(this.root, sandboxId, logicalEnvId, request);
      receipt = result.receipt;
      published = result.identity;
    } else {
      receipt = readSeedReceipt(this.root, sandboxId, logicalEnvId);
    }
    if (receipt.seedSha256 !== request.seedSha256) throw seedUnavailable();

    if (request.mode === 'abort') {
      const owned = this.abortableSeeds.get(logicalEnvId);
      if (
        owned === undefined ||
        onDisk?.dev !== owned.dev ||
        onDisk.ino !== owned.ino ||
        this.entries.has(logicalEnvId) ||
        this.starting.has(logicalEnvId) ||
        this.inFlightCount(logicalEnvId) !== 0 ||
        this.writesInFlight.has(logicalEnvId) ||
        current?.state !== 'reserved' ||
        binding?.lastRunId !== null ||
        lstatSync(join(root, 'home'), { throwIfNoEntry: false }) !== undefined ||
        lstatSync(join(root, '.lock'), { throwIfNoEntry: false }) !== undefined
      )
        throw seedUnavailable();
      // 持有 seed guard；先持久删除路由，验证过的 inode 才能被移除。
      await this.bindings.forget(logicalEnvId);
      this.reservations.delete(logicalEnvId);
      this.removeOwnedSeed(logicalEnvId, root, owned);
      return undefined;
    }

    if (
      request.mode === 'create' &&
      (receipt.fileCount !== request.fileCount ||
        receipt.totalBytes !== request.totalBytes ||
        (current !== undefined && (current.state !== 'reserved' || current.runId !== null)) ||
        lstatSync(join(root, 'home'), { throwIfNoEntry: false }) !== undefined ||
        lstatSync(join(root, '.lock'), { throwIfNoEntry: false }) !== undefined)
    )
      throw seedUnavailable();
    if (request.mode === 'attach') this.abortableSeeds.delete(logicalEnvId);
    if (!this.entries.has(logicalEnvId) && !this.starting.has(logicalEnvId)) {
      const lastUsedAt = this.now();
      const lastRunId = binding?.lastRunId ?? null;
      try {
        await this.bindings.record(logicalEnvId, {
          sandboxId,
          workspacePath,
          lastRunId,
          lastUsedAt: lastUsedAt.toISOString(),
        });
      } catch (error) {
        // 只补偿本次发布；已存在的回执目录不能因一次路由写失败而删除。
        if (published !== undefined) this.removeOwnedSeed(logicalEnvId, root, published);
        throw error;
      }
      if (published !== undefined) this.abortableSeeds.set(logicalEnvId, published);
      this.reservations.set(logicalEnvId, {
        logicalEnvId,
        sandboxId,
        workspacePath,
        lastRunId,
        state: 'reserved',
        lastUsedAt,
        lastError: null,
      });
    }
    return { ...receipt, workspacePath };
  }

  private removeOwnedSeed(logicalEnvId: string, root: string, owned: SeedDirectoryId): void {
    this.abortableSeeds.delete(logicalEnvId);
    const latest = lstatSync(root, { throwIfNoEntry: false, bigint: true });
    if (latest === undefined) return;
    if (
      !latest.isDirectory() ||
      latest.dev !== owned.dev ||
      latest.ino !== owned.ino ||
      lstatSync(join(root, 'home'), { throwIfNoEntry: false }) !== undefined ||
      lstatSync(join(root, '.lock'), { throwIfNoEntry: false }) !== undefined
    )
      throw seedUnavailable();
    rmSync(root, { recursive: true });
  }

  /**
   * Allocate (or reuse) the sandbox identity for a logical environment.
   *
   * No process is started and no sandbox directory is created: the first real
   * MCP request calls [`ensure`] and starts SRT then.
   */
  async reserve(logicalEnvId: string): Promise<SwarmSandboxDescription> {
    assertLogicalEnvId(logicalEnvId);
    if (isSeedEnvironment(logicalEnvId)) throw seedUnavailable();
    await this.whenCloseSettled(logicalEnvId);
    const described = this.describe(logicalEnvId);
    if (
      described !== undefined &&
      (described.state === 'reserved' || described.state === 'starting' || described.state === 'ready')
    )
      return described;
    if (this.starting.has(logicalEnvId)) {
      const pending = this.starting.get(logicalEnvId);
      if (pending !== undefined) {
        await pending.catch(() => undefined);
        const settled = this.describe(logicalEnvId);
        if (settled !== undefined) return settled;
      }
    }
    const reservation = this.reservations.get(logicalEnvId) ?? this.newReservation(logicalEnvId);
    reservation.state = 'reserved';
    reservation.lastError = null;
    reservation.lastUsedAt = this.now();
    this.reservations.set(logicalEnvId, reservation);
    await this.bindings.record(logicalEnvId, {
      sandboxId: reservation.sandboxId,
      workspacePath: reservation.workspacePath,
      lastRunId: reservation.lastRunId,
      lastUsedAt: reservation.lastUsedAt.toISOString(),
    });
    const view = this.describe(logicalEnvId);
    if (view === undefined) throw new SwarmError('invalid_config', 'sandbox reservation was not recorded.');
    return view;
  }

  async ensure(logicalEnvId: string): Promise<SwarmSandboxEntry> {
    assertLogicalEnvId(logicalEnvId);
    // An in-progress idle reclaim must finish first: its close deletes the
    // entry, and starting on top of it would race the same workspace. Only
    // await when one exists, so `ensure()` still flips `reserved → starting`
    // synchronously for a fresh environment.
    if (this.closing.has(logicalEnvId)) await this.whenCloseSettled(logicalEnvId);
    const existing = this.entries.get(logicalEnvId);
    if (this.seeding.has(logicalEnvId)) throw seedUnavailable();
    if (isSeedEnvironment(logicalEnvId)) {
      if (existing === undefined && !this.canStart(logicalEnvId)) throw seedUnavailable();
      this.abortableSeeds.delete(logicalEnvId);
      // 不允许 startSandbox 在丢失卷或回执后创建一个空目录代替原 workspace。
      this.verifySeedWorkspace(logicalEnvId);
    }
    if (existing !== undefined && existing.instance.state === 'ready') {
      await this.persist(existing, this.now());
      return existing;
    }
    const pending = this.starting.get(logicalEnvId);
    if (pending !== undefined) return await pending;
    const task = this.startEntry(logicalEnvId);
    this.starting.set(logicalEnvId, task);
    try {
      return await task;
    } finally {
      if (this.starting.get(logicalEnvId) === task) this.starting.delete(logicalEnvId);
    }
  }

  async close(logicalEnvId: string, options: { deleteData?: boolean } = {}): Promise<CloseSwarmSandboxResult> {
    assertLogicalEnvId(logicalEnvId);
    if (isSeedEnvironment(logicalEnvId)) {
      if (this.seeding.has(logicalEnvId) || options.deleteData === true) throw seedUnavailable();
      this.abortableSeeds.delete(logicalEnvId);
    }
    return await this.scheduleClose(logicalEnvId, options);
  }

  /** Check start eligibility after a possibly slow cold request body or overlapping deletion. */
  async ensureForRequest(logicalEnvId: string): Promise<SwarmSandboxEntry | undefined> {
    if (this.closing.has(logicalEnvId)) await this.whenCloseSettled(logicalEnvId);
    if (!this.get(logicalEnvId) && !this.canStart(logicalEnvId)) return undefined;
    return this.ensure(logicalEnvId);
  }

  private async scheduleClose(
    logicalEnvId: string,
    options: { deleteData?: boolean; idle?: boolean },
  ): Promise<CloseSwarmSandboxResult> {
    const previous = this.closing.get(logicalEnvId);
    const operation = (async () => {
      if (previous) await previous.catch(() => undefined);
      const result = await this.closeEntry(logicalEnvId, options);
      const binding = this.bindings.get(logicalEnvId);
      if (options.idle && result.closed && binding) {
        this.reservations.set(logicalEnvId, {
          logicalEnvId,
          ...binding,
          state: 'reserved',
          lastUsedAt: new Date(binding.lastUsedAt),
          lastError: null,
        });
      }
      return result;
    })();
    this.closing.set(logicalEnvId, operation);
    try {
      return await operation;
    } finally {
      if (this.closing.get(logicalEnvId) === operation) this.closing.delete(logicalEnvId);
    }
  }

  private async closeEntry(logicalEnvId: string, options: { deleteData?: boolean }): Promise<CloseSwarmSandboxResult> {
    assertLogicalEnvId(logicalEnvId);
    const pending = this.starting.get(logicalEnvId);
    if (pending !== undefined) await pending.catch(() => undefined);
    // A file write holds a lease from `acquireWorkspaceWrite`. Removing the
    // directory under it would let the write child re-create the workspace
    // after the delete, so wait for the writes (bounded by their own timeout)
    // before touching the instance, the directory or the bindings.
    await this.writesSettled(logicalEnvId);
    const entry = this.entries.get(logicalEnvId);
    const binding = this.bindings.get(logicalEnvId);
    const reservation = this.reservations.get(logicalEnvId);
    if (entry === undefined && binding === undefined && reservation === undefined)
      return { found: false, closed: false, deletedData: false };
    const deleteData = options.deleteData === true;
    if (entry !== undefined) {
      await entry.instance.close({ deleteData });
      this.entries.delete(logicalEnvId);
    } else if (deleteData) {
      // A reservation never started SRT, but a failed start or a previous run
      // may have left `<root>/<sandboxId>` behind.
      const sandboxId = reservation?.sandboxId ?? binding?.sandboxId;
      if (sandboxId !== undefined) rmSync(join(this.root, sandboxId), { recursive: true, force: true });
    }
    this.reservations.delete(logicalEnvId);
    if (deleteData) {
      await this.bindings.forget(logicalEnvId);
    } else if (binding !== undefined) {
      await this.bindings.record(logicalEnvId, { ...binding, lastUsedAt: this.now().toISOString() });
    }
    return { found: true, closed: entry !== undefined, deletedData: deleteData };
  }

  stopAcceptingSeeds(): void {
    this.shuttingDown = true;
  }

  /** Stop every running instance without deleting persisted workspaces. */
  async closeAll(): Promise<void> {
    this.stopAcceptingSeeds();
    await Promise.allSettled([...this.seeding.values()]);
    await Promise.allSettled([...this.closing.values()]);
    await Promise.allSettled([...this.starting.values()]);
    const failures: unknown[] = [];
    for (const [logicalEnvId, entry] of [...this.entries]) {
      try {
        await this.writesSettled(logicalEnvId);
        await entry.instance.close({ deleteData: false });
        this.entries.delete(logicalEnvId);
      } catch (error) {
        failures.push(error);
      }
    }
    this.reservations.clear();
    if (failures.length > 0) throw new AggregateError(failures, 'some swarm sandboxes did not close');
  }

  /** Restart the idle window of a running environment (no-op for reserved/stopped). */
  private touch(logicalEnvId: string): void {
    const entry = this.entries.get(logicalEnvId);
    if (entry !== undefined) entry.lastUsedAt = this.now();
  }

  /** Close one idle environment without deleting data; failures stay local to this sweep. */
  private async reclaim(logicalEnvId: string): Promise<boolean> {
    const lastUsedAt = this.entries.get(logicalEnvId)?.lastUsedAt.toISOString();
    try {
      const { closed } = await this.scheduleClose(logicalEnvId, { idle: true });
      console.log(
        JSON.stringify({ event: 'swarm_sandbox_reclaimed', logicalEnvId, closed, idleMs: this.idleMs, lastUsedAt }),
      );
      return closed;
    } catch (error) {
      console.error('swarm idle reclaim failed', logicalEnvId, error);
      return false;
    }
  }

  private newReservation(logicalEnvId: string): SwarmReservation {
    const stored = this.bindings.get(logicalEnvId);
    const sandboxId = stored?.sandboxId ?? deriveSandboxId(logicalEnvId);
    return {
      logicalEnvId,
      sandboxId,
      workspacePath: stored?.workspacePath ?? join(this.root, sandboxId, 'workspace'),
      lastRunId: null,
      state: 'reserved',
      lastUsedAt: this.now(),
      lastError: null,
    };
  }

  private async startEntry(logicalEnvId: string): Promise<SwarmSandboxEntry> {
    const previous = this.entries.get(logicalEnvId);
    if (previous !== undefined) {
      await previous.instance.close({ deleteData: false });
      this.entries.delete(logicalEnvId);
    }
    const reservation = this.reservations.get(logicalEnvId) ?? this.newReservation(logicalEnvId);
    this.reservations.set(logicalEnvId, reservation);
    reservation.state = 'starting';
    reservation.lastError = null;
    const sandboxId = reservation.sandboxId;
    let instance: SandboxInstance;
    try {
      instance = await this.startSandbox({
        sandboxId,
        sandboxesRoot: this.root,
        // macOS sandbox-exec needs search permission on the peri binary's
        // parent; the shared policy keeps that scope opt-in per caller.
        allowPeriBinaryDirectory: true,
      });
    } catch (error) {
      reservation.state = 'failed';
      reservation.lastError = {
        code: error instanceof SandboxError ? error.code : 'start_failed',
        message: error instanceof Error ? error.message : 'sandbox start failed',
      };
      throw error;
    }
    const entry: SwarmSandboxEntry = {
      logicalEnvId,
      sandboxId,
      runId: instance.runId,
      workspacePath: instance.workspacePath,
      mcpUrl: instance.mcpUrl,
      innerToken: instance.token,
      instance,
      lastUsedAt: this.now(),
    };
    if (this.idleMs > 0)
      entry.tasksBusy = instance.watchTaskActivity?.(() => {
        entry.lastUsedAt = this.now();
      });
    this.entries.set(logicalEnvId, entry);
    try {
      await this.persist(entry, entry.lastUsedAt);
    } catch (error) {
      this.entries.delete(logicalEnvId);
      reservation.state = 'failed';
      reservation.lastError = {
        code: error instanceof SwarmError ? error.code : 'bindings_invalid',
        message: error instanceof Error ? error.message : 'cannot record the sandbox binding',
      };
      this.reservations.set(logicalEnvId, reservation);
      await instance.close({ deleteData: false }).catch(() => undefined);
      throw error;
    }
    this.reservations.delete(logicalEnvId);
    return entry;
  }

  private persist(entry: SwarmSandboxEntry, lastUsedAt: Date): Promise<void> {
    return this.bindings.record(entry.logicalEnvId, {
      sandboxId: entry.sandboxId,
      workspacePath: entry.workspacePath,
      lastRunId: entry.runId,
      lastUsedAt: lastUsedAt.toISOString(),
    });
  }
}
