// Verify each run first. Compare normalized facts only after both passed;
// generated IDs, timing, pagination polls and physical placement may differ.
import assert from 'node:assert/strict';
import fs from 'node:fs';

const [mini, cluster] = process.argv.slice(2).map(p => JSON.parse(fs.readFileSync(p, 'utf8')));
assert.equal(mini.mode, 'mini');
assert.equal(cluster.mode, 'cluster');
assert.equal(mini.sdk, cluster.sdk);
assert.equal(mini.sha256, cluster.sha256, 'use one full build when comparing runtime modes');

function normalized(run) {
  assert.equal(run.passed, true);
  assert.ok(run.cases.every(entry => entry.passed));
  assert.equal(run.lifecycle.filter(entry => entry.signal === 'SIGKILL').length, 1);
  const width = run.mode === 'mini' ? 1 : 2;
  assert.equal(run.lifecycle.filter(entry => entry.code === 0).length, width);
  assert.equal(new Set(run.lifecycle.map(({ pid }) => pid)).size, width + 1);
  const get = name => {
    const entry = run.cases.find(item => item.name === name);
    assert.ok(entry?.observed, 'missing ' + name);
    return entry.observed;
  };
  const owner = get('kill active owner and recover');
  assert.equal(owner.owner === owner.survivor, width === 1);
  assert.equal(run.calls.find(c => c.key === 'kill').node, owner.owner);
  assert.equal(run.calls.find(c => c.key === 'resume').node, owner.survivor);
  assert.notEqual(owner.old, owner.replacement);
  const contention = get('manual automation isolation and contention');
  const load = get('parallel turns and deletion');
  assert.equal(load.serial.total, 8);
  assert.equal(load.serial.concurrency, 1);
  assert.equal(load.concurrency, 8);
  const create = get('SDK streaming create and finalResult');
  const reconnect = get('disconnect, resume and pagination');
  const admission = get('concurrent admission and isolation');
  const both = get('shared stream budget, release and fanout');
  const discard = run.requests.filter(r => r.discarded);
  assert.deepEqual(discard.map(d => d.status), [202]);
  const calls = run.calls
    .filter(({ key }) => key !== 'woke')
    .map(({ key, tags, answered, disconnected }) => ({ key, tags, answered, disconnected }))
    .sort((x, y) => x.key.localeCompare(y.key));
  assert.equal(calls.length, new Set(calls.map(c => c.key)).size);
  const closure = get('shutdown with no retained work');
  assert.equal(closure.length, width);
  for (const snapshot of closure) {
    assert.equal(snapshot.scheduling.live_hosts, 0);
    assert.equal(snapshot.work.managed_tasks, 0);
    assert.equal(snapshot.streams.subscribers, 0);
  }
  return {
    cases: run.cases.map(c => c.name).filter(name => name !== 'idle collection and reattach'),
    dispositions: admission.dispositions.toSorted(),
    cancel: get('cancel and retry stale control').statuses,
    cursor: [reconnect.checkpoint, ...reconnect.seqs],
    fanout: [both.readers, both.rejected, both.reconnected],
    lostAck: get('lost acknowledgement before SDK delivery').retry,
    manual: { created: contention.created.length, busy: contention.busy.outcomes.map(x => x[1]).sort() },
    load: { serial: load.serial.total, total: load.total, concurrency: load.concurrency },
    interruptedError: owner.error, final: { lifecycle: create.lifecycle, output: create.output }, calls,
  };
}
const common = normalized(mini);
assert.deepEqual(common, normalized(cluster));
assert.equal(mini.calls.filter(c => c.key === 'woke' && c.answered).length, 1);
assert.equal(cluster.calls.filter(c => c.key === 'woke').length, 0);
console.log(JSON.stringify({ passed: true, sha256: mini.sha256, sdk: mini.sdk, common }, null, 2));
