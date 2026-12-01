import type { VaultEnvState, VaultOperationState } from './runtime.js';
import type { VaultReservation } from './reservations.js';

export interface VaultStopView {
  readonly vault_runtime: number;
  readonly logicalEnvId: string;
  readonly closed: boolean;
  readonly runId: string | null;
}

export interface VaultHoldView {
  readonly vault_runtime: number;
  readonly expiresAt: number;
  readonly renewAfterMs: number;
}

export interface VaultOperationView {
  readonly vault_runtime: number;
  readonly bootId: string;
  readonly fenceEpoch: number;
  readonly operationId: string;
  readonly logicalEnvId: string;
  readonly sandboxId: string;
  readonly generation: number;
  readonly state: VaultOperationState;
  readonly runId: string | null;
  readonly replayed?: boolean;
}

export interface VaultEnvironmentView extends VaultReservation {
  readonly vault_runtime: number;
  readonly bootId: string;
  readonly fenceEpoch: number;
  /** 只在当前 boot 的这个预留确认停止后记录；其他环境的 fence 不算证据。 */
  readonly lastFencedEpoch: number | null;
  readonly sandboxId: string;
  readonly workspacePath: string;
  readonly state: VaultEnvState;
  readonly runId: string | null;
  readonly operation: { operationId: string; state: VaultOperationState } | null;
  /** 当前状态视图中的该预留无在途 Bun 操作；仍需经身份与 epoch 核对。 */
  readonly quiescent: boolean;
}
