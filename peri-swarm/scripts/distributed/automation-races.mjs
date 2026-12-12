// Work through the same SDK, gateway and actor paths as a client. Hold the
// winning provider stream until every competing invocation has a durable result.
import assert from 'node:assert/strict';
import { calls, gate, poll, prompt, started } from './fixture.mjs';

export async function automationRaces({ a, b, message, settled, items, turns, assertReply }) {
  const indices = Array.from({ length: 8 }, (_, i) => i);
  const gateway = i => i % 2 === 0 ? a : b;
  const run_at = Math.floor(Date.now() / 1000) + 3600;
  const create = (node, name, target) => node.api.automations.create({
    name, type: 'once', run_at, target,
  });
  const session = () => ({ environment: { type: 'none' }, agent: { model: 'stub-model' } });
  const invoke = async (node, id) => {
    const row = await node.api.automations.invocations.create(id);
    assert.equal(row.status, 'queued');
    assert.equal(row.automation_id, id);
    assert.equal(row.scheduled_at, null);
    return row.id;
  };
  const finished = (node, id, expected) => poll('manual deliveries ' + id, async () => {
    const rows = (await node.api.automations.invocations.list(id, { limit: 20 })).data;
    assert.ok(rows.length <= expected.length);
    if (rows.length !== expected.length || rows.some(row => row.status === 'queued')) return false;
    assert.deepEqual(rows.map(row => row.id).sort(), [...expected].sort());
    for (const row of rows) {
      assert.deepEqual(row.source, { type: 'manual' });
      assert.equal(row.scheduled_at, null);
    }
    return rows;
  }, 30000);

  const specs = await Promise.all(indices.map(i => {
    const key = 'manual-new-' + i;
    return create(gateway(i), key, { type: 'new_session', ...session(), input: message(key) });
  }));
  const ids = await Promise.all(specs.map((spec, i) => invoke(gateway(i + 1), spec.id)));
  const created = await Promise.all(specs.map(async (spec, i) => {
    const [row] = await finished(gateway(i), spec.id, [ids[i]]);
    assert.equal(row.status, 'completed', JSON.stringify(row));
    assert.ok(row.session_id);
    await settled(gateway(i + 1), row.session_id, 0);
    assert.equal((await turns(gateway(i), row.session_id)).length, 1);
    assertReply(await items(gateway(i + 1), row.session_id), 'manual-new-' + i);
    return { automation: spec.id, invocation: row.id, session: row.session_id };
  }));
  assert.equal(new Set(created.map(row => row.session)).size, indices.length);

  const { id } = await a.api.sessions.create(session());
  const key = 'manual-busy';
  const spec = await create(b, key, { type: 'existing_session', session_id: id, instructions: prompt(key) });
  const release = gate(key);
  let rows;
  try {
    const triggers = await Promise.all(indices.map(i => invoke(gateway(i), spec.id)));
    assert.equal(new Set(triggers).size, indices.length);
    await started(key);
    rows = await finished(a, spec.id, triggers);
    const completed = rows.filter(row => row.status === 'completed');
    const skipped = rows.filter(row => row.status === 'skipped');
    assert.equal(completed.length, 1, JSON.stringify(rows));
    assert.equal(completed[0].session_id, id);
    assert.equal(skipped.length, indices.length - 1, JSON.stringify(rows));
    for (const row of skipped) assert.equal(row.skip_reason, 'pending_delivery');
    assert.equal(calls(key).length, 1);
    assert.deepEqual(await finished(b, spec.id, triggers), rows);
    assert.equal((await b.api.automations.retrieve(spec.id)).run_at, run_at);
  } finally {
    release();
  }
  await settled(b, id, 0);
  assert.equal((await turns(a, id)).length, 1);
  assertReply(await items(b, id), key);
  return { created, busy: { id, automation: spec.id, outcomes: rows.map(row => [row.id, row.status]) } };
}
