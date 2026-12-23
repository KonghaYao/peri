"""Two independent POSIX hosts, one fresh PostgreSQL database, no public listener.

Run python3 scripts/durable_remote.py /absolute/path/to/peri owner on A and
the same command with observer on B, within 90 s. Both need psql and the
same PERI_TEST_POSTGRES_URL (postgresql://user:password@host:port/dbname,
optional ?sslmode=...). Only use a new empty database named peri_h075_
followed by 32 random lowercase hex digits. No pooler or shared /tmp.
Only Peri writes to the database. The probe leaves it for inspection.
"""
import argparse
import asyncio
from contextlib import asynccontextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import signal
from urllib.parse import unquote, urlsplit
from uuid import UUID, uuid5

from durable_acp import ACP, QUIET, RECOVERY, environment, scenario

URL_ENV = "PERI_TEST_POSTGRES_URL"


class ProbeError(Exception):
    """Only static diagnostics are safe for display."""


def check(condition, label):
    if not condition:
        raise ProbeError(label)


def database():
    # Parse a deliberately small DSN subset. No credentials in argv, diagnostics
    # or inherited connection defaults. psql and Peri must target the same DB.
    url = urlsplit(os.environ.get(URL_ENV, ""))
    check(url.scheme in ("postgresql", "postgres") and url.hostname and url.username
          and not url.fragment and re.fullmatch(r"/peri_h075_[0-9a-f]{32}", url.path)
          and re.fullmatch(r"[a-zA-Z0-9.-]+", url.hostname)
          and re.fullmatch(r"(?:sslmode=(?:disable|prefer|require|verify-ca|verify-full))?", url.query),
          "Expected an isolated peri_h075_<32 lowercase hex digits> PostgreSQL URL")
    return dict(PGHOST=url.hostname, PGPORT=str(url.port or 5432), PGDATABASE=url.path[1:],
                PGUSER=unquote(url.username), PGPASSWORD=unquote(url.password or ""),
                PGSSLMODE=url.query.removeprefix("sslmode=") or "prefer", PGCONNECT_TIMEOUT="8",
                PGOPTIONS="-c default_transaction_read_only=on -c statement_timeout=5000")


class Monitor:
    """A direct, read-only psql session. Phase names disappear on disconnect."""

    def __init__(self, proc, role):
        self.proc, self.role = proc, role

    async def query(self, sql):
        # All queries return one row, one line. No user input is interpolated.
        self.proc.stdin.write((sql + ";\n").encode())
        await self.proc.stdin.drain()
        row = await asyncio.wait_for(self.proc.stdout.readline(), 12)
        check(row, "psql failed; check URL, server, privileges and public schema")
        return row.decode().strip()

    async def signal(self, phase):
        name = f"h075-{self.role}-{phase}"
        result = await self.query(f"SELECT set_config('application_name','{name}',false)")
        check(result == name, "control connection lost")

    async def wait(self, phase, *, gone=False):
        peer = "observer" if self.role == "owner" else "owner"
        print(f"waiting for {peer} {phase}{' to disconnect' if gone else ''}", flush=True)
        for _ in range(360):
            count = await self.query(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                f"AND usename=current_user AND application_name='h075-{peer}-{phase}'")
            check(count in {"0", "1"}, "duplicate peer")
            if count == ("0" if gone else "1"):
                return
            await asyncio.sleep(0.25)
        raise ProbeError("peer phase timeout")

    async def snapshot(self, root, owner_id, marker, entries):
        result = await self.query("""
            SELECT json_build_array(
                (SELECT json_agg(json_build_array(t.id,t.agent_status,t.work_state,t.cwd,w.machine_id))
                   FROM threads t JOIN workspaces w ON t.workspace_id=w.id),
                (SELECT count(*) FROM thread_mq),
                (SELECT json_agg(json_build_array(message_id,role,content,excluded) ORDER BY rowid)
                   FROM messages))
        """)
        threads, mq, messages = json.loads(result)
        check(threads and len(threads) == 1 and mq == 0, "expected one thread and empty MQ")
        sid, *facts = threads[0]
        check(facts == ["active", "working", str(root), owner_id], "wrong owner, cwd or work state")
        users = [json.loads(body)["message"]["content"]
                 for _, role, body, excluded in messages if role == "user" and not excluded]
        reminders = [json.loads(body)["reminder"] for _, role, body, excluded in messages
                     if role == "system_reminder" and not excluded]
        check(users == [[{"type": "text", "text": marker}]], "missing or duplicate input")
        check(sum(r["source"] == "session_recovery" for r in reminders) == entries,
              "unexpected recovery reminder count")
        return sid, messages


@asynccontextmanager
async def monitor(root, settings, role):
    proc = await asyncio.create_subprocess_exec(
        "psql", "-XAtqw", "-v", "ON_ERROR_STOP=1", cwd=root,
        env={**environment(root), "PATH": os.environ["PATH"], **settings},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL, limit=8 * 1024 * 1024)
    try:
        db = Monitor(proc, role)
        check(await db.query("SELECT current_database()") == root.name, "database mismatch")
        check(await db.query("""
            SELECT current_schema()='public' AND NOT EXISTS (
                SELECT 1 FROM pg_namespace WHERE left(nspname,3)<>'pg_'
                    AND nspname NOT IN ('public','information_schema'))
                AND NOT EXISTS (SELECT 1 FROM pg_class WHERE relnamespace='public'::regnamespace)
                AND NOT EXISTS (SELECT 1 FROM pg_proc WHERE pronamespace='public'::regnamespace)
        """) == "t", "both hosts must start on an empty dedicated database")
        yield db
    finally:
        if proc.returncode is None:
            proc.kill()
        await proc.communicate()


@asynccontextmanager
async def host(binary, root, machine):
    proc = await asyncio.create_subprocess_exec(
        binary, "--session-store", f"env:{URL_ENV}", "acp", "--cwd", root,
        cwd=root, env={**environment(root), URL_ENV: os.environ[URL_ENV], "PERI_MACHINE_ID": machine},
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL, limit=8 * 1024 * 1024)
    try:
        acp = ACP(proc)
        init, = await acp.rpc("initialize", {
            "protocolVersion": 2, "info": {"name": "durable-remote", "version": "1"},
            "capabilities": {"_meta": {"peri.extensions": True}},
        })
        check(init["result"]["protocolVersion"] == 2
              and init["result"]["capabilities"]["_meta"]["peri.extensions"] is True,
              "ACP extensions unavailable")
        yield acp
    finally:
        if proc.returncode is None:
            proc.kill()
        await proc.communicate()
        check(proc.returncode == -signal.SIGKILL, "ACP process unexpectedly exited")


def resume_params(sid, root):
    return {"sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}}


async def observe(acp, root, sid, marker):
    # ACP.rpc normally discards notifications. Here the actual replay matters.
    acp.seq += 1
    request = dict(jsonrpc="2.0", id=acp.seq, method="session/resume", params=resume_params(sid, root))
    acp.proc.stdin.write(json.dumps(request).encode() + b"\n")
    await acp.proc.stdin.drain()
    replayed = complete = False
    while True:
        msg = json.loads(await acp.proc.stdout.readline())
        if "id" in msg:
            check(msg["id"] == acp.seq and "result" in msg, "resume failed")
            break
        params = msg.get("params", {})
        if msg.get("method") == "session/update" and params.get("sessionId") == sid:
            update = params["update"]
            if update["sessionUpdate"] == "user_message_chunk" and marker in json.dumps(update):
                replayed = True
            if update["sessionUpdate"] == "replay_complete":
                complete = replayed
    check(complete, "no original user marker before replay_complete")
    view = msg["result"]["_meta"]["peri.recovery"]
    error = view["error"]
    check(view["status"] == "failed" and view["executionBlocked"] is True
          and view["rootThreadId"] == view["enteredThreadId"] == error["threadId"] == sid
          and view["recovered"] == view["reused"] == [] and error["executionBlocked"] is True
          and error["kind"] == "unavailable" and "WorkspaceUnavailable" in error["detail"],
          "expected view-only WorkspaceUnavailable")
    await asyncio.sleep(QUIET)
    check(acp.proc.returncode is None, "observer exited during quiet window")


async def exercise(binary, root, model, settings, role):
    run = UUID(hex=root.name[-32:])
    owner, observer = (str(uuid5(run, side)) for side in ("owner", "observer"))
    marker = f"Recovery marker {uuid5(run, 'input')}"
    print(f"{role} owner={owner} observer={observer} quiet={QUIET}s", flush=True)
    async with monitor(root, settings, role) as db:
        async def snapshot(entries=1):
            return await db.snapshot(root, owner, marker, entries)

        if role == "observer":
            await db.signal("ready")
            original = None
            for phase in ("live", "killed"):
                await db.wait(phase)
                before = await snapshot()
                if original is not None:
                    check(before == original, "session changed after owner crash")
                original = before
                async with host(binary, root, observer) as acp:
                    await observe(acp, root, before[0], marker)
                check(not model.calls and not model.titles and not model.errors,
                      "unexpected observer HTTP activity")
                check(before == await snapshot(), "view-only load changed saved messages")
                print(f"{phase} sid={before[0]} replay=true executionBlocked=true "
                      "WorkspaceUnavailable main=0 titles=0", flush=True)
                await db.signal(phase)
            await db.wait("control")
            check((await snapshot(2))[0] == original[0], "different session in control")
            await db.signal("seen")
            await db.wait("done")
            return

        await db.wait("ready")
        for index, phase in enumerate(("initial", "live", "control")):
            async with host(binary, root, owner) as acp:
                if index == 0:
                    new, = await acp.rpc("session/new", {"cwd": str(root)})
                    sid = new["result"]["sessionId"]
                    accepted, = await acp.rpc("session/prompt", {
                        "sessionId": sid, "prompt": [{"type": "text", "text": marker}]})
                    check(accepted["result"]["messageId"], "input not accepted")
                else:
                    await acp.resume(resume_params(sid, root), 1, 1)
                await model.wait(lambda: len(model.calls) > index, phase)
                target, text = model.calls[index]
                check(target == sid and text.count(marker) == 1 and text.count(RECOVERY) == index,
                      "wrong provider session, input or reminder history")
                before = await snapshot(index)
                check(before[0] == sid, "provider and database session mismatch")
                print(f"{phase} sid={sid} main={index + 1} live={model.live} entries={index}", flush=True)
                if index:
                    await db.signal(phase)
                    await db.wait("live" if index == 1 else "seen")
                    check(before == await snapshot(index), "history changed while request held")
                check(len(model.calls) == index + 1 and model.live_calls == {index}
                      and not model.errors and acp.proc.returncode is None, "owner lost live request")
            await model.wait(lambda: not model.live, "SIGKILL disconnect")
            check(before == await snapshot(index), "saved history changed on SIGKILL")
            if index == 1:
                await db.signal("killed")
                await db.wait("killed")
                check(before == await snapshot(), "history changed after second observer")
        await db.signal("done")
        await db.wait("seen", gone=True)


async def main(binary, role):
    settings = database()
    root = Path("/tmp") / settings["PGDATABASE"]
    check(root.resolve() == root, "need canonical /tmp on both machines")
    root.mkdir(mode=0o700)  # Refuse any existing path, even if empty.
    try:
        print(f"binary sha256={sha256(binary.read_bytes()).hexdigest()}", flush=True)
        n = await scenario(binary, root, exercise, settings, role)
        check(n == (3 if role == "owner" else 0), "unexpected final request count")
        print(f"{role} complete main={n}", flush=True)
    finally:
        shutil.rmtree(root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("role", choices=("owner", "observer"))
    args = parser.parse_args()
    try:
        asyncio.run(asyncio.wait_for(main(args.binary.resolve(strict=True), args.role), 240))
    except ProbeError as exc:
        raise SystemExit(str(exc)) from None
    except Exception as exc:
        # Never relay subprocess errors, URL parser diagnostics or protocol payloads.
        raise SystemExit(f"probe failed ({type(exc).__name__}); inspect the last phase") from None
