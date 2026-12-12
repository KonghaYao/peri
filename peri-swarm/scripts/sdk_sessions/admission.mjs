// Exercise failures against a real gateway backed by two disposable databases.
// Raw HTTP lets us submit intentionally malformed variants the SDK cannot type.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { apiKey, cleanup, evidence, healthy, nodes, start, stop } from '../distributed/fixture.mjs';

const [gateway] = nodes;
const cases = [];
const privateValue = 'payload-not-for-errors';

async function reject(name, method, path, { status, code, param = null, body }) {
  const startMs = performance.now();
  const response = await fetch(`${gateway.origin}/v1/agents/sessions${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${apiKey}`,
      'Content-Type': 'application/json',
      'OpenAI-Beta': 'agents=v1',
    },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(5000),
  });
  assert.equal(response.status, status, name);
  const text = await response.text();
  assert.ok(!text.includes(privateValue) && !text.includes(apiKey), name);
  const { error } = JSON.parse(text);
  assert.equal(error.type, 'invalid_request_error', name);
  assert.equal(error.code, code, name);
  assert.equal(error.param, param, name);
  assert.ok(error.message.length > 0, name);
  cases.push({ name, status, code, param, ms: Math.round(performance.now() - startMs) });
}

async function rejectBeforeCreate() {
  await reject('unenforced budget', 'POST', '', {
    status: 422, code: 'unsupported_contract', param: 'spend_control.limit',
    body: { spend_control: { limit: 100 } },
  });
  await reject('stream options without streaming', 'POST', '', {
    status: 400, code: 'invalid_input', param: 'stream_options',
    body: { stream_options: { include_obfuscation: false } },
  });
  await reject('invalid stream option', 'POST', '', {
    status: 400, code: 'invalid_input', param: 'stream_options.include_obfuscation',
    body: { stream: true, stream_options: { include_obfuscation: 2 } },
  });
  await reject('invalid UTF-8 id', 'GET', '/%FF', { status: 400, code: 'invalid_input' });
  await reject('duplicate decoded query parameter', 'GET', '?limit=1&%6cimit=2', {
    status: 400, code: 'invalid_query', param: 'limit',
  });
  await reject('unsupported method', 'PATCH', '', { status: 405, code: 'method_not_allowed' });
  await reject('deserialization privacy', 'POST', '', {
    status: 400, code: 'invalid_request', body: { stream: privateValue },
  });
  await reject('conflicting tool grants', 'POST', '', {
    status: 400, code: 'invalid_input', param: 'tools',
    body: {
      agent: { tools: null },
      tools: [{ type: 'mcp', server_label: 'example', server_url: 'https://example.invalid/mcp' }],
    },
  });
  const empty = await gateway.api.sessions.list();
  assert.equal(empty.data.length, 0, 'rejected create persisted a session');
}

async function rejectOnExistingSession() {
  const session = await gateway.api.sessions.create({
    agent: { model: 'stub-model' }, environment: { type: 'none' },
    spend_control: { limit: null }, review: 'none',
  });
  assert.deepEqual(session.spend_control, { limit: null, consumed: null });
  const id = `/${session.id}`;
  const events = `${id}/events`;
  await reject('null events cannot fall back to native input', 'POST', events, {
    status: 400, code: 'invalid_input', param: 'events',
    body: { events: null, inputId: randomUUID(), text: privateValue },
  });
  await reject('invalid text block', 'POST', events, {
    status: 400, code: 'invalid_input', param: 'events[0].input[0].content[0].text',
    body: {
      events: [{
        type: 'agent.session.input.message',
        input: [{ role: 'user', content: [{ type: 'input_text', text: { bad: privateValue } }] }],
      }],
    },
  });
  await reject('inconsistent cursors', 'GET', `${events}?after=1&afterSeq=2`, {
    status: 400, code: 'conflicting_cursor',
  });
  await reject('sequence overflow', 'GET', `${events}?after=9223372036854775808`, {
    status: 400, code: 'invalid_query',
  });
  await reject('no partial update under an unsupported budget', 'POST', id, {
    status: 422, code: 'unsupported_contract', param: 'spend_control.limit',
    body: { spend_control: { limit: 100 }, metadata: { rejected: 'never persist' } },
  });
  const after = await gateway.api.sessions.retrieve(session.id);
  assert.equal(after.lastItemSeq, session.lastItemSeq);
  assert.deepEqual(after.metadata, session.metadata);
  assert.equal((await gateway.api.sessions.turns.list(session.id)).data.length, 0);
}

try {
  assert.equal(evidence.mode, 'mini');
  let providerCalls = 0;
  // Count any request even if its body cannot be parsed by the model stub.
  gateway.server.on('request', () => { providerCalls += 1; });
  await start(gateway);
  await rejectBeforeCreate();
  await rejectOnExistingSession();
  healthy();
  await stop(gateway);
  assert.equal(providerCalls, 0, 'rejected request invoked the provider');
  console.log(JSON.stringify({
    ok: true, sdk: evidence.sdk, gatewaySha256: evidence.sha256,
    mode: evidence.mode, providerCalls, cases,
  }, null, 2));
} finally {
  await cleanup();
}
