import assert from 'node:assert/strict';
import test from 'node:test';
import { SwarmError } from '../../src/swarm/errors.js';
import { parseAllowNonLoopback, parseSwarmBind } from '../../src/swarm/main.js';

function invalidConfig(value: string, policy: Parameters<typeof parseSwarmBind>[1] = {}): void {
  assert.throws(
    () => parseSwarmBind(value, policy),
    (error: unknown) =>
      error instanceof SwarmError && error.code === 'invalid_config' && /PERI_SWARM_BUN_BIND/.test(error.message),
  );
}

test('loopback binds stay the default without an opt-in or token', () => {
  for (const value of ['127.0.0.1:8081', 'localhost:8081', '[::1]:8081', ' 127.0.0.1:8081 ']) {
    const bind = parseSwarmBind(value);
    assert.equal(bind.port, 8081);
    assert(['127.0.0.1', 'localhost', '::1'].includes(bind.hostname));
  }
});

test('non-loopback bind is rejected without the explicit opt-in', () => {
  for (const value of ['0.0.0.0:8081', '[::]:8081', '192.168.1.5:8081']) {
    invalidConfig(value);
    invalidConfig(value, { token: 'outer-secret' });
  }
});

test('non-loopback bind is rejected without a non-empty token', () => {
  invalidConfig('0.0.0.0:8081', { allowNonLoopback: true });
  invalidConfig('[::]:8081', { allowNonLoopback: true, token: '' });
});

test('non-loopback bind is accepted with the opt-in and a token', () => {
  assert.deepEqual(parseSwarmBind('0.0.0.0:8081', { allowNonLoopback: true, token: 'outer-secret' }), {
    hostname: '0.0.0.0',
    port: 8081,
  });
  assert.deepEqual(parseSwarmBind('[::]:8081', { allowNonLoopback: true, token: 'outer-secret' }), {
    hostname: '::',
    port: 8081,
  });
});

test('bind opt-in accepts only explicit boolean values', () => {
  assert.equal(parseAllowNonLoopback(undefined), false);
  for (const value of ['1', 'true', 'TRUE', 'yes', 'on']) assert.equal(parseAllowNonLoopback(value), true);
  for (const value of ['0', 'false', 'no', 'off']) assert.equal(parseAllowNonLoopback(value), false);
  assert.throws(
    () => parseAllowNonLoopback('maybe'),
    (error: unknown) =>
      error instanceof SwarmError &&
      error.code === 'invalid_config' &&
      /PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK/.test(error.message),
  );
});
