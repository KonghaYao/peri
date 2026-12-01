import type { SandboxInstance } from '../instance/types.js';

export const VAULT_HOLD_TTL_MS = 60_000;
export const VAULT_HOLD_RENEW_AFTER_MS = 20_000;

/** 一个 run 的空闲保护；收据 ID 不是许可，且不会跨 run 复用。 */
export class VaultRunActivity {
  readonly proxy = new AbortController();
  readonly tasksBusy: (() => boolean) | undefined;
  private readonly holds = new Map<string, number | null>();
  private inFlight = 0;
  lastUsedAt: number;

  constructor(
    readonly instance: SandboxInstance,
    private readonly now: () => number,
  ) {
    this.lastUsedAt = now();
    this.tasksBusy = instance.watchTaskActivity?.(() => {
      this.lastUsedAt = this.now();
    });
  }

  beginRequest(): () => void {
    this.inFlight += 1;
    this.lastUsedAt = this.now();
    let finished = false;
    return () => {
      if (finished) return;
      finished = true;
      this.inFlight -= 1;
      this.lastUsedAt = this.now();
    };
  }

  /** 重放 hold 不续期；已释放或过期的收据不能重新获取同一 run 的 hold。 */
  hold(inputId: string, renew: boolean): number | undefined {
    const now = this.now();
    const current = this.holds.get(inputId);
    if (current === null || (current !== undefined && current <= now)) return undefined;
    if (renew && current === undefined) return undefined;
    if (!renew && current !== undefined) return current;
    const expiresAt = now + VAULT_HOLD_TTL_MS;
    this.holds.set(inputId, expiresAt);
    return expiresAt;
  }

  release(inputId: string): void {
    this.holds.set(inputId, null);
  }

  fence(): void {
    this.holds.clear();
    this.proxy.abort();
  }

  isDrained(): boolean {
    return this.proxy.signal.aborted && this.inFlight === 0 && this.holds.size === 0;
  }

  idle(now: number, idleMs: number): boolean {
    if (now - this.lastUsedAt < idleMs || this.inFlight > 0 || this.tasksBusy?.()) return false;
    for (const expiresAt of this.holds.values()) {
      if (expiresAt !== null && expiresAt > now) return false;
    }
    return true;
  }
}
