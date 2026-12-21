"""Probe a pending recovery reminder across process deaths on Peri 5.9.1.

Run python3 scripts/durable_pending.py /absolute/path/to/peri on Linux with
Python 3.10+. Only add/drop a fault trigger on an isolated database, never
edit the queue, messages or work state. The recovered HTTP call stays open.
"""
import asyncio
from contextlib import closing
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
from uuid import uuid4

from durable_acp import QUIET, RECOVERY, expect, host, read_binary, scenario, snapshot


FAULT = """
CREATE TRIGGER block_recovery BEFORE INSERT ON messages
WHEN NEW.role = 'system_reminder'
 AND json_extract(NEW.content, '$.reminder.source') = 'session_recovery'
 AND json_extract(NEW.content, '$.reminder.kind') = 'entry'
BEGIN SELECT RAISE(ABORT, 'blocked recovery handoff'); END
"""


async def wait_for_error(client, sid):
    # A successful resume is just admission. Observe an actual failed turn.
    running = False
    while True:
        message = json.loads(await client.proc.stdout.readline())
        params = message.get("params", {})
        update = params.get("update", {})
        if (message.get("method") != "session/update" or params.get("sessionId") != sid
                or update.get("sessionUpdate") != "state_update"):
            continue
        if update["state"] == "running":
            running = True
        elif running and update["state"] == "idle":
            expect((update.get("stopReason"), update.get("error", {}).get("code")),
                   ("error", -32603), "failed turn after admission")
            return


def pending(db, sid):
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        rows = conn.execute("SELECT thread_id,id,enqueued_at,source,kind,policy_json,payload_json "
                            "FROM thread_mq").fetchall()
    expect(len(rows), 1, "only one pending reminder")
    owner, key, _, source, kind, _, payload = rows[0]
    expect((owner, source, kind), (sid, "session_recovery", "defer"), "pending MQ identity")
    data = json.loads(payload)
    reminder = data["reminder"]
    expect((data["id"], reminder["source"], reminder["kind"], reminder["metadata"]["thread_id"]),
           (key, source, "entry", sid), "reminder payload")
    expect(RECOVERY in reminder["body"], True, "recovery text")
    return rows[0]


async def exercise(binary, root, model):
    db = root / "threads.db"
    marker = f"Pending recovery {uuid4()}"
    async with host(binary, root) as first:
        new, = await first.rpc("session/new", {"cwd": str(root)})
        sid = new["result"]["sessionId"]
        ack, = await first.rpc("session/prompt", {
            "sessionId": sid, "prompt": [{"type": "text", "text": marker}],
        })
        await model.wait(lambda: model.calls, "initial request")
        expect(model.live_calls, {0}, "original request in flight")
    await model.wait(lambda: not model.live, "initial disconnect")
    threads, queue, history = snapshot(root)
    expect((threads, queue), ([(sid, "active", "working")], []), "crash state")
    expect([key for _, key, role, text in history if role == "user" and marker in text],
           [ack["result"]["messageId"]], "committed user input")
    expect(any(RECOVERY in row[3] for row in history), False, "no prior recovery")
    params = {"sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}}
    print(f"session={sid} initial=working original_request=1 mq=0")

    with closing(sqlite3.connect(db)) as conn:
        conn.execute(FAULT)
    original = None
    for attempt in range(1, 4):
        async with host(binary, root) as client:
            await client.resume(params, 1, 1)
            await asyncio.wait_for(wait_for_error(client, sid), 10)
            row = pending(db, sid)
            if original is None:
                original = row
            expect(row, original, "same pending ID, timestamp, policy and payload")
            expect(snapshot(root), (threads, [(sid, row[1], "session_recovery", "defer")], history),
                   "working root, pending reminder and unchanged history")
        # host() killed and reaped the process. Re-read the durable state.
        expect(pending(db, sid), original, "pending row after SIGKILL")
        expect(snapshot(root), (threads, [(sid, row[1], "session_recovery", "defer")], history),
               "post-crash state")
        expect((len(model.calls), model.errors), (1, []), "no main call during blocked handoff")
        print(f"blocked={attempt} acp=idle/error db=working mq_id={row[1]} "
              "new_history=0 recovery_calls=0")

    with closing(sqlite3.connect(db)) as conn:
        conn.execute("DROP TRIGGER block_recovery")
    async with host(binary, root) as client:
        await client.resume(params, 1, 1)
        await model.wait(lambda: len(model.calls) >= 2, "recovery request after fault removal")
        await asyncio.sleep(QUIET)
        expect((len(model.calls), model.live_calls), (2, {1}), "single recovery call")
        for n, (owner, text) in enumerate(model.calls):
            expect((owner, text.count(marker), text.count(RECOVERY)), (sid, 1, n), "model context")
        current, queue, rows = snapshot(root)
        expect((current, queue, rows[:len(history)]), (threads, [], history), "recovered state")
        expect(rows[len(history):], [(sid, original[1], "system_reminder", original[-1])],
               "exact pending ID and payload moved to history once")
    await model.wait(lambda: not model.live, "last disconnect")
    expect(snapshot(root), (threads, [], rows), "committed handoff after final SIGKILL")
    expect((len(model.calls), model.errors), (2, []), "no unexpected model traffic")
    print(f"unblocked db=working mq=0 history_id={original[1]} new_history=1 "
          f"recovery_calls=1 quiet={QUIET}s")


if __name__ == "__main__":
    binary = read_binary(__doc__)
    with TemporaryDirectory() as directory:
        run = scenario(binary, Path(directory).resolve(), exercise)
        expect(asyncio.run(asyncio.wait_for(run, 60)), 2, "main calls through shutdown")
