/**
 * Vault plan and credential boundaries.
 *
 * Credential values pass through strict printable ASCII validation before
 * encoding into the inherited pipe's bounded in-memory frame. Error messages
 * carry plan metadata and fixed failure reasons.
 */
import { domainToASCII } from 'node:url';
import { SandboxError, type SandboxProfile, type VaultCredentialSpec } from '../instance/types.js';

/** Upper bound for one credential value (printable ASCII bytes). */
export const MAX_CREDENTIAL_VALUE_BYTES = 8192;
/** Upper bound for one framed start payload (all credentials together). */
const MAX_VAULT_FRAME_BYTES = 512 * 1024;
/** Per-start plan limits shared with the storage contract. */
const MAX_VAULT_CREDENTIALS = 32;
const MAX_VAULT_ALLOWED_DOMAINS = 32;

type VaultPort = '443' | '8443';
const MAX_COMPILED_ENDPOINTS = 1024;

const SECRET_NAME_PATTERN = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const DNS_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const IPV4_OCTET = /^(?:0|[1-9][0-9]{0,2})$/;

/** Prefixes that would collide with Peri/Codex or dynamic-loader controls. */
const RESERVED_PREFIXES = ['CODEX_', 'PERI_', 'LD_', 'DYLD_'];

/** Exact names (uppercased) a credential may never take over. */
const RESERVED_NAMES = new Set([
  'PATH',
  'HOME',
  'TMPDIR',
  'TEMP',
  'TMP',
  'PWD',
  'SHELL',
  'USER',
  'LOGNAME',
  'LANG',
  'LC_ALL',
  'LC_CTYPE',
  'TZ',
  'XDG_CONFIG_HOME',
  'XDG_RUNTIME_DIR',
  'XDG_CACHE_HOME',
  'CLAUDE_CODE_TMPDIR',
  'GIT_TEMPLATE_DIR',
  'DEVELOPER_DIR',
  'NODE_OPTIONS',
  'NODE_PATH',
  'NODE_EXTRA_CA_CERTS',
  'BUN_OPTIONS',
  'BUN_INSTALL',
  'HTTP_PROXY',
  'HTTPS_PROXY',
  'ALL_PROXY',
  'NO_PROXY',
  'GRPC_PROXY',
  // SRT's CA_TRUST_VARS: a credential must not rewrite trust roots.
  'SSL_CERT_FILE',
  'SSL_CERT_DIR',
  'CURL_CA_BUNDLE',
  'REQUESTS_CA_BUNDLE',
  'PIP_CERT',
  'GIT_SSL_CAINFO',
  'AWS_CA_BUNDLE',
  'CARGO_HTTP_CAINFO',
  'DENO_CERT',
  'CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE',
  'NIX_SSL_CERT_FILE',
  // Object-prototype names; a plan is materialized into plain maps.
  'CONSTRUCTOR',
  'PROTOTYPE',
  'TOSTRING',
  'VALUEOF',
  'HASOWNPROPERTY',
]);

interface VaultDeployment {
  /** Exact/wildcard connection caps from the deployment profile. */
  readonly allowedDomains: readonly string[];
  /** Exact hosts this deployment approves for credential injection. */
  readonly credentialHosts: readonly string[];
}

function planError(message: string): SandboxError {
  return new SandboxError('vault_plan_invalid', message);
}

/**
 * Validate one credential name against the shared Rust/TS golden rules.
 * Messages name the variable at most; they never carry a value.
 */
export function assertVaultSecretName(name: string): string {
  if (typeof name !== 'string' || !SECRET_NAME_PATTERN.test(name))
    throw planError('credential name must match ^[A-Za-z_][A-Za-z0-9_]{0,127}$.');
  if (name.toLowerCase() === '__proto__' || RESERVED_NAMES.has(name.toUpperCase()))
    throw planError(`credential name is reserved for the runtime: ${name}.`);
  const upper = name.toUpperCase();
  if (RESERVED_PREFIXES.some((prefix) => upper.startsWith(prefix)))
    throw planError(`credential name uses a reserved prefix: ${name}.`);
  return name;
}

function isCanonicalIPv4(value: string): boolean {
  const parts = value.split('.');
  if (parts.length !== 4) return false;
  return parts.every((part) => IPV4_OCTET.test(part) && Number(part) <= 255);
}

/**
 * Normalize one exact destination host.
 *
 * Accepts lowercase/uppercase DNS names and canonical IPv4; rejects scheme,
 * path, port, userinfo, IPv6, wildcard, trailing dot, whitespace, percent
 * escapes and empty labels. The returned spelling is lowercase.
 */
export function normalizeVaultHost(raw: string, field = 'host'): string {
  if (typeof raw !== 'string' || raw.length === 0 || raw.length > 253 || /[^\x00-\x7f]/.test(raw))
    throw planError(`${field} must be an ASCII DNS name or IPv4 address.`);
  if (raw !== raw.trim() || /[\s/\\@?#%[\]:]/.test(raw) || raw.endsWith('.'))
    throw planError(`${field} must be an exact host without scheme, path, port or trailing dot.`);
  if (raw.includes('*')) throw planError(`${field} must not be a wildcard.`);
  const lower = raw.toLowerCase();
  if (isCanonicalIPv4(lower)) return lower;
  const labels = lower.split('.');
  if (!labels.every((label) => DNS_LABEL.test(label)) || domainToASCII(lower) !== lower)
    throw planError(`${field} must be a canonical DNS name or IPv4 address.`);
  return lower;
}

/** 部署规则的通配符只匹配严格子域；显式端口只覆盖该端口。 */
export function deploymentCovers(entry: string, host: string, port: VaultPort): boolean {
  const raw = entry.trim().toLowerCase();
  const separator = raw.lastIndexOf(':');
  if (separator !== -1 && raw.slice(separator + 1) !== port) return false;
  const pattern = separator === -1 ? raw : raw.slice(0, separator);
  return pattern.startsWith('*.') ? !isCanonicalIPv4(host) && host.endsWith(pattern.slice(1)) : pattern === host;
}

function uniqueHosts(values: readonly string[] | undefined, field: string, max: number): string[] {
  if (values === undefined) return [];
  if (!Array.isArray(values) || values.length > max) throw planError(`${field} accepts at most ${max} entries.`);
  const hosts: string[] = [];
  for (const value of values) {
    const host = normalizeVaultHost(value, `${field} entry`);
    if (hosts.includes(host)) throw planError(`${field} contains a duplicate: ${host}.`);
    hosts.push(host);
  }
  return hosts;
}

/** 启动时复核当前 profile，保留调用方提交的精确端点。 */
export function validateVaultPolicy(
  profile: SandboxProfile,
  vault: {
    readonly credentials: readonly VaultCredentialSpec[];
    readonly allowedDomains: readonly string[];
  },
): VaultCredentialSpec[] {
  const connected = validateCompiledEndpoints(vault.allowedDomains, profile.allowedDomains);
  return validateCredentialSpecs(
    vault.credentials,
    { allowedDomains: profile.allowedDomains, credentialHosts: profile.vaultCredentialHosts ?? [] },
    connected,
  );
}

function validateCredentialSpecs(
  credentials: readonly VaultCredentialSpec[],
  deployment: VaultDeployment,
  connected: ReadonlySet<string>,
): VaultCredentialSpec[] {
  if (!Array.isArray(credentials) || credentials.length > MAX_VAULT_CREDENTIALS)
    throw planError(`a vault policy accepts at most ${MAX_VAULT_CREDENTIALS} credentials.`);
  const approved = new Set(deployment.credentialHosts.map((host) => host.toLowerCase()));
  const names = new Set<string>();
  return credentials.map((credential) => {
    const name = assertVaultSecretName(credential.name);
    if (names.has(name)) throw planError('credential names must be unique.');
    names.add(name);
    const hosts = uniqueHosts(credential.injectHosts, 'credential injectHosts', MAX_VAULT_ALLOWED_DOMAINS);
    if (hosts.length === 0 || hosts.some((host, index) => host !== credential.injectHosts[index]))
      throw planError('credential injectHosts must be non-empty and canonical.');
    if (!hosts.every((host) => connected.has(host) && approved.has(host)))
      throw planError('credential injectHosts must be connected and approved by the deployment.');
    return { name, injectHosts: hosts };
  });
}

function validateCompiledEndpoints(entries: readonly string[], deployment: readonly string[]): Set<string> {
  if (!Array.isArray(entries) || entries.length > MAX_COMPILED_ENDPOINTS)
    throw planError('compiled allowedDomains must be a bounded array.');
  const hosts = new Set<string>();
  const endpoints = new Set<string>();
  for (const entry of entries) {
    if (typeof entry !== 'string') throw planError('compiled allowedDomains entries must be strings.');
    const separator = entry.lastIndexOf(':');
    const port = entry.slice(separator + 1);
    if (separator <= 0 || (port !== '443' && port !== '8443'))
      throw planError('compiled allowedDomains entries must name host:443 or host:8443.');
    const rawHost = entry.slice(0, separator);
    const host = normalizeVaultHost(rawHost, 'compiled allowedDomains entry');
    if (host !== rawHost || endpoints.has(entry))
      throw planError('compiled allowedDomains entries must be canonical and unique.');
    if (!deployment.some((pattern) => deploymentCovers(pattern, host, port)))
      throw planError('compiled allowedDomains endpoint is outside the deployment network policy.');
    hosts.add(host);
    endpoints.add(entry);
  }
  return hosts;
}

/** True when the value is one printable-ASCII credential value. */
export function isValidCredentialValue(value: string): boolean {
  if (typeof value !== 'string') return false;
  if (value.length === 0 || value.length > MAX_CREDENTIAL_VALUE_BYTES) return false;
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || code > 0x7e) return false;
  }
  return value[0] !== ' ' && value[value.length - 1] !== ' ';
}

/**
 * Validate the owner-provided value map against the declared names.
 *
 * Keys must match the declarations exactly: a missing name fails closed
 * (never a silent skip) and an undeclared name is rejected without echoing
 * it. No error message includes a value.
 */
export function buildCredentialEnv(
  credentials: readonly VaultCredentialSpec[],
  values: Readonly<Record<string, string>>,
): Record<string, string> {
  const declared = new Set(credentials.map((credential) => credential.name));
  const env: Record<string, string> = {};
  for (const credential of credentials) {
    if (!Object.hasOwn(values, credential.name))
      throw new SandboxError(
        'credential_unavailable',
        `declared credential ${credential.name} has no owner-provided value; refusing to start.`,
      );
    const value = values[credential.name];
    if (typeof value !== 'string' || !isValidCredentialValue(value))
      throw new SandboxError(
        'credential_unavailable',
        `owner-provided value for ${credential.name} is not 1-${MAX_CREDENTIAL_VALUE_BYTES} printable ASCII bytes.`,
      );
    env[credential.name] = value;
  }
  for (const name of Object.keys(values)) {
    if (!declared.has(name)) throw planError('credential material contains an undeclared name.');
  }
  return env;
}

const FRAME_MAGIC = Buffer.from('PVF1', 'ascii');

/**
 * Encode the per-run value map into the bounded frame sent over the inherited
 * pipe FD to SRT.
 *
 * Entry order is the map's insertion order, which `buildCredentialEnv` derives
 * from the policy order; the SRT shell verifies names and order against the
 * policy before registering sentinels. The returned buffer is owned by the
 * caller and must be wiped after it was written.
 */
export function encodeVaultFrame(values: Readonly<Record<string, string>>): Buffer {
  const names = Object.keys(values);
  if (names.length > MAX_VAULT_CREDENTIALS) throw planError('vault start frame has too many credentials.');
  const parts: Buffer[] = [FRAME_MAGIC, Buffer.alloc(2)];
  parts[1]?.writeUInt16BE(names.length, 0);
  for (const name of names) {
    assertVaultSecretName(name);
    const value = values[name];
    if (typeof value !== 'string' || !isValidCredentialValue(value))
      throw planError(`credential ${name} has no valid value for the start frame.`);
    const nameBytes = Buffer.from(name, 'ascii');
    const valueBytes = Buffer.from(value, 'ascii');
    const nameHeader = Buffer.alloc(2);
    nameHeader.writeUInt16BE(nameBytes.length, 0);
    const valueHeader = Buffer.alloc(4);
    valueHeader.writeUInt32BE(valueBytes.length, 0);
    parts.push(nameHeader, nameBytes, valueHeader, valueBytes);
  }
  const frame = Buffer.concat(parts);
  if (frame.byteLength > MAX_VAULT_FRAME_BYTES) throw planError('vault start frame is too large.');
  return frame;
}

/**
 * Reject option shapes that try to smuggle a value into the policy surface.
 *
 * Only `name`, `injectHosts` and (internally) the `credentialEnv` map are
 * accepted. Any other key, in particular `value`/`values`/`extract`/`decode`,
 * is a fixed plan error so a caller cannot persist a secret by accident.
 */
export function assertVaultOptionShape(vault: {
  readonly credentials?: readonly VaultCredentialSpec[];
  readonly allowedDomains?: readonly string[];
  readonly credentialEnv?: Readonly<Record<string, string>>;
}): void {
  const record = vault as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (key !== 'credentials' && key !== 'allowedDomains' && key !== 'credentialEnv')
      throw planError('vault start options accept only credentials, allowedDomains and credentialEnv.');
  }
  const credentials = record.credentials;
  if (credentials !== undefined && !Array.isArray(credentials)) throw planError('vault credentials must be an array.');
  for (const credential of (credentials as readonly Record<string, unknown>[] | undefined) ?? []) {
    if (credential === null || typeof credential !== 'object' || Array.isArray(credential))
      throw planError('each vault credential must be an object.');
    for (const key of Object.keys(credential)) {
      if (key !== 'name' && key !== 'injectHosts')
        throw planError('a vault credential accepts only name and injectHosts; values are never options.');
    }
  }
}
