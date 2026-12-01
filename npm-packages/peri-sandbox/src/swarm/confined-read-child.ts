import { readFileSync } from 'node:fs';
import { type ConfinedReadOptions, readConfined } from './confined-read.js';
import { SwarmError } from './errors.js';

/**
 * Dedicated read process: one JSON request on stdin, one JSON line on stdout.
 *
 * The exit code is reserved for process failures. A typed traversal failure is
 * a protocol result (`status: "error"`) with exit code 0, so the parent can map
 * it to the same HTTP status as the write path. Only this entry point (and the
 * test-only in-process call) is allowed to `chdir`.
 */
const MAX_ERROR_BYTES = 64 * 1024;

function emit(payload: unknown): void {
  process.stdout.write(`${JSON.stringify(payload)}\n`);
}

function readRequest(): ConfinedReadOptions {
  const parsed: unknown = JSON.parse(readFileSync(0, 'utf8'));
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed))
    throw new Error('confined read request must be a JSON object.');
  const record = parsed as Record<string, unknown>;
  if (typeof record.anchor !== 'string' || typeof record.sandboxId !== 'string')
    throw new Error('confined read request is missing its anchor or sandbox id.');
  if (!Array.isArray(record.filter)) throw new Error('confined read request filter must be an array.');
  const filter: string[] = [];
  for (const component of record.filter) {
    if (typeof component !== 'string') throw new Error('confined read request filter must be a string array.');
    filter.push(component);
  }
  if (typeof record.maxEntries !== 'number' || !Number.isSafeInteger(record.maxEntries) || record.maxEntries < 1)
    throw new Error('confined read request is missing a positive entry budget.');
  return { anchor: record.anchor, sandboxId: record.sandboxId, filter, maxEntries: record.maxEntries };
}

function fail(error: unknown): void {
  if (
    error instanceof SwarmError &&
    (error.code === 'file_conflict' || error.code === 'invalid_file_path' || error.code === 'file_too_large')
  ) {
    emit({ status: 'error', code: error.code, message: error.message.slice(0, MAX_ERROR_BYTES) });
    return;
  }
  process.stderr.write(
    (error instanceof Error ? error.message : 'confined workspace read failed.').slice(0, MAX_ERROR_BYTES),
  );
  process.exitCode = 1;
}

function main(): void {
  const result = readConfined(readRequest());
  if (result.status === 'missing') {
    emit({ status: 'missing' });
    return;
  }
  emit({ status: 'ok', entries: result.entries, visited: result.visited });
}

if (process.platform === 'win32') {
  // The bridge does not start on Windows; refuse with an existing protocol code
  // instead of introducing a new error kind.
  emit({ status: 'error', code: 'file_conflict', message: 'confined workspace reads are not supported on win32.' });
} else {
  try {
    main();
  } catch (error) {
    fail(error);
  }
}
