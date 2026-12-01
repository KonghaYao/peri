/**
 * Vault plan and credential boundaries.
 *
 * Everything in this module works on names, hosts and sizes. A credential
 * value is only accepted by {@link buildCredentialEnv} after strict printable
 * ASCII validation, and no function here logs, serializes, or embeds a value
 * in an error message.
 */
import { domainToASCII } from 'node:url';
import { z } from 'zod';
import { SandboxError, type SandboxProfile, type VaultCredentialSpec } from '../instance/types.js';

/** Dedicated environment ids are only routable over the private vault socket. */
export const VAULT_ENV_PREFIX = 'env_vlt_';
export const VAULT_RUNTIME_VERSION = 1;

/** Upper bound for one credential value (printable ASCII bytes). */
export const MAX_CREDENTIAL_VALUE_BYTES = 8192;
/** Upper bound for one framed start payload (all credentials together). */
export const MAX_VAULT_FRAME_BYTES = 512 * 1024;
/** 不携带计划的 Vault 控制请求上限。 */
export const MAX_VAULT_JSON_BYTES = 64 * 1024;
/** 计划请求上限；编译后的计划明列各端点及逐凭据注入主机。 */
export const MAX_VAULT_PLAN_JSON_BYTES = 512 * 1024;
/** Per-start plan limits shared with the storage contract. */
export const MAX_VAULT_CREDENTIALS = 32;
export const MAX_VAULT_CREDENTIAL_HOSTS = 16;
export const MAX_VAULT_ALLOWED_DOMAINS = 32;

const VAULT_PORTS = ['443', '8443'] as const;
type VaultPort = (typeof VAULT_PORTS)[number];
const MAX_COMPILED_HOSTS = Math.max(MAX_VAULT_ALLOWED_DOMAINS, MAX_VAULT_CREDENTIALS * MAX_VAULT_CREDENTIAL_HOSTS);
const MAX_COMPILED_ENDPOINTS = MAX_COMPILED_HOSTS * VAULT_PORTS.length;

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

export interface VaultDeployment {
  /** Exact/wildcard connection caps from the deployment profile. */
  readonly allowedDomains: readonly string[];
  /** Exact hosts this deployment approves for credential injection. */
  readonly credentialHosts: readonly string[];
}

export type VaultNetworking = 'limited' | 'unrestricted';

/** Credential declaration accepted from the owner (no value field exists). */
export interface VaultCredentialRequest {
  readonly name: string;
  readonly networking: VaultNetworking;
  readonly allowedHosts?: readonly string[];
}

export interface VaultPlanRequest {
  /** Explicit session egress list; absent means "derive from limited hosts". */
  readonly allowedDomains?: readonly string[];
  readonly credentials: readonly VaultCredentialRequest[];
}

export interface CompiledVaultPlan {
  /** Bare exact hosts, in request order, deduplicated. */
  readonly hosts: readonly string[];
  /** Exact `host:443` / `host:8443` entries written to the SRT policy. */
  readonly allowedDomains: readonly string[];
  readonly credentials: readonly VaultCredentialSpec[];
}

const compiledVaultPlanSchema = z.strictObject({
  hosts: z.array(z.string()).max(MAX_COMPILED_HOSTS),
  allowedDomains: z.array(z.string()).max(MAX_COMPILED_ENDPOINTS),
  credentials: z
    .array(z.strictObject({ name: z.string(), injectHosts: z.array(z.string()).max(MAX_VAULT_ALLOWED_DOMAINS) }))
    .max(MAX_VAULT_CREDENTIALS),
});

function planError(message: string): SandboxError {
  return new SandboxError('vault_plan_invalid', message);
}

/** True for ids that may only be reached over the private vault socket. */
export function isVaultLogicalEnvId(value: string): boolean {
  return value.startsWith(VAULT_ENV_PREFIX);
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

/** Profile-level approval list: exact hosts only, no wildcard. */
export function normalizeCredentialHosts(values: readonly string[] | undefined): string[] {
  if (values === undefined) return [];
  const hosts: string[] = [];
  for (const value of values) {
    const host = normalizeVaultHost(value, 'vaultCredentialHosts entry');
    if (hosts.includes(host)) throw planError(`vaultCredentialHosts contains a duplicate: ${host}.`);
    hosts.push(host);
  }
  return hosts;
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

function compileAllowedDomains(hosts: readonly string[], deployment: VaultDeployment): string[] {
  const entries: string[] = [];
  for (const host of hosts) {
    const ports = VAULT_PORTS.filter((port) =>
      deployment.allowedDomains.some((entry) => deploymentCovers(entry, host, port)),
    );
    if (ports.length === 0) throw planError('an allowed_domains host has no HTTPS port allowed by the deployment.');
    for (const port of ports) entries.push(`${host}:${port}`);
  }
  return entries;
}

/** 仅编译预检元数据；空计划保留显式空出网列表，连接许可不等于注入许可。 */
export function compileVaultPlan(request: VaultPlanRequest, deployment: VaultDeployment): CompiledVaultPlan {
  if (!Array.isArray(request.credentials) || request.credentials.length > MAX_VAULT_CREDENTIALS)
    throw planError(`credentials must contain at most ${MAX_VAULT_CREDENTIALS} entries.`);
  const explicit = uniqueHosts(request.allowedDomains, 'allowed_domains', MAX_VAULT_ALLOWED_DOMAINS);
  const declaredHosts = new Set<string>();
  const credentials = request.credentials.map((credential): VaultCredentialSpec => {
    if (credential === null || typeof credential !== 'object') throw planError('each credential must be an object.');
    const hosts = uniqueHosts(credential.allowedHosts, 'credential allowed_hosts', MAX_VAULT_CREDENTIAL_HOSTS);
    if (credential.networking === 'limited') {
      if (hosts.length === 0) throw planError('limited credentials require at least one allowed_hosts entry.');
      for (const host of hosts) declaredHosts.add(host);
      return { name: credential.name, injectHosts: hosts };
    }
    if (credential.networking !== 'unrestricted') throw planError('credential networking must be limited or unrestricted.');
    if (hosts.length > 0 || explicit.length === 0)
      throw planError('unrestricted credentials require explicit allowed_domains and must not declare allowed_hosts.');
    return { name: credential.name, injectHosts: explicit };
  });
  const hosts = request.allowedDomains === undefined ? [...declaredHosts] : explicit;
  const allowedDomains = compileAllowedDomains(hosts, deployment);
  return { hosts, allowedDomains, credentials: validateCredentialSpecs(credentials, deployment, new Set(hosts)) };
}

/** 核对提交的计划，不推导、补齐或扩大其中的任何端点。 */
export function validateCompiledVaultPlan(input: unknown, deployment: VaultDeployment): CompiledVaultPlan {
  const parsed = compiledVaultPlanSchema.safeParse(input);
  if (!parsed.success)
    throw planError('compiled plan must contain only hosts, allowedDomains and credential declarations.');
  const plan = parsed.data;
  const connected = validateCompiledEndpoints(plan.allowedDomains, deployment.allowedDomains);
  const hosts = new Set(plan.hosts);
  if (hosts.size !== plan.hosts.length || hosts.size !== connected.size || !plan.hosts.every((host) => connected.has(host)))
    throw planError('compiled hosts do not match the allowedDomains endpoints.');
  validateCredentialSpecs(plan.credentials, deployment, connected);
  return plan;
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
 * Decode the framed start payload.
 *
 * Layout (big-endian): `PVF1`, u16 count, then per credential a u16 name
 * length, name bytes, u32 value length, value bytes. Frames are capped at
 * 512 KiB, every length is bounds-checked, duplicate names and trailing bytes
 * are rejected, and values must already be printable ASCII. Errors are fixed
 * strings; frame content is never reflected.
 */
export function decodeVaultFrame(frame: Uint8Array): Record<string, string> {
  const buffer = Buffer.isBuffer(frame) ? frame : Buffer.from(frame.buffer, frame.byteOffset, frame.byteLength);
  const invalid = (): SandboxError => planError('vault start frame is malformed or out of bounds.');
  if (buffer.byteLength < FRAME_MAGIC.length + 2 || buffer.byteLength > MAX_VAULT_FRAME_BYTES) throw invalid();
  if (!buffer.subarray(0, FRAME_MAGIC.length).equals(FRAME_MAGIC)) throw invalid();
  let offset = FRAME_MAGIC.length;
  const count = buffer.readUInt16BE(offset);
  offset += 2;
  if (count > MAX_VAULT_CREDENTIALS) throw invalid();
  const values: Record<string, string> = {};
  for (let index = 0; index < count; index += 1) {
    if (offset + 2 > buffer.byteLength) throw invalid();
    const nameLength = buffer.readUInt16BE(offset);
    offset += 2;
    if (nameLength === 0 || nameLength > 128 || offset + nameLength > buffer.byteLength) throw invalid();
    const nameBytes = buffer.subarray(offset, offset + nameLength);
    offset += nameLength;
    if (offset + 4 > buffer.byteLength) throw invalid();
    const valueLength = buffer.readUInt32BE(offset);
    offset += 4;
    if (valueLength === 0 || valueLength > MAX_CREDENTIAL_VALUE_BYTES) throw invalid();
    if (offset + valueLength > buffer.byteLength) throw invalid();
    const valueBytes = buffer.subarray(offset, offset + valueLength);
    offset += valueLength;
    for (const byte of nameBytes) {
      if (byte < 0x21 || byte > 0x7e) throw invalid();
    }
    for (const byte of valueBytes) {
      if (byte < 0x20 || byte > 0x7e) throw invalid();
    }
    const name = nameBytes.toString('ascii');
    assertVaultSecretName(name);
    if (Object.hasOwn(values, name)) throw invalid();
    values[name] = valueBytes.toString('ascii');
  }
  if (offset !== buffer.byteLength) throw invalid();
  return values;
}

/** Zero a frame buffer that this process owns. */
export function wipeVaultBytes(bytes: Uint8Array | undefined): void {
  if (bytes !== undefined) bytes.fill(0);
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
