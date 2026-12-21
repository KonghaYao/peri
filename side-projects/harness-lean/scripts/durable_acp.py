"""Probe Peri 5.9.1 ACP v2 recovery using only Python 3.10+ on POSIX.

Run python3 scripts/durable_acp.py /absolute/path/to/peri. Each scenario
uses a new HOME, working directory, SQLite database and loopback provider.
Only the spawned ACP processes are killed. This script expects a documented
counterexample on 5.9.1: two hosts can have overlapping recovery requests.
The single-host burst has multiple outstanding RPCs on one connection. It
does not assume parallel execution inside the server or prove future silence. The final Stop control injects a late SQL write
offline in the disposable DB, using the Rust source from this checkout.
"""
import argparse
import asyncio
from contextlib import asynccontextmanager, closing
from hashlib import sha256
import json
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
from uuid import uuid4

QUIET = 2.0
RECOVERY = "会话从中断后的已提交历史继续"


def expect(actual, expected, label):
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected!r}, got {actual!r}")


def environment(root):
    return {"HOME": str(root), "TMPDIR": str(root), "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}


class Model:
    """Hold each main request open until its client disconnects."""

    def __init__(self):
        self.calls = []
        self.titles = 0
        self.live_calls = set()
        self.errors = []

    @property
    def live(self):
        return len(self.live_calls)

    async def handle(self, reader, writer):
        try:
            head = (await reader.readuntil(b"\r\n\r\n")).decode().split("\r\n")
            headers = dict(line.lower().split(":", 1) for line in head[1:] if line)
            req = json.loads(await reader.readexactly(int(headers["content-length"])))
            expect(head[0].split()[:2], ["POST", "/v1/chat/completions"], "model route")
            text = json.dumps(req["messages"], ensure_ascii=False)
            if "<session_title_directive>" in text:
                expect(req["model"], "fixture-title", "title alias")
                self.titles += 1
                writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                             b"Connection: close\r\n\r\n"
                             b'data: {"id":"title","choices":[{"delta":{"content":"Title"},'
                             b'"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
                await writer.drain()
            else:
                expect(req["model"], "fixture-main", "main alias")
                index = len(self.calls)
                self.calls.append((req["metadata"]["session_id"], text))
                self.live_calls.add(index)
                try:
                    await reader.read()
                finally:
                    self.live_calls.remove(index)
        except Exception as error:
            self.errors.append(repr(error))
        finally:
            writer.close()

    async def wait(self, predicate, label):
        deadline = asyncio.get_running_loop().time() + 12
        while not predicate():
            expect(self.errors, [], "model errors")
            if asyncio.get_running_loop().time() > deadline:
                raise RuntimeError(f"Timeout waiting for {label}, calls={len(self.calls)}, live={self.live}")
            await asyncio.sleep(0.02)


class ACP:
    def __init__(self, proc):
        self.proc = proc
        self.seq = 0

    async def rpc(self, method, params, count=1):
        # Write the entire burst before reading any reply. Reply order is free.
        ids = range(self.seq + 1, self.seq + count + 1)
        self.seq += count
        lines = [dict(jsonrpc="2.0", id=i, method=method, params=params) for i in ids]
        self.proc.stdin.write(b"".join(json.dumps(r).encode() + b"\n" for r in lines))
        await self.proc.stdin.drain()
        replies = {}
        while len(replies) < count:
            msg = json.loads(await self.proc.stdout.readline())
            if "id" not in msg:
                continue  # Session updates and replay are not proof of model invocation.
            i = msg["id"]
            expect(i in ids and i not in replies, True, "unexpected ACP reply")
            replies[i] = msg
        return [replies[i] for i in ids]

    async def resume(self, params, count, recovered, allow_busy=False):
        sid = params["sessionId"]
        busy = 0
        reports = []
        for msg in await self.rpc("session/resume", params, count):
            if "error" in msg:
                err = msg["error"]
                expect((allow_busy, err["code"], err["data"]["reason"], err["data"]["sessionId"]),
                       (True, -32020, "session_busy", sid), f"unexpected rejection {err}")
                busy += 1
                continue
            view = msg["result"].get("_meta", {}).get("peri.recovery")
            if view is not None:
                expect((view["status"], view["executionBlocked"], view["failures"]),
                       ("ok", False, []), "recovery status")
                expect((view["rootThreadId"], view["enteredThreadId"], view["recovered"]),
                       (sid, sid, [sid]), "recovery target")
                reports.append(msg["id"])
        expect(len(reports), recovered, "admission reports")
        print(f"pid={self.proc.pid} resumes={count} recovered={len(reports)} "
              f"busy={busy} ok_without_report={count - busy - len(reports)}", flush=True)

    async def stop(self, sid):
        # Session-wide notification. The SQLite write, not stdin drain, is the barrier.
        msg = dict(jsonrpc="2.0", method="session/cancel", params={"sessionId": sid})
        self.proc.stdin.write(json.dumps(msg).encode() + b"\n")
        await self.proc.stdin.drain()


@asynccontextmanager
async def host(binary, root):
    proc = await asyncio.create_subprocess_exec(
        binary, "--db-path", root / "threads.db", "acp", "--cwd", root,
        env=environment(root), cwd=root, stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE, stderr=subprocess.DEVNULL, limit=8 * 1024 * 1024)
    try:
        acp = ACP(proc)
        init, = await acp.rpc("initialize", {
            "protocolVersion": 2, "info": {"name": "durable-acp", "version": "1"},
            "capabilities": {"_meta": {"peri.extensions": True}},
        })
        expect(init["result"]["protocolVersion"], 2, "ACP version")
        expect(init["result"]["capabilities"]["_meta"]["peri.extensions"], True, "extensions")
        yield acp
    finally:
        if proc.returncode is None:
            proc.kill()
        await proc.communicate()
        expect(proc.returncode, -signal.SIGKILL, "process exit")


def snapshot(root):
    uri = (root / "threads.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("BEGIN")
        threads = db.execute("SELECT id, agent_status, work_state FROM threads").fetchall()
        mq = db.execute("SELECT thread_id, id, source, kind FROM thread_mq").fetchall()
        rows = db.execute("SELECT thread_id, message_id, role, content FROM messages "
                          "WHERE excluded=0 ORDER BY rowid").fetchall()
        return threads, mq, rows


async def exercise(binary, root, model, cross_host):
    prompt = f"Recovery marker {uuid4()}"
    history = []

    def checkpoint(state, entries, live_calls):
        threads, mq, rows = snapshot(root)
        expect(threads, [(sid, "active", state)], "root state")
        expect(mq, [], "pending MQ at checkpoint")
        expect(rows[:len(history)], history, "committed history prefix")
        history[:] = rows
        users, reminders = [], []
        for owner, key, role, content in rows:
            expect(owner, sid, "history owner")
            if role == "user":
                users.append((key, json.loads(content)["message"]["content"]))
            elif role == "system_reminder":
                r = json.loads(content)["reminder"]
                if r["source"] == "session_recovery":
                    expect((r["kind"], r["metadata"]["thread_id"], RECOVERY in r["body"]),
                           ("entry", sid, True), "recovery reminder")
                    reminders.append(key)
        expect(users, [(message_id, [{"type": "text", "text": prompt}])], "original user input")
        expect((len(reminders), len(set(reminders))), (entries, entries), "fresh entry IDs")
        expect(model.errors, [], "model errors")
        expect((len(model.calls), model.live_calls), (entries + 1, live_calls), "main calls and open sockets")
        for n, (owner, text) in enumerate(model.calls):
            expect((owner, text.count(prompt), text.count(RECOVERY)), (sid, 1, n), "model history")
        print(f"session={sid} state={state} mq=0 entries={reminders} "
              f"main={len(model.calls)} live={model.live} live_calls={sorted(model.live_calls)} "
              f"titles={model.titles}", flush=True)

    async with host(binary, root) as first:
        new, = await first.rpc("session/new", {"cwd": str(root)})
        sid = new["result"]["sessionId"]
        accepted, = await first.rpc("session/prompt", {
            "sessionId": sid, "prompt": [{"type": "text", "text": prompt}],
        })
        message_id = accepted["result"]["messageId"]
        await model.wait(lambda: model.calls, "first main request")
        checkpoint("working", 0, {0})
    await model.wait(lambda: not model.live, "original process disconnect")
    checkpoint("working", 0, set())

    params = {"sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}}
    async with host(binary, root) as second:
        await second.resume(params, 1 if cross_host else 6, 1, allow_busy=not cross_host)
        await model.wait(lambda: len(model.calls) >= 2, "first recovery request")
        checkpoint("working", 1, {1})
        if cross_host:
            # Ordered overlap: the first recovery has consumed its reminder, but
            # the model is still waiting. A second host sees the same working root.
            async with host(binary, root) as third:
                await third.resume(params, 1, 1)
                await model.wait(lambda: len(model.calls) >= 3, "second host recovery request")
                await asyncio.sleep(QUIET)
                checkpoint("working", 2, {1, 2})
            # Terminate only the third process. Its socket must disappear while
            # the first recovery (index 1) stays open without a replacement.
            await model.wait(lambda: model.live_calls == {1}, "third host disconnect")
            await asyncio.sleep(QUIET)
            expect(second.proc.returncode, None, "first recovery host still running")
            checkpoint("working", 2, {1})
            print("COUNTEREXAMPLE: two live recovery requests for the same root across hosts")
            return

        await second.resume(params, 4, 0, allow_busy=True)
        await asyncio.sleep(QUIET)
        checkpoint("working", 1, {1})
        await second.stop(sid)
        await model.wait(lambda: snapshot(root)[0] == [(sid, "active", "stopped")], "durable Stop")
        await model.wait(lambda: not model.live, "model cancellation")
        checkpoint("stopped", 1, set())

    checkpoint("stopped", 1, set())
    async with host(binary, root) as third:
        await third.resume(params, 3, 0)
        await asyncio.sleep(QUIET)
        checkpoint("stopped", 1, set())
        print(f"Single host: one recovery. Cold reopen after Stop: no new calls in {QUIET}s")

    # Synthetic counterfactual, only after the natural stopped reentry
    # and after every ACP process has exited. This checks the SQL and the
    # NEXT admission. It cannot establish reachability of a Rust race.
    path = (Path(__file__).resolve().parents[3] /
            "peri-resources/src/sessions/sqlite_store/session_rows.rs")
    writes = re.findall(r'sqlx::query\("(UPDATE threads SET work_state = [^"]+)"\)',
                        path.read_text(encoding="utf-8"))
    expect(writes, ["UPDATE threads SET work_state = ?1 WHERE id = ?2"], "work-state statement")
    with closing(sqlite3.connect(root / "threads.db")) as db:
        expect(db.execute(writes[0], ("working", sid)).rowcount, 1, "injected stale write")
        db.commit()
    print("SYNTHETIC: applied the repository's Working SQL offline after durable Stop")
    checkpoint("working", 1, set())
    async with host(binary, root) as fourth:
        await fourth.resume(params, 1, 1)
        await model.wait(lambda: len(model.calls) >= 3, "admission after injected stale write")
        checkpoint("working", 2, {2})


async def scenario(binary, root, test, *args):
    model = Model()
    async with await asyncio.start_server(model.handle, "127.0.0.1", 0) as server:
        port = server.sockets[0].getsockname()[1]
        settings = {"config": {"active_alias": "opus", "providers": [{
            "id": "local", "type": "openai", "apiKey": "test-only",
            "baseUrl": f"http://127.0.0.1:{port}/v1",
            "models": {"opus": "fixture-main", "haiku": "fixture-title"},
        }]}}
        (root / ".peri").mkdir(exist_ok=True)
        (root / ".peri/settings.json").write_text(json.dumps(settings), encoding="utf-8")
        await test(binary, root, model, *args)
        await model.wait(lambda: not model.live, "all clients disconnected")
        expect(model.errors, [], "model errors after shutdown")
        return len(model.calls)


def read_binary(description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        version = subprocess.check_output([binary, "--version"], env=environment(root),
                                          cwd=root, text=True, timeout=10).strip()
        print(f"{version} sha256={sha256(binary.read_bytes()).hexdigest()} quiet={QUIET}s")
        if version != "peri 5.9.1":
            print("Different version. Review deviations from the Peri 5.9.1 observations.")
    return binary


if __name__ == "__main__":
    binary = read_binary(__doc__)
    for cross_host in (False, True):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            run = scenario(binary, root, exercise, cross_host)
            expect(asyncio.run(asyncio.wait_for(run, 60)), 3, "main calls through shutdown")
