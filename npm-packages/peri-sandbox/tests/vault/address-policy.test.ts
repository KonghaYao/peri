import assert from 'node:assert/strict';
import type { LookupAddress } from 'node:dns';
import { isIP } from 'node:net';
import { join } from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { policyFor } from '../../src/runtime/policy.js';
import { srtRuntime } from '../../src/runtime/srt.js';
import { compileVaultPlan } from '../../src/vault/credentials.js';

interface Network {
  allowedDomains: string[];
  deniedResolvedAddresses?: string[];
  vaultApprovedAddresses?: string[];
}

interface AddressGuard {
  permits(host: string, address: string, port: number): boolean;
  lookupFor(
    port: number,
  ): (
    hostname: string,
    options: { all: true },
    callback: (error: NodeJS.ErrnoException | null, addresses: LookupAddress[]) => void,
  ) => void;
}

const HOST = 'api.example.com';
const APPROVED = '10.20.30.40';
const CONNECTION_ONLY = '192.168.20.21';
const profile = {
  allowedDomains: [HOST, 'localhost:443', `${APPROVED}:443`, `${CONNECTION_ONLY}:443`],
  vaultCredentialHosts: [HOST, APPROVED],
  runtimeReadPaths: [],
  memoryMax: '1G',
  tasksMax: 32,
  cpuQuota: '100%',
};
const sandboxRoot = '/nonexistent-peri-address-probe';
const inputs = {
  sandboxesRoot: sandboxRoot,
  sandboxId: `sbx_${'b'.repeat(32)}`,
  workspacePath: join(sandboxRoot, 'workspace'),
  homePath: join(sandboxRoot, 'home'),
  periPath: process.execPath,
  profile,
};

test('生成的 Vault 策略经 SRT 解析后，在离线地址守卫中按地址和端口拒绝或批准', async () => {
  const srtModule = (name: string) => pathToFileURL(join(srtRuntime().packageRoot, 'dist', 'sandbox', name)).href;
  const { SandboxRuntimeConfigSchema } = (await import(srtModule('sandbox-config.js'))) as {
    SandboxRuntimeConfigSchema: { parse(input: unknown): { network: Network } };
  };
  const { createResolvedAddressGuard } = (await import(srtModule('resolved-address-guard.js'))) as {
    createResolvedAddressGuard(
      options: Network & {
        resolve: (
          host: string,
          options: { all: true },
          callback: (error: null, addresses: LookupAddress[]) => void,
        ) => void;
        localAddresses: () => string[];
      },
    ): AddressGuard;
  };
  const { credentials, allowedDomains } = compileVaultPlan(
    {
      allowedDomains: [HOST, 'localhost', APPROVED, CONNECTION_ONLY],
      credentials: [{ name: 'TOKEN_A', networking: 'limited', allowedHosts: [HOST, APPROVED] }],
    },
    { allowedDomains: profile.allowedDomains, credentialHosts: profile.vaultCredentialHosts },
  );
  const network = SandboxRuntimeConfigSchema.parse(
    JSON.parse(policyFor({ ...inputs, vault: { credentials, allowedDomains } }).json),
  ).network;
  assert.ok(network.deniedResolvedAddresses?.length);
  assert.deepEqual(network.vaultApprovedAddresses, [`${APPROVED}:443`]);
  const ordinary = SandboxRuntimeConfigSchema.parse(JSON.parse(policyFor(inputs).json)).network;
  assert.equal(ordinary.deniedResolvedAddresses, undefined);
  assert.equal(ordinary.vaultApprovedAddresses, undefined);

  let answers: LookupAddress[] = [];
  const guard = createResolvedAddressGuard({
    ...network,
    localAddresses: () => [],
    resolve: (_host, options, callback) => {
      assert.equal(options.all, true);
      callback(null, answers);
    },
  });
  const lookup = (host: string, port: number, ...addresses: string[]) => {
    answers = addresses.map((address) => ({ address, family: isIP(address) }));
    return new Promise<LookupAddress[]>((resolve, reject) => {
      guard.lookupFor(port)(host, { all: true }, (error, result) => (error ? reject(error) : resolve(result)));
    });
  };
  const denied = { code: 'ERR_SRT_RESOLVED_ADDRESS_DENIED' };
  for (const address of [
    '127.0.0.1',
    '::1',
    '169.254.169.254',
    'fe80::1',
    '10.1.2.3',
    '172.16.20.30',
    CONNECTION_ONLY,
    '100.64.1.2',
    'fd12::1',
    '::ffff:10.1.2.3',
  ]) {
    await assert.rejects(lookup(HOST, 443, address), denied, address);
  }
  await assert.rejects(lookup('localhost', 443, '127.0.0.1'), denied);
  await assert.rejects(lookup(HOST, 8443, APPROVED), denied);
  assert.equal(guard.permits(CONNECTION_ONLY, CONNECTION_ONLY, 443), false);
  assert.equal(guard.permits(APPROVED, APPROVED, 443), true);
  assert.deepEqual(await lookup(HOST, 443, APPROVED), [{ address: APPROVED, family: 4 }]);
  assert.deepEqual(await lookup(HOST, 443, '10.1.2.3', '1.1.1.1', '2606:4700:4700::1111'), [
    { address: '1.1.1.1', family: 4 },
    { address: '2606:4700:4700::1111', family: 6 },
  ]);
});
