#!/usr/bin/env python3
"""Offline peri session export check. Requires Linux, Python 3.11+ and a built CLI.

python3 scripts/verification/session_export.py target/release/peri
python3 scripts/verification/session_export.py target/release/peri --case full --runs 3

Only temporary synthetic SQLite databases are used. Full needs ~2.3 GiB free.
Each CLI invocation is a fresh process. OS caches are not flushed. Wall time
includes startup and publication. First write is the first observed nonempty
temporary file, sampled at 1 ms. The baseline reads the same ordered payloads
via sqlite3_blob_read and writes their bytes without JSON encoding or metadata.
The 1.5x time and 8 MiB RSS targets are reported separately from correctness.
"""

import argparse
from collections import Counter
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import signal
import sqlite3
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic
import uuid


MIB = 1 << 20
STAMP = "2026-01-01T00:00:00Z"
SECRET = "must-not-export-config-frozen-or-inbox"
# Read-only projection of v15 in peri-resources/src/sessions/canonical.rs.
# Keep both message indexes, no persistent parent index, and big columns on
# threads so a regression to SELECT * in the recursive term is measurable.
SCHEMA = """
PRAGMA user_version = 15;
CREATE TABLE machines(id TEXT PRIMARY KEY, name TEXT NOT NULL, identity_kind TEXT NOT NULL);
CREATE TABLE workspaces(
    id TEXT PRIMARY KEY, machine_id TEXT NOT NULL REFERENCES machines(id), path TEXT NOT NULL,
    path_source TEXT NOT NULL, project_id TEXT, discovery TEXT, UNIQUE(machine_id, path));
CREATE TABLE threads (
    id TEXT PRIMARY KEY, title TEXT, cwd TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, message_count INTEGER NOT NULL DEFAULT 0,
    parent_thread_id TEXT, snapshot_at_message_id TEXT, hidden BOOLEAN NOT NULL DEFAULT 0,
    cancel_policy TEXT NOT NULL DEFAULT 'cascade', config TEXT, frozen_context TEXT,
    inherited_context TEXT, agent_status TEXT NOT NULL DEFAULT 'active',
    workspace_id TEXT NOT NULL REFERENCES workspaces(id), archived BOOLEAN NOT NULL DEFAULT 0,
    context_usage_tokens INTEGER, work_state TEXT NOT NULL DEFAULT 'idle');
CREATE TABLE messages (
    message_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    role TEXT NOT NULL, content TEXT NOT NULL,
    truncated BOOLEAN NOT NULL DEFAULT 0, excluded BOOLEAN NOT NULL DEFAULT 0, projection TEXT);
CREATE TABLE thread_mq (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    id TEXT NOT NULL UNIQUE, enqueued_at TEXT NOT NULL, kind TEXT NOT NULL,
    source TEXT NOT NULL, policy_json TEXT NOT NULL, payload_json TEXT NOT NULL,
    original_draft TEXT, PRIMARY KEY(thread_id, id)) STRICT;
CREATE TABLE mcp_oauth_credentials (
    principal_id TEXT NOT NULL, workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    server_key TEXT NOT NULL, credentials_blob TEXT NOT NULL, updated_at TEXT NOT NULL,
    PRIMARY KEY(principal_id, workspace_id, server_key));
CREATE INDEX idx_messages_thread_id ON messages(thread_id);
CREATE INDEX idx_messages_active ON messages(thread_id, excluded);
CREATE INDEX idx_threads_updated ON threads(updated_at DESC, id DESC)
    WHERE hidden = 0 AND message_count > 0;
CREATE INDEX idx_threads_workspace_archived ON threads(workspace_id, archived, updated_at DESC, id DESC)
    WHERE parent_thread_id IS NULL AND message_count > 0;
CREATE INDEX idx_thread_mq_order ON thread_mq(thread_id, enqueued_at, id);
INSERT INTO machines VALUES('local', 'test', 'known');
INSERT INTO workspaces VALUES('ws', 'local', '/synthetic', 'unverified', NULL, NULL);
INSERT INTO workspaces VALUES('other', 'local', '/elsewhere', 'unverified', NULL, NULL);
"""
THREAD = """INSERT INTO threads(id,parent_thread_id,snapshot_at_message_id,title,hidden,
    created_at,updated_at,workspace_id,message_count,config,frozen_context,inherited_context,
    agent_status,work_state) VALUES(?,?,?,?,?,?,?,'ws',?,?,?,?,?,?)"""
MESSAGE = "INSERT INTO messages VALUES(?,?,?,?,?,?,?)"


def check(ok, detail):
    if not ok:
        raise AssertionError(detail)


def uid(number):
    return str(uuid.UUID(int=number, version=4))


ROOT = uid(1)


def encode(**kwargs):
    return json.dumps(kwargs, ensure_ascii=False, separators=(",", ":"))


def payload(mid, role, size):
    message = dict(role=role, id=mid)
    if role == "tool":
        message.update(tool_call_id="call-1", is_error=False)
    message["content"] = '工具 "ok"\n\\🦀' if size < 8 * MIB else 'tool "ok"\n\\'
    data = encode(version=1, type="message", message=message)
    # Split a multi-byte character across a 64 KiB storage boundary.
    pad = size - len(data.encode())
    if 65536 < size < 8 * MIB:
        first = 65535 - (len(data.encode()) - 3)
        padding = "x" * first + "测" + "x" * (pad - first - 3)
    else:
        padding = "x" * pad
    return data[:-3] + padding + data[-3:]


def inherited(size):
    # Parent has since rewound this message. A fresh read of its history cannot
    # reconstruct the prefix and must never be substituted for the saved value.
    mid = uid(999)
    return encode(version=1, payloads=[payload(mid, "user", size)],
                  flags={mid: {"truncated": True, "excluded": False}})


def messages(node, count, size):
    # Deliberately descending UUIDs make an accidental sort by ID visible.
    for seq in range(count):
        mid = uid((node + 1) * 1_000_000 + count - seq)
        role = "tool" if count == 1 else ("system", "tool", "user", "assistant")[seq % 4]
        excluded = count > 1 and seq < count // 2
        projection = encode(policy_version=1, entries=[]) if seq % 13 == 0 else None
        yield (mid, uid(node + 1), role, payload(mid, role, size),
               seq % 7 == 0, excluded, projection)


def fixture(db, *, count=16, size=16384, children=4, unrelated=1, prefix=8192, empty=True):
    # Initial population is offline. Enable WAL before the real CLI opens the file.
    db.executescript("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;" + SCHEMA)
    ids = {}
    direct = min(max(1, children // 2), 8)
    for node in range(children + 1):
        tid = uid(node + 1)
        parent = None if not node else ROOT if node <= direct else uid(2 + node % direct)
        n = 0 if empty and node == children and node else count
        status = ("active", "done", "cancelled", "error")[node % 4]
        snapshot = inherited(prefix) if parent and n else None
        db.execute(THREAD, (tid, parent, uid(999) if snapshot else None, f"thread {node}",
                            int(bool(node)), STAMP, STAMP, n, encode(marker=SECRET),
                            encode(marker=SECRET), snapshot, status,
                            "working" if status == "active" else "idle"))
        db.executemany(MESSAGE, messages(node, n, size))
        ids[tid] = parent
    db.executemany("""INSERT INTO threads(id,title,created_at,updated_at,workspace_id)
                      VALUES(?,?,?,?,'ws')""",
                   ((uid(1000 + i), SECRET, STAMP, STAMP) for i in range(unrelated)))
    db.execute("INSERT INTO thread_mq VALUES(?,?,?,'user','user','{}','{}',?)",
               (ROOT, uid(998), STAMP, SECRET))
    db.execute("INSERT INTO mcp_oauth_credentials VALUES('local','ws','test',?,?)",
               (SECRET, STAMP))
    db.commit()
    check(db.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal", "WAL unavailable")
    db.execute("PRAGMA synchronous=FULL")
    return ids


def verify(path, db, ids, include):
    """Compare every record to an independent SQLite snapshot, allowing any thread order."""
    check(path.stat().st_mode & 0o077 == 0, "file is not private")
    (root,) = (tid for tid, parent in ids.items() if parent not in ids)
    threads, snapshots, counts = set(), set(), Counter()
    stream = current = None
    end = None
    with path.open("rb") as output:
        for i, line in enumerate(output):
            check(line.endswith(b"\n") and SECRET.encode() not in line, f"leak or bad line {i}")
            row = json.loads(line)
            kind = row["type"]
            check(end is None, f"data after end at {i}")
            if i == 0:
                check(kind == "header" and row["version"] == 1 and row["root_id"] == root
                      and row["include_inherited"] is include, "wrong export header")
            elif kind == "thread":
                check(stream is None or stream.fetchone() is None, "thread missing messages")
                current = tid = row["id"]
                check(tid not in threads and row["parent_thread_id"] == ids[tid], f"bad thread {tid}")
                meta = db.execute("""SELECT title, agent_status, work_state, hidden,
                    snapshot_at_message_id, message_count FROM threads WHERE id=?""", (tid,)).fetchone()
                check(tuple(row[k] for k in ("title", "agent_status", "work_state", "hidden",
                                              "snapshot_at_message_id", "message_count")) == meta,
                      f"wrong thread metadata {tid}")
                threads.add(tid)
                stream = db.execute("""SELECT message_id, role, content, truncated,
                    excluded, projection FROM messages WHERE thread_id=? ORDER BY rowid""", (tid,))
            elif kind == "inherited":
                tid = row["thread_id"]
                check(include and tid == current and tid not in snapshots and counts[tid] == 0,
                      f"unexpected prefix {tid}")
                saved = db.execute("SELECT inherited_context FROM threads WHERE id=?", (tid,)).fetchone()[0]
                check(row["content"] == saved, f"wrong prefix {tid}")
                snapshots.add(tid)
            elif kind == "message":
                tid = row["thread_id"]
                counts[tid] += 1
                check(tid == current, f"non-contiguous message for {tid}")
                expected = next(stream, None)
                actual = tuple(row[k] for k in ("message_id", "role", "content", "truncated",
                                                 "excluded", "projection"))
                check(row["seq"] == counts[tid] and actual == expected,
                      f"wrong message {tid} seq {counts[tid]}")
            elif kind == "end":
                end = row
            else:
                raise AssertionError(f"unexpected record {kind}")
    check(threads == ids.keys() and snapshots == (threads if include else set()), "tree mismatch")
    check(stream is not None and stream.fetchone() is None, "missing messages")
    check(end and end["threads"] == len(ids) and end["messages"] == sum(counts.values()), "bad totals")
    check(len(end["counts"]) == len(ids) and
          {c["id"]: c["messages"] for c in end["counts"]} == {tid: counts[tid] for tid in ids},
          "bad per-thread totals")
    return sum(counts.values())


def scan(db, ids, path):
    """Measured scan plus buffered writes. No tree lookup, JSON encoding, or CLI overhead."""
    start = monotonic()
    with path.open("wb", buffering=MIB) as out:
        for tid in ids:
            for (rowid,) in db.execute("SELECT rowid FROM messages WHERE thread_id=? ORDER BY rowid", (tid,)):
                with db.blobopen("messages", "content", rowid, readonly=True) as blob:
                    while chunk := blob.read(65536):
                        out.write(chunk)
        out.flush()
        os.fsync(out.fileno())
    elapsed = monotonic() - start
    size = path.stat().st_size
    path.unlink()
    return elapsed, size


# A fresh, minimal launcher prevents the Python fixture/validator's RSS from
# inflating wait4().ru_maxrss across exec. Report its own RSS floor as well.
LAUNCHER = """
import os, resource, sys, time
if sys.argv[1] == "limit":
    resource.setrlimit(resource.RLIMIT_FSIZE, (8192, 8192))
out = os.open("log", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
before = int(open('/proc/self/status').read().split('VmRSS:')[1].split()[0])
start = time.monotonic()
pid = os.posix_spawn(sys.argv[2], sys.argv[2:], os.environ,
                     file_actions=[(os.POSIX_SPAWN_DUP2, out, fd) for fd in (1, 2)])
print(pid, start, flush=True)
_, status, usage = os.wait4(pid, 0)
print(os.waitstatus_to_exitcode(status), time.monotonic() - start, usage.ru_maxrss, before)
"""


def run(binary, base, root=ROOT, include=False, *, fail=None, during=None, default=False):
    out = base / "output" / "export.jsonl"
    cmd = [str(binary), "--db-path", str(base / "threads.db"), "session", "export", root,
           "-o", str(out)]
    if default:
        cmd = cmd[:-2]
    if include:
        cmd.append("--include-inherited")
    env = {k: os.environ[k] for k in ("PATH", "LD_LIBRARY_PATH") if k in os.environ}
    env["HOME"] = str(base)
    first = None
    with subprocess.Popen([sys.executable, "-S", "-c", LAUNCHER, fail or "ok", *cmd],
                          cwd=base, env=env, stdout=subprocess.PIPE, text=True,
                          stdin=subprocess.DEVNULL) as proc:
        pid, start = proc.stdout.readline().split()
        pid, start = int(pid), float(start)
        try:
            while proc.poll() is None:
                if monotonic() - start > 240:
                    raise TimeoutError("CLI exceeded 240 seconds")
                if first is None and out.parent.is_dir() and fail != "exists":
                    try:
                        written = any(p.stat().st_size for p in out.parent.iterdir())
                    except FileNotFoundError:  # Atomic rename between readdir and stat.
                        written = out.exists()
                    if written:
                        first = round((monotonic() - start) * 1000, 2)
                        if fail == "cancel" or during:
                            check(not out.exists(), "missed in-flight export")
                            if during:
                                during()
                                if fail != "late-collision":
                                    check(not out.exists(), "commit did not overlap export")
                            else:
                                os.kill(pid, signal.SIGINT)
                try:
                    proc.wait(timeout=0.001)
                except subprocess.TimeoutExpired:
                    pass
        finally:
            if proc.poll() is None:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        code, elapsed, peak, floor = proc.stdout.readline().split()
    log = (base / "log").read_text(errors="replace")
    check(SECRET not in log, "sensitive metadata in CLI output")
    check(int(code) > 0 if fail else int(code) == 0, f"{fail or 'export'} returned {code}: {log[-1000:]}")
    if during or fail == "cancel":
        check(first is not None, "in-flight test did not run")
    if fail == "cancel":
        check(int(code) == 130, "Ctrl+C must return 130 after cleanup")
    if default:
        private = base / ".peri" / "exports"
        check(private.stat().st_mode & 0o077 == 0, "default directory is not private")
        (out,) = private.iterdir()
        check(out.name.startswith(root) and out.suffix == ".jsonl", "default filename")
        return out
    if out.parent.is_dir():
        expected = [out] if not fail or fail in ("exists", "late-collision") else []
        check(list(out.parent.iterdir()) == expected, "missing file or unclean temporary file")
    if fail:
        return
    return dict(ms=round(1000 * float(elapsed), 2), first_write_ms=first,
                peak_kib=int(peak), launcher_kib=int(floor), bytes=out.stat().st_size)


def emit(case, **record):
    print(encode(case=case, **record), flush=True)


def smoke(binary, base, db):
    ids = fixture(db)
    output = base / "output"
    file = output / "export.jsonl"
    before = db.execute("PRAGMA data_version").fetchone()
    saved = run(binary, base, default=True)
    verify(saved, db, ids, False)
    saved.unlink()
    for root, include in [(ROOT, False), (ROOT, True), (uid(2), True)]:
        scope = ids if root == ROOT else {key: ids[key] for key in (uid(2), uid(5))}
        result = run(binary, base, root, include)
        n = verify(file, db, scope, include)
        emit("smoke", root=root, include=include, threads=len(scope), messages=n, **result)
        file.unlink()
    check(before == db.execute("PRAGMA data_version").fetchone(), "export mutated DB")
    file.write_bytes(b"keep")
    run(binary, base, fail="exists")
    check(file.read_bytes() == b"keep", "clobbered existing output")
    file.unlink()
    output.rmdir()
    output.write_bytes(b"keep")
    run(binary, base, fail="not-directory")
    check(output.read_bytes() == b"keep", "clobbered parent")
    output.unlink()
    output.mkdir()
    output.chmod(0o500)
    try:
        if not os.access(output, os.W_OK):
            run(binary, base, fail="read-only-directory")
            emit("permissions", denied=True)
        else:
            emit("permissions", skipped="can write to 0500 directory")
    finally:
        output.chmod(0o700)
    run(binary, base, root=uid(9999), fail="absent")
    run(binary, base, fail="limit")
    db.execute("UPDATE threads SET parent_thread_id=? WHERE id=?", (uid(5), ROOT))
    db.commit()
    run(binary, base, fail="cycle")
    db.execute("UPDATE threads SET parent_thread_id=NULL WHERE id=?", (ROOT,))
    db.execute("UPDATE threads SET workspace_id='other' WHERE id=?", (uid(2),))
    db.commit()
    run(binary, base, fail="cross-workspace")
    db.execute("UPDATE threads SET workspace_id='ws', message_count=message_count+1 WHERE id=?",
               (uid(2),))
    db.commit()
    run(binary, base, fail="count")
    db.execute("UPDATE threads SET message_count=message_count-1 WHERE id=?", (uid(2),))
    db.execute("UPDATE messages SET content=CAST(x'FF' AS TEXT) WHERE rowid=1")
    db.commit()
    run(binary, base, fail="invalid-utf8")
    emit("errors", verified=["no-overwrite", "not-directory", "absent", "file-limit",
                              "cycle", "cross-workspace", "count", "invalid-utf8", "no-temp-files"])


def race(binary, base, db):
    ids = fixture(db, count=256, size=32768, children=2, empty=False)
    file = base / "output" / "export.jsonl"
    run(binary, base, fail="cancel")

    def collision():
        with file.open("xb") as f:
            f.write(b"keep")

    run(binary, base, fail="late-collision", during=collision)
    check(file.read_bytes() == b"keep", "concurrent creator was overwritten")
    file.unlink()
    # Pin an independent view of the expected state before the writer changes
    # the last child. Delete then append so the largest rowid is actually reused.
    with closing(sqlite3.connect(base / "threads.db")) as snapshot:
        snapshot.execute("BEGIN")
        old = snapshot.execute("SELECT max(rowid) FROM messages").fetchone()
        metrics = {}

        def change():
            start = monotonic()
            with db:
                db.execute("DELETE FROM messages WHERE rowid=?", old)
                mid = uid(992)
                db.execute(MESSAGE, (mid, uid(3), "user", payload(mid, "user", 512), 0, 0, None))
                db.execute("UPDATE messages SET excluded=1 WHERE rowid=?", (old[0] - 1,))
                db.execute("UPDATE threads SET parent_thread_id=? WHERE id=?", (ROOT, uid(1000)))
            metrics["commit_ms"] = round((monotonic() - start) * 1000, 3)
            metrics["wal_bytes"] = (base / "threads.db-wal").stat().st_size
            check(db.execute("SELECT rowid FROM messages WHERE message_id=?", (mid,)).fetchone() == old,
                  "rowid not reused")

        result = run(binary, base, during=change)
        count = verify(file, snapshot, ids, False)
    emit("race", messages=count, cancelled_cleanly=True, late_collision_safe=True, **metrics, **result)


def concurrent_append(binary, base, db, ids, case):
    file = base / "output" / "export.jsonl"
    target = next(reversed(ids))
    mid = uid(993)
    message = (mid, target, "user", payload(mid, "user", 16384), 0, 0, None)
    db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    with closing(sqlite3.connect(base / "threads.db")) as snapshot:
        snapshot.execute("BEGIN")
        previous = snapshot.execute("SELECT max(rowid) FROM messages").fetchone()[0]
        metrics = {}

        def append():
            start = monotonic()
            with db:
                db.execute(MESSAGE, message)
                db.execute("UPDATE threads SET message_count=message_count+1 WHERE id=?", (target,))
            metrics["commit_ms"] = round((monotonic() - start) * 1000, 3)
            metrics["wal_bytes"] = (base / "threads.db-wal").stat().st_size

        result = run(binary, base, during=append)
        check(db.execute("SELECT max(rowid) FROM messages").fetchone()[0] > previous,
              "concurrent append missing")
        count = verify(file, snapshot, ids, False)
        file.unlink()
    emit(case + "-append", messages=count, **metrics, **result)


def benchmark(binary, base, db, case, runs):
    settings = {
        "100": dict(count=6400, children=0),
        "1024": dict(count=65536, children=0),
        "single": dict(count=1, children=0, size=64 * MIB),
        "dense": dict(count=200_000, children=0, size=512),
        "wide": dict(count=4, children=1024, empty=False, prefix=8192, unrelated=0),
        "many": dict(count=64, children=64, empty=False, prefix=MIB, unrelated=100_000),
    }
    ids = fixture(db, **settings[case])
    file = base / "output" / "export.jsonl"
    samples = []
    for i in range(runs):
        # Alternate order and remove each file before writing the other one.
        if i % 2 == 0:
            elapsed, size = scan(db, ids, base / "baseline")
        result = run(binary, base)
        n = verify(file, db, ids, False)
        file.unlink()
        if i % 2:
            elapsed, size = scan(db, ids, base / "baseline")
        sample = dict(run=i + 1, threads=len(ids), messages=n, payload_bytes=size,
                      scan_ms=round(1000 * elapsed, 2), **result)
        samples.append(sample)
        emit(case, **sample)
    peak = max(x["peak_kib"] for x in samples)
    ratio = median(x["ms"] for x in samples) / median(x["scan_ms"] for x in samples)
    emit(case + "-summary", max_peak_kib=peak, export_to_scan=round(ratio, 3),
         speed_target_met=ratio <= 1.5)
    if case in ("wide", "1024"):
        concurrent_append(binary, base, db, ids, case)
    if case == "many":
        result = run(binary, base, include=True)
        n = verify(file, db, ids, True)
        file.unlink()
        emit("many-inherited", messages=n, **result)
        with db:
            db.execute("UPDATE threads SET inherited_context=? WHERE parent_thread_id IS NOT NULL",
                       (inherited(2 * MIB),))
        result = run(binary, base)
        verify(file, db, ids, False)
        # The only size variation allowed here is timestamp fractional precision.
        check(abs(result["bytes"] - samples[0]["bytes"]) <= 10, "default duplicated context")
        emit("many-double-prefix", **result)
    return peak


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--case", choices=["smoke", "race", "100", "1024", "single", "wide", "many",
                                           "dense", "long", "full"], default="smoke")
    parser.add_argument("--runs", type=int, default=1)
    args = parser.parse_args()
    check(sys.platform == "linux" and sys.version_info >= (3, 11), "Linux Python 3.11+ required")
    check(args.runs > 0, "runs must be positive")
    binary = args.binary.resolve(strict=True)
    with binary.open("rb") as f:
        emit("platform", machine=platform.machine(), python=platform.python_version(),
             sqlite=sqlite3.sqlite_version, binary_sha256=hashlib.file_digest(f, "sha256").hexdigest())
    suites = {"full": ["smoke", "race", "single", "dense", "wide", "many", "100", "1024"], "long": ["100", "1024"]}
    peaks = {}
    for case in suites.get(args.case, [args.case]):
        with TemporaryDirectory(prefix="peri-export-") as temp:
            base = Path(temp).resolve()
            (base / "output").mkdir()
            with closing(sqlite3.connect(base / "threads.db")) as db:
                if case == "smoke":
                    smoke(binary, base, db)
                elif case == "race":
                    race(binary, base, db)
                else:
                    peaks[case] = benchmark(binary, base, db, case, args.runs)
    if "100" in peaks and "1024" in peaks:
        growth = peaks["1024"] - peaks["100"]
        emit("rss", growth_kib=growth, rss_target_met=growth <= 8192)


if __name__ == "__main__":
    main()
