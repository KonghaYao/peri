import { fail } from './runtime-errors.js';
import type { VaultOperationState } from './runtime.js';

const MAX_OPERATIONS = 512;

export interface VaultOperation {
  readonly operationId: string;
  readonly logicalEnvId: string;
  readonly generation: number;
  readonly fenceEpoch: number;
  state: VaultOperationState;
  runId: string | null;
  consumed: boolean;
}

/** 只统计本 boot 首次受理的 ID；持久预留仍由预留表独立核对所有权。 */
export class VaultOperations {
  private readonly records = new Map<string, VaultOperation>();
  private newReservations = 0;

  get(id: string): VaultOperation | undefined {
    return this.records.get(id);
  }

  has(id: string): boolean {
    return this.records.has(id);
  }

  assertCapacity(): void {
    if (this.records.size + this.newReservations >= MAX_OPERATIONS)
      fail(503, 'vault_operation_registry_full', 'vault operation registry is full; reconcile the boot before retrying.');
  }

  recordReservation(): void {
    this.newReservations += 1;
  }

  record(operation: VaultOperation): void {
    this.records.set(operation.operationId, operation);
  }

  terminal(logicalEnvId?: string): boolean {
    for (const operation of this.records.values()) {
      if ((logicalEnvId === undefined || operation.logicalEnvId === logicalEnvId) &&
          !['closed', 'failed', 'expired'].includes(operation.state)) return false;
    }
    return true;
  }

  clearWhenTerminal(): void {
    if (!this.terminal()) fail(503, 'vault_stop_unconfirmed', 'not all dedicated sandbox operations have stopped.');
    this.records.clear();
    this.newReservations = 0;
  }
}
