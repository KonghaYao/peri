/**
 * Dedicated vault runtime state machine.
 *
 * The runtime owns only non-secret state: environment ids, generations,
 * fences, one-time permits and operation status. Credential values exist for
 * the duration of one `start` call (from the framed request body to the
 * provider's in-memory env map) and are never stored on the environment,
 * operation, permit, or on disk.
 */
import { randomBytes } from 'node:crypto';
import { join } from 'node:path';
import { assertStopped, requireVaultBootProof, type VaultBootProof } from './boot-proof.js';
import { deriveSandboxId } from '../instance/options.js';
import { startSandbox } from '../instance/start.js';
import type { VaultScopes } from '../runtime/provider.js';
import {
  SandboxError,
  type SandboxInstance,
  type SandboxProviderKind,
  type StartSandboxOptions,
} from '../instance/types.js';
import { DEFAULT_SWARM_IDLE_MS, prepareSwarmRoot } from '../swarm/manager.js';
import { OPERATION_ID, SESSION_ID, VAULT_ENV_ID, type VaultReservation, VaultReservations } from './reservations.js';
import { VAULT_HOLD_RENEW_AFTER_MS, VaultRunActivity } from './run-activity.js';
import {
  buildCredentialEnv,
  compileVaultPlan,
  decodeVaultFrame,
  MAX_VAULT_CREDENTIALS,
  validateCompiledVaultPlan,
  type CompiledVaultPlan,
  type VaultDeployment,
  type VaultPlanRequest,
  wipeVaultBytes,
} from './credentials.js';
import { checkedPlan, fail } from './runtime-errors.js';
import type {
  VaultCloseInput, VaultFenceInput, VaultHoldInput, VaultPrepareInput, VaultReconcileInput,
  VaultReservationIdentity, VaultReserveInput,
} from './runtime-input.js';
import { VaultOperations, type VaultOperation as Operation } from './runtime-operations.js';
import type { VaultEnvironmentView, VaultHoldView, VaultOperationView, VaultStopView } from './runtime-view.js';
import { ensureSrtVaultPatch, type SrtVaultStatus } from './srt-patch.js';

export { VaultRuntimeError } from './runtime-errors.js';
export type {
  VaultCloseInput, VaultFenceInput, VaultHoldInput, VaultPrepareInput, VaultReconcileInput, VaultReserveInput,
} from './runtime-input.js';

export const DEFAULT_VAULT_PERMIT_TTL_MS = 30_000;

export type VaultEnvState = 'reserved' | 'starting' | 'ready' | 'stopping' | 'stop_failed' | 'failed' | 'closed';
export type VaultOperationState = Exclude<VaultEnvState, 'reserved'> | 'prepared' | 'expired';

export interface VaultRuntimeOptions {
  readonly root: string;
  readonly deployment: VaultDeployment;
  readonly srt: SrtVaultStatus;
  readonly provider: { readonly kind: SandboxProviderKind; readonly supported: boolean; readonly bootProof?: VaultBootProof; readonly scopes?: VaultScopes };
  /** Test seam; defaults to `startSandbox()`. */
  readonly startSandbox?: (options: StartSandboxOptions) => Promise<SandboxInstance>;
  readonly now?: () => Date;
  readonly permitTtlMs?: number;
  readonly idleMs?: number;
  readonly bootId?: string;
}

interface Permit {
  readonly permitId: string;
  readonly operationId: string;
  readonly logicalEnvId: string;
  readonly sandboxId: string;
  readonly sessionId: string;
  readonly rootId: string;
  readonly generation: number;
  readonly fenceEpoch: number;
  readonly bootId: string;
  readonly issuedAt: number;
  readonly expiresAt: number;
  readonly plan: CompiledVaultPlan;
}

interface VaultEnvironment extends VaultReservation {
  readonly sandboxId: string;
  readonly workspacePath: string;
  state: VaultEnvState;
  lastFencedEpoch?: number;
  /** 当前 boot 对本代预留的快照计划绑定，不写入预留文件。 */
  plan?: CompiledVaultPlan;
  operation?: Operation;
  activity?: VaultRunActivity;
  startCleanupUnconfirmed?: boolean;
}

function assertMatchingPlan(expected: CompiledVaultPlan | undefined, plan: CompiledVaultPlan): void {
  if (expected === undefined)
    fail(409, 'vault_operation_conflict', 'no compiled plan is bound to this reservation generation.');
  const sameMembers = (left: readonly string[], right: readonly string[]) => {
    const members = new Set(right);
    return left.length === members.size && left.every((entry) => members.has(entry));
  };
  if (
    !sameMembers(expected.hosts, plan.hosts) ||
    !sameMembers(expected.allowedDomains, plan.allowedDomains) ||
    expected.credentials.length !== plan.credentials.length ||
    expected.credentials.some(({ name, injectHosts }) => {
      const credential = plan.credentials.find((entry) => entry.name === name);
      return credential === undefined || !sameMembers(injectHosts, credential.injectHosts);
    })
  )
    fail(409, 'vault_operation_conflict', 'compiled plan does not match the reservation generation.');
}

function requireReconcileIdentity(input: VaultReconcileInput): VaultReservationIdentity {
  const { operationId, sessionId, rootId, sandboxId, workspacePath } = input;
  if (
    operationId === undefined ||
    sessionId === undefined ||
    rootId === undefined ||
    sandboxId === undefined ||
    workspacePath === undefined
  )
    fail(409, 'vault_operation_conflict', 'authoritative reservation identity is required.');
  return { operationId, sessionId, rootId };
}

function assertEnvId(value: string): string {
  if (typeof value !== 'string' || !VAULT_ENV_ID.test(value))
    fail(422, 'vault_plan_invalid', 'logicalEnvId must be a dedicated env_vlt_ id.');
  return value;
}

function assertGeneration(value: number): number {
  if (!Number.isSafeInteger(value) || value < 1)
    fail(422, 'vault_plan_invalid', 'generation must be a positive integer.');
  return value;
}

function assertEpoch(value: number): number {
  if (!Number.isSafeInteger(value) || value < 0)
    fail(422, 'vault_plan_invalid', 'fenceEpoch must be a non-negative integer.');
  return value;
}

function assertOperationId(value: string): string {
  if (typeof value !== 'string' || !OPERATION_ID.test(value))
    fail(422, 'vault_plan_invalid', 'operationId is invalid.');
  return value;
}

function assertSessionId(value: string, field: string): string {
  if (typeof value !== 'string' || !SESSION_ID.test(value)) fail(422, 'vault_plan_invalid', `${field} is invalid.`);
  return value;
}

function mapStartFailure(error: unknown): string {
  if (error instanceof SandboxError) {
    switch (error.code) {
      case 'vault_plan_invalid':
      case 'vault_provider_unsupported':
      case 'vault_patch_missing':
      case 'vault_patch_mismatch':
      case 'credential_unavailable':
        return error.code;
      default:
        return 'start_failed';
    }
  }
  return 'start_failed';
}

export class VaultRuntime {
  readonly root: string;
  private currentBootId: string;
  private readonly deployment: VaultDeployment;
  private readonly provider: VaultRuntimeOptions['provider'];
  private previousBootStopped = false;
  private readonly starter: (options: StartSandboxOptions) => Promise<SandboxInstance>;
  private readonly now: () => Date;
  private readonly permitTtlMs: number;
  private readonly idleMs: number;
  private readonly reservationStore: VaultReservations;
  private readonly environments = new Map<string, VaultEnvironment>();
  private readonly reservations = new Map<string, VaultEnvironment>();
  private readonly activeSandboxes = new Map<string, VaultEnvironment>();
  private readonly permits = new Map<string, Permit>();
  private readonly operations = new VaultOperations();
  private readonly starting = new Map<string, Promise<VaultOperationView>>();
  private readonly stopping = new Map<string, Promise<VaultStopView>>();
  private readonly srt: SrtVaultStatus;
  private currentFenceEpoch = 0;
  private shuttingDown = false;

  constructor(options: VaultRuntimeOptions) {
    this.root = prepareSwarmRoot(options.root);
    this.deployment = {
      allowedDomains: [...options.deployment.allowedDomains],
      credentialHosts: [...options.deployment.credentialHosts],
    };
    this.srt = options.srt;
    this.provider = options.provider;
    this.starter = options.startSandbox ?? startSandbox;
    this.now = options.now ?? (() => new Date(performance.timeOrigin + performance.now()));
    this.idleMs = options.idleMs ?? DEFAULT_SWARM_IDLE_MS;
    if (!Number.isSafeInteger(this.idleMs) || this.idleMs < 0)
      fail(500, 'vault_unavailable', 'vault idle timeout must be a non-negative integer.');
    const ttl = options.permitTtlMs ?? DEFAULT_VAULT_PERMIT_TTL_MS;
    if (!Number.isSafeInteger(ttl) || ttl < 1 || ttl > DEFAULT_VAULT_PERMIT_TTL_MS)
      fail(500, 'vault_unavailable', `vault permits must live at most ${DEFAULT_VAULT_PERMIT_TTL_MS} ms.`);
    this.permitTtlMs = ttl;
    this.currentBootId = options.bootId ?? `boot_${randomBytes(16).toString('hex')}`;
    this.reservationStore = new VaultReservations(this.root);
    for (const reservation of this.reservationStore.values()) this.restoreReservation(reservation);
  }

  get bootConfirmed(): boolean {
    try {
      this.provider.scopes?.assertCurrent?.();
    } catch {
      return false;
    }
    if (this.previousBootStopped) return true;
    if (!this.provider.supported || this.shuttingDown ||
        this.provider.bootProof?.(this.root, this.reservationStore) !== true) return false;
    // 旧 boot 的范围必须全部收敛；不能只开放已通过的预留或其他环境的新预留。
    try {
      for (const environment of this.environments.values()) this.assertStopped(environment);
    } catch {
      return false;
    }
    for (const environment of this.environments.values()) {
      environment.state = environment.reservationState === 'closed' ? 'closed' : 'reserved';
    }
    this.previousBootStopped = true;
    return true;
  }

  get bootId(): string {
    return this.currentBootId;
  }

  get fenceEpoch(): number {
    return this.currentFenceEpoch;
  }

  get srtStatus(): SrtVaultStatus {
    return this.srt;
  }

  get providerKind(): SandboxProviderKind {
    return this.provider.kind;
  }

  get providerSupported(): boolean {
    return this.provider.supported;
  }

  get available(): boolean {
    return !this.shuttingDown && this.bootConfirmed && this.srt.available && this.provider.supported;
  }

  /** Metadata-only plan compilation; never starts SRT. */
  validate(request: VaultPlanRequest): CompiledVaultPlan {
    return checkedPlan(() => compileVaultPlan(request, this.deployment));
  }

  /** 预留和启动使用不同的 operationId；活动预留不能被同一 operationId 覆盖。 */
  reserve(input: VaultReserveInput): VaultEnvironmentView {
    this.assertAccepting();
    this.assertEpoch(input.bootId, this.currentFenceEpoch);
    const logicalEnvId = assertEnvId(input.logicalEnvId);
    const generation = assertGeneration(input.generation);
    const operationId = assertOperationId(input.operationId);
    const sessionId = assertSessionId(input.sessionId, 'sessionId');
    const rootId = assertSessionId(input.rootId, 'rootId');
    const reservation = this.reservations.get(operationId);
    if (reservation?.logicalEnvId === logicalEnvId) {
      this.assertReservationIdentity(reservation, input);
      if (generation > reservation.generation)
        fail(409, 'vault_generation_stale', 'reserve replay cannot advance the environment generation.');
      return this.environmentView(reservation);
    }
    if (reservation !== undefined || this.operations.has(operationId))
      fail(409, 'vault_operation_conflict', 'operationId already belongs to another operation.');
    this.operations.assertCapacity();
    if (this.environments.has(logicalEnvId) || this.findOpenReservation(sessionId) !== undefined)
      fail(409, 'vault_operation_conflict', 'session or environment already has a reservation.');
    const environment = this.reservationEnvironment({
      logicalEnvId,
      operationId,
      sessionId,
      rootId,
      generation,
      reservationState: 'live',
    });
    assertStopped(environment.workspacePath, true, this.provider.scopes);
    this.writeReservation(environment);
    this.environments.set(logicalEnvId, environment);
    this.reservations.set(operationId, environment);
    this.operations.recordReservation();
    return this.environmentView(environment);
  }

  /** Bind one operation to the runtime identifiers and issue a one-time permit. */
  prepare(input: VaultPrepareInput) {
    this.assertAccepting();
    const logicalEnvId = assertEnvId(input.logicalEnvId);
    const generation = assertGeneration(input.generation);
    const operationId = assertOperationId(input.operationId);
    assertSessionId(input.sessionId, 'sessionId');
    assertSessionId(input.rootId, 'rootId');
    if (input.bootId !== this.bootId) fail(409, 'vault_boot_mismatch', 'bootId does not belong to this runtime.');
    const recorded = this.operations.get(operationId);
    if (recorded === undefined && !this.reservations.has(operationId)) this.operations.assertCapacity();
    const environment = this.requireEnvironment(logicalEnvId);
    this.assertReservationIdentity(environment, {
      sessionId: input.sessionId,
      rootId: input.rootId,
      sandboxId: input.sandboxId,
    });
    if (recorded !== undefined) {
      if (recorded.logicalEnvId !== logicalEnvId || recorded.generation !== generation || recorded.fenceEpoch !== input.fenceEpoch)
        fail(409, 'vault_operation_conflict', 'operationId was already used.');
      if (environment.plan !== undefined && environment.generation === generation) {
        const plan = checkedPlan(() => validateCompiledVaultPlan(input.plan, this.deployment));
        assertMatchingPlan(environment.plan, plan);
      }
      this.expirePermit(environment);
      this.refreshRun(environment);
      return this.operationView(recorded, true);
    }
    this.assertEpoch(input.bootId, input.fenceEpoch);
    if (generation !== environment.generation)
      fail(409, 'vault_generation_stale', 'generation does not match the reserved environment.');
    if (environment.reservationState !== 'live')
      fail(409, 'vault_operation_conflict', 'environment reservation is not live.');
    if (this.reservations.has(operationId))
      fail(409, 'vault_operation_conflict', 'operationId is reserved for a workspace.');
    this.assertCanChangeGeneration(environment);
    this.assertStopped(environment);
    const plan = checkedPlan(() => validateCompiledVaultPlan(input.plan, this.deployment));
    assertMatchingPlan(environment.plan, plan);
    const issuedAt = this.now().getTime();
    const permit: Permit = {
      permitId: `permit_${randomBytes(16).toString('hex')}`,
      operationId,
      logicalEnvId,
      sandboxId: environment.sandboxId,
      sessionId: input.sessionId,
      rootId: input.rootId,
      generation,
      fenceEpoch: input.fenceEpoch,
      bootId: this.bootId,
      issuedAt,
      expiresAt: issuedAt + this.permitTtlMs,
      plan,
    };
    this.revokePermit(environment);
    const operation: Operation = {
      operationId,
      logicalEnvId,
      generation,
      fenceEpoch: input.fenceEpoch,
      state: 'prepared',
      runId: null,
      consumed: false,
    };
    this.operations.record(operation);
    this.permits.set(logicalEnvId, permit);
    environment.operation = operation;
    return this.prepareView(permit);
  }

  /**
   * Start the dedicated sandbox with the owner-provided material.
   *
   * A replayed operation returns its status and never consumes or re-sends a
   * value. A stale permit, epoch or generation is refused before any value is
   * decoded.
   */
  async start(input: {
    readonly logicalEnvId: string;
    readonly permitId: string;
    readonly operationId: string;
    readonly generation: number;
    readonly frame: Uint8Array;
  }): Promise<VaultOperationView> {
    try {
      this.assertAccepting();
      const operation = this.operations.get(assertOperationId(input.operationId));
      const generation = assertGeneration(input.generation);
      if (operation === undefined && !this.reservations.has(input.operationId)) this.operations.assertCapacity();
      const environment = this.requireEnvironment(input.logicalEnvId);
      if (operation === undefined) fail(409, 'vault_permit_invalid', 'permit is missing, already used, or revoked.');
      if (operation.logicalEnvId !== environment.logicalEnvId)
        fail(409, 'vault_operation_conflict', 'operationId already belongs to another environment.');
      if (operation.consumed) {
        if (operation.generation !== generation) fail(409, 'vault_generation_stale', 'operation generation is stale.');
        this.refreshRun(environment);
        return this.operationView(operation, true);
      }
      const permit = this.consumePermit(environment, operation, input.permitId, generation);
      const pending = Promise.resolve()
        .then(() => this.launch(environment, operation, permit, input.frame))
        .finally(() => this.starting.delete(environment.logicalEnvId));
      this.starting.set(environment.logicalEnvId, pending);
      return await pending;
    } finally {
      wipeVaultBytes(input.frame);
    }
  }

  private consumePermit(
    environment: VaultEnvironment,
    operation: Operation | undefined,
    permitId: string,
    generation: number,
  ): Permit {
    const permit = this.permits.get(environment.logicalEnvId);
    if (operation?.state === 'expired') fail(410, 'vault_permit_expired', 'permit expired before start.');
    if (
      operation?.state !== 'prepared' ||
      permit === undefined ||
      permit.permitId !== permitId ||
      permit.operationId !== operation.operationId ||
      environment.reservationState !== 'live' ||
      environment.operation !== operation
    )
      fail(409, 'vault_permit_invalid', 'permit is missing, already used, or revoked.');
    this.assertEpoch(permit.bootId, permit.fenceEpoch);
    if (permit.generation !== generation || environment.generation !== generation)
      fail(409, 'vault_generation_stale', 'permit generation is stale.');
    if (this.now().getTime() >= permit.expiresAt) {
      this.permits.delete(environment.logicalEnvId);
      operation.state = 'expired';
      fail(410, 'vault_permit_expired', 'permit expired before start.');
    }
    if (!this.srt.available)
      fail(
        503,
        this.srt.reason === 'patch_mismatch' ? 'vault_patch_mismatch' : 'vault_patch_missing',
        'reviewed SRT vault patch is not available.',
      );
    this.permits.delete(environment.logicalEnvId);
    operation.consumed = true;
    operation.state = environment.state = 'starting';
    return permit;
  }

  private async launch(
    environment: VaultEnvironment,
    operation: Operation,
    permit: Permit,
    frame: Uint8Array,
  ): Promise<VaultOperationView> {
    if (environment.state === 'stopping') return this.operationView(operation);
    try {
      ensureSrtVaultPatch();
    } catch (error) {
      operation.state = environment.state = 'failed';
      const code = error instanceof SandboxError ? error.code : 'vault_patch_missing';
      fail(503, code, 'reviewed SRT vault patch is not available.');
    }
    const { credentials, allowedDomains } = permit.plan;
    const credentialEnv = this.decodeStartFrame(environment, operation, permit, frame);
    let instance: SandboxInstance;
    try {
      instance = await this.starter({
        sandboxId: permit.sandboxId,
        sandboxesRoot: this.root,
        allowPeriBinaryDirectory: true,
        vault: { credentials, allowedDomains, credentialEnv },
      });
    } catch (error) {
      environment.startCleanupUnconfirmed = error instanceof SandboxError && error.code === 'stop_incomplete';
      if (!this.stopping.has(environment.logicalEnvId))
        operation.state = environment.state = environment.startCleanupUnconfirmed ? 'stop_failed' : 'failed';
      const code = environment.startCleanupUnconfirmed ? 'vault_stop_unconfirmed' : mapStartFailure(error);
      console.error(JSON.stringify({ event: 'vault_start_failed', logicalEnvId: environment.logicalEnvId, code }));
      if (environment.startCleanupUnconfirmed)
        fail(503, code, 'dedicated sandbox stop was not confirmed.');
      fail(502, code, 'dedicated sandbox failed to start.');
    } finally {
      for (const name of Object.keys(credentialEnv)) credentialEnv[name] = '';
    }
    operation.runId = instance.runId;
    const activity = new VaultRunActivity(instance, () => this.now().getTime());
    environment.activity = activity;
    if (this.stopping.has(environment.logicalEnvId)) {
      activity.fence();
    } else {
      operation.state = environment.state = 'ready';
      this.activeSandboxes.set(environment.sandboxId, environment);
      this.refreshRun(environment);
    }
    return this.operationView(operation);
  }

  private decodeStartFrame(environment: VaultEnvironment, operation: Operation, permit: Permit, frame: Uint8Array) {
    let values: Record<string, string> | undefined;
    try {
      values = decodeVaultFrame(frame);
      return buildCredentialEnv(permit.plan.credentials, values);
    } catch (error) {
      operation.state = environment.state = 'failed';
      const code = error instanceof SandboxError ? error.code : 'vault_plan_invalid';
      fail(422, code, 'credential material is invalid.');
    } finally {
      wipeVaultBytes(frame);
      if (values !== undefined) for (const name of Object.keys(values)) values[name] = '';
    }
  }

  status(logicalEnvId: string, operationId?: string): VaultOperationView | VaultEnvironmentView {
    const environment = this.requireEnvironment(logicalEnvId);
    if (operationId !== undefined) {
      if (operationId === environment.operationId) return this.environmentView(environment);
      const view = this.statusByOperation(operationId);
      if (view.logicalEnvId !== logicalEnvId) fail(404, 'vault_operation_unknown', 'operation is not known.');
      return view;
    }
    return this.environmentView(environment);
  }

  /** 接手者只需 operationId，不需事先知道 logicalEnvId。 */
  statusByOperation(operationId: string): VaultOperationView | VaultEnvironmentView {
    assertOperationId(operationId);
    const reservation = this.reservations.get(operationId);
    if (reservation !== undefined) return this.environmentView(reservation);
    const operation = this.operations.get(operationId);
    if (operation === undefined) fail(404, 'vault_operation_unknown', 'operation is not known.');
    const environment = this.requireEnvironment(operation.logicalEnvId);
    this.expirePermit(environment);
    this.refreshRun(environment);
    return this.operationView(operation);
  }

  /** 查找会话当前未释放的预留；不把会话路由键当成可重复使用的 operationId。 */
  statusBySession(sessionId: string): VaultEnvironmentView {
    const environment = this.findOpenReservation(assertSessionId(sessionId, 'sessionId'));
    if (environment === undefined) fail(404, 'vault_environment_unknown', 'environment is not reserved.');
    return this.environmentView(environment);
  }

  /** 显式核对全部关停，再清空只属于旧 boot 的记录；不释放持久 workspace 预留。 */
  reconcileBoot(bootId: string, fenceEpoch: number): { vault_runtime: 1; bootId: string; fenceEpoch: number } {
    this.assertAccepting();
    this.assertEpoch(bootId, fenceEpoch);
    for (const environment of this.environments.values()) {
      this.expirePermit(environment);
      this.assertCanChangeGeneration(environment);
      if (environment.reservationState === 'closing')
        fail(503, 'vault_stop_unconfirmed', 'not all dedicated sandbox operations have stopped.');
      this.assertStopped(environment);
    }
    const nextBoot = `boot_${randomBytes(16).toString('hex')}`;
    this.operations.clearWhenTerminal();
    for (const environment of this.environments.values()) {
      delete environment.plan;
      delete environment.operation;
      delete environment.lastFencedEpoch;
    }
    this.currentBootId = nextBoot;
    this.currentFenceEpoch = 0;
    return { vault_runtime: 1, bootId: this.bootId, fenceEpoch: this.fenceEpoch };
  }

  /** 先使旧许可和目标 run 不可达；只有等待 start 和 stop 收敛后才返回成功。 */
  async fence(input: VaultFenceInput): Promise<VaultStopView & { readonly fenceEpoch: number }> {
    requireVaultBootProof(this.bootConfirmed);
    const logicalEnvId = assertEnvId(input.logicalEnvId);
    this.assertEpoch(input.bootId, input.fenceEpoch);
    const environment = this.environments.get(logicalEnvId);
    if (environment !== undefined) {
      this.assertExpectedGeneration(environment, input.generation);
      if (
        input.operationId !== undefined &&
        input.operationId !== environment.operationId &&
        input.operationId !== environment.operation?.operationId
      )
        fail(409, 'vault_operation_conflict', 'operationId does not match the environment.');
    }
    this.advanceEpoch();
    const fenceEpoch = this.currentFenceEpoch;
    let result: VaultStopView;
    if (environment === undefined) {
      this.assertStopped({ workspacePath: join(this.root, deriveSandboxId(logicalEnvId), 'workspace') });
      result = { vault_runtime: 1, logicalEnvId, closed: false, runId: null };
    } else {
      result = await this.stopEnvironment(environment);
      environment.lastFencedEpoch = Math.max(environment.lastFencedEpoch ?? 0, fenceEpoch);
    }
    return { ...result, fenceEpoch };
  }

  /** 核对 owner 重读的预留身份和挂载计划；不采用旧 boot、旧代或未知 run。 */
  reconcile(input: VaultReconcileInput): VaultEnvironmentView {
    this.assertAccepting();
    this.assertEpoch(input.bootId, input.fenceEpoch);
    const logicalEnvId = assertEnvId(input.logicalEnvId);
    const generation = assertGeneration(input.generation);
    if (input.plan !== undefined) requireReconcileIdentity(input);
    const plan =
      input.plan === undefined ? undefined : checkedPlan(() => validateCompiledVaultPlan(input.plan, this.deployment));
    const environment = this.requireEnvironment(logicalEnvId);
    this.assertReservationIdentity(environment, input);
    if (environment.reservationState !== 'live')
      fail(409, 'vault_operation_conflict', 'environment reservation is not live.');
    if (generation < environment.generation)
      fail(409, 'vault_generation_stale', 'generation is older than the current environment generation.');
    this.assertStopConfirmed(environment);
    if (input.runId !== undefined) this.requireActiveRun(environment, generation, input.runId);
    if (generation > environment.generation) this.reconcileGeneration(environment, generation);
    if (plan !== undefined) {
      if (environment.plan === undefined) environment.plan = plan;
      else assertMatchingPlan(environment.plan, plan);
    }
    return this.environmentView(environment);
  }

  private reconcileGeneration(environment: VaultEnvironment, generation: number): void {
    this.assertCanChangeGeneration(environment);
    this.assertStopped(environment);
    this.writeReservation({ ...environment, generation });
    this.revokePermit(environment);
    environment.generation = generation;
    delete environment.plan;
    environment.state = 'reserved';
  }

  /** 显式 close 终结预留；fence 和 idle 回收仅终结 run。 */
  async close(input: VaultCloseInput): Promise<VaultStopView> {
    if (input.bootId !== undefined && input.bootId !== this.bootId)
      fail(409, 'vault_boot_mismatch', 'bootId does not belong to this runtime.');
    requireVaultBootProof(this.bootConfirmed);
    if (input.bootId !== undefined && input.fenceEpoch !== undefined) this.assertEpoch(input.bootId, input.fenceEpoch);
    const environment = this.requireEnvironment(input.logicalEnvId);
    this.assertExpectedGeneration(environment, input.generation);
    this.assertReservationIdentity(environment, input);
    if (
      input.operationId !== undefined &&
      (input.rootId === undefined || input.sandboxId === undefined || input.workspacePath === undefined)
    )
      fail(409, 'vault_operation_conflict', 'reservation close requires its full environment identity.');
    const retiring = environment.reservationState === 'live';
    if (retiring) environment.reservationState = 'closing';
    const stopped = this.stopEnvironment(environment);
    if (retiring) {
      try {
        this.writeReservation(environment);
      } catch (error) {
        await stopped.catch(() => undefined);
        throw error;
      }
    }
    return await stopped;
  }

  /** Session owner 提交输入收据；短预留未转为已受理 turn 时，由 owner 释放或等 TTL 到期。 */
  hold(verb: 'hold' | 'renew' | 'release', input: VaultHoldInput): VaultHoldView | null {
    if (input.bootId !== this.bootId) fail(409, 'vault_boot_mismatch', 'bootId does not belong to this runtime.');
    if (typeof input.inputId !== 'string' || !OPERATION_ID.test(input.inputId))
      fail(422, 'vault_plan_invalid', 'inputId is invalid.');
    const run = this.requireActiveRun(
      this.environments.get(assertEnvId(input.logicalEnvId)),
      input.generation,
      input.runId,
    );
    if (verb === 'release') {
      run.release(input.inputId);
      return null;
    }
    const expiresAt = run.hold(input.inputId, verb === 'renew');
    if (expiresAt === undefined) fail(409, 'vault_hold_invalid', 'input hold is absent, expired, or released.');
    return { vault_runtime: 1, expiresAt, renewAfterMs: VAULT_HOLD_RENEW_AFTER_MS };
  }

  beginWorkspaceRequest(sandboxId: string, generation: number, runId: string) {
    const run = this.requireActiveRun(this.activeSandboxes.get(sandboxId), generation, runId);
    return { instance: run.instance, signal: run.proxy.signal, release: run.beginRequest() };
  }

  /** 持有 live hold、MCP 流或后台 task 的 run 不参与空闲回收。 */
  async sweepIdle(): Promise<void> {
    if (this.shuttingDown) return;
    const now = this.now().getTime();
    const pending: Promise<VaultStopView>[] = [];
    for (const environment of this.environments.values()) {
      this.expirePermit(environment);
      this.refreshRun(environment);
      const activity = environment.activity;
      if (
        activity !== undefined &&
        (environment.state === 'failed' ||
          (environment.state === 'ready' && this.idleMs > 0 && activity.idle(now, this.idleMs)))
      )
        pending.push(this.stopEnvironment(environment));
    }
    await this.confirmStops(pending);
  }

  /** 拒绝新请求并关停所有专用 run，不删除 workspace。 */
  async closeAll(): Promise<void> {
    const canStop = this.bootConfirmed;
    if (!this.shuttingDown) {
      this.shuttingDown = true;
      this.advanceEpoch();
    }
    if (canStop) await this.confirmStops([...this.environments.values()].map((environment) => this.stopEnvironment(environment)));
    else if (this.environments.size > 0) requireVaultBootProof(false);
  }

  private async confirmStops(pending: Promise<VaultStopView>[]): Promise<void> {
    if ((await Promise.allSettled(pending)).some((result) => result.status === 'rejected'))
      fail(503, 'vault_stop_unconfirmed', 'some dedicated sandboxes did not confirm stop.');
  }

  private prepareView(permit: Permit) {
    return {
      vault_runtime: 1,
      permitId: permit.permitId,
      operationId: permit.operationId,
      bootId: permit.bootId,
      fenceEpoch: permit.fenceEpoch,
      logicalEnvId: permit.logicalEnvId,
      sandboxId: permit.sandboxId,
      sessionId: permit.sessionId,
      rootId: permit.rootId,
      generation: permit.generation,
      issuedAt: permit.issuedAt,
      expiresAt: permit.expiresAt,
      plan: structuredClone(permit.plan),
    };
  }

  private operationView(operation: Operation, replayed = false): VaultOperationView {
    const environment = this.requireEnvironment(operation.logicalEnvId);
    return {
      vault_runtime: 1,
      bootId: this.bootId,
      fenceEpoch: operation.fenceEpoch,
      operationId: operation.operationId,
      logicalEnvId: operation.logicalEnvId,
      sandboxId: environment.sandboxId,
      generation: operation.generation,
      state: operation.state,
      runId: operation.runId,
      ...(replayed ? { replayed: true } : {}),
    };
  }

  /** 状态只读查询也可得到已验证的重启结果。 */
  private environmentView(environment: VaultEnvironment): VaultEnvironmentView {
    const bootConfirmed = this.bootConfirmed;
    this.expirePermit(environment);
    this.refreshRun(environment);
    const operation = environment.operation;
    return {
      vault_runtime: 1,
      bootId: this.bootId,
      fenceEpoch: this.currentFenceEpoch,
      lastFencedEpoch: environment.lastFencedEpoch ?? null,
      operationId: environment.operationId,
      sessionId: environment.sessionId,
      rootId: environment.rootId,
      logicalEnvId: environment.logicalEnvId,
      sandboxId: environment.sandboxId,
      workspacePath: environment.workspacePath,
      generation: environment.generation,
      state: environment.state,
      reservationState: environment.reservationState,
      runId: environment.activity?.instance.runId ?? null,
      operation: operation === undefined ? null : { operationId: operation.operationId, state: operation.state },
      quiescent: bootConfirmed && environment.state === 'closed' && !this.permits.has(environment.logicalEnvId) &&
        !this.starting.has(environment.logicalEnvId) && !this.stopping.has(environment.logicalEnvId) &&
        environment.activity === undefined && this.operations.terminal(environment.logicalEnvId),
    };
  }

  private findOpenReservation(sessionId: string): VaultEnvironment | undefined {
    for (const environment of this.environments.values()) {
      if (environment.sessionId === sessionId && environment.reservationState !== 'closed') return environment;
    }
  }

  private reservationEnvironment(reservation: VaultReservation): VaultEnvironment {
    const sandboxId = deriveSandboxId(reservation.logicalEnvId);
    return {
      ...reservation,
      sandboxId,
      workspacePath: join(this.root, sandboxId, 'workspace'),
      state: reservation.reservationState === 'closed' ? 'closed' : 'reserved',
    };
  }

  private restoreReservation(reservation: VaultReservation): void {
    const environment = this.reservationEnvironment(reservation);
    if (this.reservations.has(reservation.operationId) ||
        (reservation.reservationState !== 'closed' && this.findOpenReservation(reservation.sessionId) !== undefined))
      fail(503, 'vault_unavailable', 'vault reservation ownership is ambiguous.');
    environment.state = 'stop_failed';
    this.environments.set(environment.logicalEnvId, environment);
    this.reservations.set(environment.operationId, environment);
  }

  private writeReservation(reservation: VaultReservation): void {
    try {
      this.reservationStore.record(reservation);
    } catch {
      fail(503, 'vault_unavailable', 'vault reservation state could not be saved.');
    }
  }

  private assertAccepting(): void {
    if (this.shuttingDown) fail(503, 'vault_unavailable', 'the vault runtime is shutting down.');
    if (!this.provider.supported)
      fail(503, 'vault_provider_unsupported', 'the selected sandbox provider cannot prove Vault process termination.');
    requireVaultBootProof(this.bootConfirmed);
  }

  private assertEpoch(bootId: string, fenceEpoch: number): void {
    if (bootId !== this.bootId) fail(409, 'vault_boot_mismatch', 'bootId does not belong to this runtime.');
    if (assertEpoch(fenceEpoch) !== this.currentFenceEpoch)
      fail(409, 'vault_fence_stale', 'fenceEpoch does not match the current boot epoch.');
  }

  private advanceEpoch(): void {
    this.currentFenceEpoch += 1;
    for (const id of this.permits.keys()) this.revokePermit(this.requireEnvironment(id));
  }

  private requireEnvironment(logicalEnvId: string): VaultEnvironment {
    const environment = this.environments.get(assertEnvId(logicalEnvId));
    if (environment === undefined) fail(404, 'vault_environment_unknown', 'environment is not reserved.');
    return environment;
  }

  private assertReservationIdentity(
    environment: VaultReservationIdentity & { sandboxId: string; workspacePath: string },
    input: Partial<VaultReservationIdentity & { sandboxId: string; workspacePath: string }>,
  ): void {
    for (const field of ['operationId', 'sessionId', 'rootId', 'sandboxId', 'workspacePath'] as const) {
      if (input[field] !== undefined && input[field] !== environment[field])
        fail(409, 'vault_operation_conflict', 'identity does not match the reserved environment.');
    }
  }

  private assertExpectedGeneration(environment: VaultEnvironment, expected?: number): void {
    if (expected !== undefined && assertGeneration(expected) < environment.generation)
      fail(409, 'vault_generation_stale', 'generation is older than the current environment generation.');
  }

  private assertStopConfirmed(environment: VaultEnvironment): void {
    if (environment.state === 'stopping' || environment.state === 'stop_failed')
      fail(503, 'vault_stop_unconfirmed', 'dedicated sandbox stop was not confirmed.');
  }

  private assertCanChangeGeneration(environment: VaultEnvironment): void {
    this.assertStopConfirmed(environment);
    if (environment.activity !== undefined || environment.state === 'starting')
      fail(409, 'vault_operation_conflict', 'environment still has a run.');
  }

  private assertStopped({ workspacePath }: { workspacePath: string }): void {
    assertStopped(workspacePath, false, this.provider.scopes);
  }

  private expirePermit(environment: VaultEnvironment): void {
    const permit = this.permits.get(environment.logicalEnvId);
    if (permit !== undefined && this.now().getTime() >= permit.expiresAt) {
      this.permits.delete(environment.logicalEnvId);
      if (environment.operation?.state === 'prepared') environment.operation.state = 'expired';
    }
  }

  private revokePermit(environment: VaultEnvironment): void {
    if (this.permits.delete(environment.logicalEnvId) && environment.operation?.state === 'prepared') {
      environment.operation.state = 'closed';
    }
  }

  private refreshRun(environment: VaultEnvironment): void {
    if (environment.state !== 'ready' || environment.activity?.instance.state === 'ready') return;
    this.fenceProxy(environment);
    environment.state = 'failed';
    if (environment.operation !== undefined) environment.operation.state = 'failed';
  }

  private requireActiveRun(
    environment: VaultEnvironment | undefined,
    generation: number,
    runId: string,
  ): VaultRunActivity {
    this.assertAccepting();
    if (environment !== undefined) {
      this.refreshRun(environment);
      const activity = environment.activity;
      if (environment.generation === generation && environment.state === 'ready' && activity?.instance.runId === runId)
        return activity;
    }
    fail(409, 'vault_run_mismatch', 'the requested sandbox run is not active.');
  }

  private fenceProxy(environment: VaultEnvironment): void {
    this.activeSandboxes.delete(environment.sandboxId);
    environment.activity?.fence();
  }

  private stopEnvironment(environment: VaultEnvironment): Promise<VaultStopView> {
    const id = environment.logicalEnvId;
    const stopping = this.stopping.get(id);
    if (stopping !== undefined) return stopping;
    this.revokePermit(environment);
    const starting = this.starting.get(id);
    const operation = environment.operation;
    const tracksRun =
      starting !== undefined || environment.activity !== undefined || environment.startCleanupUnconfirmed;
    environment.state = 'stopping';
    if (tracksRun && operation !== undefined) operation.state = 'stopping';
    const pending = Promise.resolve()
      .then(async () => {
        await starting?.catch(() => undefined);
        const activity = environment.activity;
        try {
          requireVaultBootProof(this.bootConfirmed);
          if (environment.startCleanupUnconfirmed)
            fail(503, 'vault_stop_unconfirmed', 'start cleanup was not confirmed.');
          if (activity !== undefined) {
            await activity.instance.close({ deleteData: false });
            if (!activity.isDrained()) throw new Error();
          }
          this.assertStopped(environment);
          if (environment.reservationState === 'closing') {
            this.writeReservation({ ...environment, reservationState: 'closed' });
            environment.reservationState = 'closed';
            delete environment.plan;
          }
        } catch {
          environment.state = 'stop_failed';
          if (tracksRun && operation !== undefined) operation.state = 'stop_failed';
          fail(503, 'vault_stop_unconfirmed', 'dedicated sandbox stop was not confirmed.');
        }
        delete environment.activity;
        environment.state = 'closed';
        if (tracksRun && operation !== undefined) operation.state = 'closed';
        return {
          vault_runtime: 1,
          logicalEnvId: id,
          closed: activity !== undefined,
          runId: activity?.instance.runId ?? null,
        };
      })
      .finally(() => this.stopping.delete(id));
    this.stopping.set(id, pending);
    this.fenceProxy(environment);
    return pending;
  }
}

/** How many credentials one plan may carry (exposed for the socket parser). */
export const VAULT_MAX_CREDENTIALS = MAX_VAULT_CREDENTIALS;
