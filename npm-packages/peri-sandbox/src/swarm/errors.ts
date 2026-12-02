/** Stable error codes for the local swarm sandbox service. */
export type SwarmErrorCode =
  | 'invalid_config'
  | 'invalid_logical_env_id'
  | 'invalid_request'
  | 'invalid_file_path'
  | 'sandbox_not_found'
  | 'file_conflict'
  | 'file_too_large'
  | 'bindings_invalid'
  | 'bindings_insecure'
  | 'unsupported_environment'
  | 'conflict'
  | 'write_queue_full'
  | 'write_outcome_unknown'
  | 'seed_unavailable';

/** HTTP status of a swarm error code; file-API codes follow the frozen wire protocol. */
export function swarmErrorStatus(code: SwarmErrorCode): number {
  switch (code) {
    case 'invalid_config':
    case 'invalid_logical_env_id':
    case 'invalid_request':
    case 'invalid_file_path':
      return 400;
    case 'sandbox_not_found':
      return 404;
    case 'file_conflict':
      return 409;
    case 'file_too_large':
      return 413;
    // Both are "the bridge could not place this write", never a client error:
    // the queue is full (safe to retry) or the child was killed after the
    // commit point (outcome unknown; list before retrying).
    case 'write_queue_full':
    case 'write_outcome_unknown':
    case 'seed_unavailable':
      return 503;
    default:
      return 500;
  }
}

export class SwarmError extends Error {
  readonly code: SwarmErrorCode;

  constructor(code: SwarmErrorCode, message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = 'SwarmError';
    this.code = code;
  }
}

/** Logical environment ids are URL segments and bindings keys, never paths. */
export const logicalEnvIdPattern = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

export function assertLogicalEnvId(value: string): string {
  if (!logicalEnvIdPattern.test(value))
    throw new SwarmError('invalid_logical_env_id', 'logicalEnvId must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}.');
  return value;
}
