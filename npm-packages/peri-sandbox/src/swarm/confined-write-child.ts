import { readFileSync } from 'node:fs';
import { writeConfined } from './confined-write.js';
import { SwarmError } from './errors.js';

/**
 * Dedicated write process: argv is `[anchor, ...components]`, bytes arrive on
 * stdin, and the exit code is the protocol (0 = committed, 1 = failure).
 *
 * Only this entry point is allowed to `chdir`; the HTTP server stays in its
 * own cwd. Validation lives in `writeConfined`, not here.
 */
const MAX_ERROR_BYTES = 64 * 1024;

function fail(code: 'file_conflict' | 'invalid_file_path' | 'internal', message: string): void {
  const payload = JSON.stringify({ code, message }).slice(0, MAX_ERROR_BYTES);
  process.stderr.write(payload);
}

function main(): void {
  const [anchor, ...components] = process.argv.slice(2);
  if (anchor === undefined) throw new Error('missing workspace anchor.');
  const bytes = readFileSync(0);
  writeConfined({ anchor, components, bytes });
}

try {
  main();
} catch (error) {
  if (error instanceof SwarmError && (error.code === 'file_conflict' || error.code === 'invalid_file_path')) {
    fail(error.code, error.message);
  } else {
    fail('internal', error instanceof Error ? error.message : 'confined workspace write failed.');
  }
  process.exitCode = 1;
}
