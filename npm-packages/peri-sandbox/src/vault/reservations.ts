import { lstatSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { z } from 'zod';
import { writeAtomic } from '../swarm/bindings.js';
import { syncVaultRoot } from './boot-proof.js';

export const VAULT_ENV_ID = /^env_vlt_[A-Za-z0-9][A-Za-z0-9._-]{0,120}$/;
export const OPERATION_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
export const SESSION_ID = /^[A-Za-z0-9._:-]{1,128}$/;

const reservationSchema = z.strictObject({
  logicalEnvId: z.string().regex(VAULT_ENV_ID),
  operationId: z.string().regex(OPERATION_ID),
  sessionId: z.string().regex(SESSION_ID),
  rootId: z.string().regex(SESSION_ID),
  generation: z.number().int().positive(),
  reservationState: z.enum(['live', 'closing', 'closed']),
});

export type VaultReservation = z.infer<typeof reservationSchema>;

const fileSchema = z.strictObject({ version: z.literal(1), reservations: z.array(reservationSchema) });

/** 只持久化预留身份与代数。启动许可、运行状态和 hold 都只属于当前 boot。 */
export class VaultReservations {
  private readonly path: string;
  private readonly records = new Map<string, VaultReservation>();
  private journalKnown = false;

  constructor(root: string) {
    this.path = join(root, 'vault-reservations.json');
    const entry = lstatSync(this.path, { throwIfNoEntry: false });
    if (entry === undefined) return;
    try {
      if (!entry.isFile() || entry.uid !== process.getuid?.() || (entry.mode & 0o777) !== 0o600) throw new Error();
      const { reservations } = fileSchema.parse(JSON.parse(readFileSync(this.path, 'utf8')));
      for (const reservation of reservations) {
        if (this.records.has(reservation.logicalEnvId)) throw new Error();
        this.records.set(reservation.logicalEnvId, reservation);
      }
      this.journalKnown = true;
    } catch {
      throw new Error('vault reservation state is unreadable or invalid.');
    }
  }

  get hasJournal(): boolean {
    const entry = lstatSync(this.path, { throwIfNoEntry: false });
    if (this.journalKnown !== (entry !== undefined) ||
        (entry !== undefined && (!entry.isFile() || entry.uid !== process.getuid?.() || (entry.mode & 0o777) !== 0o600)))
      throw new Error('vault reservation state changed outside this runtime.');
    return this.journalKnown;
  }

  values(): Iterable<VaultReservation> {
    return this.records.values();
  }

  initialize(): void {
    if (this.hasJournal || this.records.size !== 0) throw new Error('vault reservation state is not new.');
    this.write([]);
  }

  record(reservation: VaultReservation): void {
    const { logicalEnvId, operationId, sessionId, rootId, generation, reservationState } = reservation;
    const record = { logicalEnvId, operationId, sessionId, rootId, generation, reservationState };
    const next = new Map(this.records).set(logicalEnvId, record);
    this.write(next.values());
    this.records.set(logicalEnvId, record);
  }

  private write(reservations: Iterable<VaultReservation>): void {
    writeAtomic(this.path, `${JSON.stringify({ version: 1, reservations: [...reservations] })}\n`);
    // 进程启动前，预留与目录项都必须持久化；否则重启不能区分首启与遗留 run。
    syncVaultRoot(dirname(this.path));
    this.journalKnown = true;
  }
}
