import { SandboxError } from '../instance/types.js';
import type { CompiledVaultPlan } from './credentials.js';

/** 私有 socket 的固定错误，不携带凭据值。 */
export class VaultRuntimeError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'VaultRuntimeError';
    this.status = status;
    this.code = code;
  }
}

export function fail(status: number, code: string, message: string): never {
  throw new VaultRuntimeError(status, code, message);
}

export function checkedPlan(check: () => CompiledVaultPlan): CompiledVaultPlan {
  try {
    return check();
  } catch (error) {
    if (!(error instanceof SandboxError)) throw error;
    fail(422, 'vault_plan_invalid', 'vault plan is invalid or outside the deployment policy.');
  }
}
