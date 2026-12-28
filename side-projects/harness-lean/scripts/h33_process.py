"""Linux process comparison with the fixed H07 host trace, using a loopback model.

Pass a Peri binary and keep its resource bundle next to it. Uses only a fresh
temporary HOME, working directory and SQLite store. Unlike durable_acp.py
this tests post-#826 exclusion, then takeover, Stop and passive reentry.
"""
import asyncio
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

from durable_acp import QUIET, RECOVERY, expect, host, read_binary, scenario, snapshot


async def exercise(binary, root, model, expected):
    prompt = f"Recovery marker {uuid4()}"
    async with host(binary, root) as initial:
        created, = await initial.rpc("session/new", {"cwd": str(root)})
        sid = created["result"]["sessionId"]
        accepted, = await initial.rpc("session/prompt", {
            "sessionId": sid, "prompt": [{"type": "text", "text": prompt}]})
        original = accepted["result"]["messageId"]
        await model.wait(lambda: len(model.calls) == 1, "initial main request")
    await model.wait(lambda: not model.live, "initial disconnect")
    params = {"sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}}

    def check(index, state="working"):
        calls, live = expected[index]
        expect([len(model.calls)-1, model.live], [calls, live], "Lean starts/live")
        expect(model.live_calls, {calls} if live else set(), "live request identity")
        threads, mq, rows = snapshot(root)
        expect((threads, mq), ([(sid, "active", state)], []), "durable state and queue")
        expect([key for _, key, role, _ in rows if role == "user"], [original], "user ID")
        reminders = [key for _, key, role, msg in rows if role == "system_reminder" and
                     json.loads(msg)["reminder"]["source"] == "session_recovery"]
        expect((len(reminders),len(set(reminders))), (calls,calls), "reminder IDs")
        for n, (owner,text) in enumerate(model.calls):
            expect((owner, text.count(prompt), text.count(RECOVERY)), (sid,1,n), "history")
        print(f"checkpoint={index} recovery_starts={calls} live={live} state={state}")

    async with host(binary, root) as owner:
        await owner.resume(params, 1, 1)
        await model.wait(lambda: len(model.calls) >= 2, "owner")
        check(0)
        async with host(binary, root) as contender:
            await contender.resume(params, 1, 0)
            await asyncio.sleep(QUIET)
            expect(contender.proc.returncode, None, "contender alive")
            check(1)
    await model.wait(lambda: not model.live, "owner killed")
    check(2)
    async with host(binary, root) as successor:
        await successor.resume(params, 1, 1)
        await model.wait(lambda: len(model.calls) >= 3, "successor")
        check(3)
        await successor.stop(sid)
        await model.wait(lambda: snapshot(root)[0] == [(sid, "active", "stopped")], "durable Stop")
        await model.wait(lambda: not model.live, "Stop disconnect")
        check(4, "stopped")
    async with host(binary, root) as passive:
        await passive.resume(params, 3, 0)
        await asyncio.sleep(QUIET)
        check(4, "stopped")


if __name__ == "__main__":
    binary = read_binary(__doc__)
    out = subprocess.run(["lake","env","lean","-DwarningAsError=true","--stdin"], check=True,
                         cwd=Path(__file__).resolve().parents[1], capture_output=True, text=True,
                         input="import H33\n#eval IO.println (H33.checkpoints.map H33.observeHost)\n")
    expected = json.loads(out.stdout)
    expect(len(expected), 5, "checkpoint count")
    with TemporaryDirectory() as tmp:
        task = scenario(binary, Path(tmp).resolve(), exercise, expected)
        expect(asyncio.run(asyncio.wait_for(task, 60)), 3, "all calls through shutdown")
