// 私有 UDS 请求模型。运行时仍负责校验身份、代和许可。
export interface VaultReservationIdentity {
  readonly operationId: string;
  readonly sessionId: string;
  readonly rootId: string;
}

export interface VaultReserveInput extends VaultReservationIdentity {
  readonly logicalEnvId: string;
  readonly generation: number;
  readonly bootId: string;
}

export interface VaultPrepareInput {
  readonly logicalEnvId: string;
  readonly bootId: string;
  readonly fenceEpoch: number;
  readonly operationId: string;
  readonly sandboxId: string;
  readonly sessionId: string;
  readonly rootId: string;
  readonly generation: number;
  /** 来自当前挂载快照的 CompiledVaultPlan；运行时复核 JSON 形状和绑定。 */
  readonly plan: unknown;
}

export interface VaultFenceInput {
  readonly bootId: string;
  readonly fenceEpoch: number;
  readonly logicalEnvId: string;
  readonly generation?: number;
  readonly operationId?: string;
}

export interface VaultReconcileInput extends Partial<VaultReservationIdentity> {
  readonly logicalEnvId: string;
  readonly bootId: string;
  readonly fenceEpoch: number;
  readonly generation: number;
  readonly runId?: string;
  readonly sandboxId?: string;
  readonly workspacePath?: string;
  /** 当前代的非密计划；提交时必须同时提供完整预留身份。 */
  readonly plan?: unknown;
}

export interface VaultCloseInput extends Partial<VaultReservationIdentity> {
  readonly logicalEnvId: string;
  readonly bootId?: string;
  readonly fenceEpoch?: number;
  readonly generation?: number;
  readonly sandboxId?: string;
  readonly workspacePath?: string;
}

export interface VaultHoldInput {
  readonly logicalEnvId: string;
  readonly bootId: string;
  readonly generation: number;
  readonly runId: string;
  readonly inputId: string;
}
