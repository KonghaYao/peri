"""H07.2  SQLite file recovery at seven fixed handoff boundaries.

Run with python3 scripts/mq_recovery.py on POSIX, Python 3.10+ and SQLite
3.37+ (STRICT tables). Uses private temporary files and a newly spawned
writer per case. Only that writer is killed, never a process named by input.

These are SQL-level observations with two synthetic messages. We exercise
process death between statements, including after COMMIT returns. They do
not cover power loss, interruption inside COMMIT, Rust adapters, event
delivery, a full Compact run or remote persistence.
"""

from contextlib import closing, contextmanager
from hashlib import sha256
import json
import multiprocessing
import os
from pathlib import Path
import re
import signal
import sqlite3
import sys
from tempfile import TemporaryDirectory

SESSIONS = Path(__file__).resolve().parents[3] / "peri-resources/src/sessions"


def expect(actual, expected, label):
    # Keep the operation and its check in optimized Python runs too.
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected!r}, got {actual!r}")


def read(path):
    return (SESSIONS / path).read_text(encoding="utf-8")


def unique(pattern, text):
    matches = re.findall(pattern, text, re.DOTALL)
    expect(len(matches), 1, f"source matches for {pattern!r}")
    return matches[0]


def literal(source, name):
    return unique(rf'const {name}: &str =\s*"([^"]+)";', source)


def statement(source, start):
    return unique(r'"(' + re.escape(start) + r'[^"]*)"', source)


# Read the SQLite arm of canonical.rs, the DDL used by create_current_schema.
# This handles only the current literal and concat! table definitions.
CANONICAL = read("canonical.rs")


def table_sql(name):
    rhs = unique(rf"const {name}: &str =\s*([^;]+);", CANONICAL)
    if rhs.startswith('"'):
        return literal(CANONICAL, name)
    macro, inputs = unique(r"(\w+)!\((.*)\)", rhs)
    params, body = unique(
        r"macro_rules! " + macro + r" \{\s*\(([^)]+)\) => \{\s*concat!\((.*?)\n\s*\)\s*\};",
        CANONICAL,
    )
    args = dict(zip(re.findall(r"\$\w+", params), re.findall(r'"([^"]*)"', inputs), strict=True))
    tokens = re.findall(r'\$\w+|"[^"]*"', body)
    expect(re.sub(r'\$\w+|"[^"]*"|[\s,]', "", body), "", f"unparsed tokens in {macro}")
    return "".join(args[t] if t.startswith("$") else t[1:-1] for t in tokens)


TABLES = [table_sql(name) for name in re.findall(
    r": (CREATE_\w+_TABLE_SQL)", unique(r"\nsession_tables! \{([^}]+)\}", CANONICAL)
)]
INDEXES = [f"CREATE INDEX IF NOT EXISTS {name} ON {expr}" for name, expr in re.findall(
    r'(idx_\w+): "([^"]+)"', unique(r"\nsession_indexes! \{([^}]+)\}", CANONICAL)
)]
VERSION = int(unique(r"const CURRENT_SCHEMA_VERSION: i64 = (\d+);", CANONICAL))
expect((VERSION, len(TABLES), len(INDEXES)), (15, 9, 7), "review SQLite schema changes")

MQ = read("mq_rows.rs")
LOCAL = read("sqlite_store/session_data/mq.rs")
HISTORY = read("sqlite_store/session_data/history.rs")
ENQUEUE = literal(MQ, "INSERT_THREAD_MQ_SQL")
QUEUE = literal(MQ, "SELECT_THREAD_MQ_SQL")
ROW = literal(MQ, "SELECT_THREAD_MQ_BY_ID_SQL")
FACT = literal(MQ, "SELECT_MESSAGE_ROW_SQL")
APPEND = literal(MQ, "INSERT_MESSAGE_SQL")
REMOVE = literal(MQ, "DELETE_THREAD_MQ_ROW_SQL")
ACTIVE = literal(HISTORY, "ACTIVE_ENTRY_POSITIONS_SQL")
ERASE = statement(HISTORY, "DELETE FROM messages WHERE message_id = ?1 AND thread_id = ?2")
FLAGS = unique(r'"(UPDATE messages\s+SET truncated = \?1, excluded = \?2,[^"]*)"',
               read("sqlite_store/compaction.rs"))
REFRESH = unique(r'"(UPDATE threads SET updated_at = \?1,\s+message_count = [^"]*)"',
                 read("sqlite_store/session_data_helpers.rs"))
PROMOTE = statement(LOCAL.partition("async fn maintain_work_intent_on_accept")[2],
                    "UPDATE threads SET work_state = 'working'")
BEGIN = unique(r'\.begin_with\("(BEGIN IMMEDIATE)"\)',
               LOCAL.partition("async fn receive_mq(")[2].partition("async fn receive_item(")[0])

THREAD = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
A, B = (f"00000000-0000-4000-8000-00000000000{i}" for i in (1, 2))
EARLY, LATE = (f"2026-01-01T00:00:00.00000{i}Z" for i in (1, 2))
POLICY = '{"requirement":"required","activation":{"kind":"ensure_processing"},"model_visible":true}'
PENDING = ([(A, EARLY), (B, EARLY)], [], [])
DELIVERED = ([], [A, B], [A, B])
STAGES = ("begin", "insert1", "delete1", "insert2", "delete2", "refresh", "committed")


def payload(key):
    message = {"role": "user", "id": key, "content": "test-" + key[-1]}
    return json.dumps({"version": 1, "type": "message", "message": message}, separators=(",", ":"))


def run(db, sql, *args):
    # Shared SQL uses named $1 parameters. SQLite-only SQL uses numbered ?1.
    params = {str(i): v for i, v in enumerate(args, 1)} if "$1" in sql else args
    return db.execute(sql, params)


@contextmanager
def connect(path):
    # Match sqlite_store/connection.rs. Closing also rolls back on test failure.
    with closing(sqlite3.connect(path, isolation_level=None, timeout=5)) as db:
        expect(db.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",), "journal")
        db.execute("PRAGMA synchronous=NORMAL")
        db.execute("PRAGMA foreign_keys=ON")
        expect(db.execute("PRAGMA synchronous").fetchone(), (1,), "synchronous")
        expect(db.execute("PRAGMA foreign_keys").fetchone(), (1,), "foreign keys")
        yield db


def initialize(path):
    with connect(path) as db:
        db.execute(BEGIN)
        for ddl in TABLES + INDEXES:
            db.execute(ddl)
        run(db, literal(CANONICAL, "INSERT_CURRENT_MACHINE_SQL"), "machine")
        db.execute(f"PRAGMA user_version = {VERSION}")
        db.execute("INSERT INTO workspaces(id,machine_id,path,path_source) "
                   "VALUES ('w','machine','/tmp','unverified')")
        run(db, "INSERT INTO threads(id,created_at,updated_at,workspace_id) VALUES (?,?,?,'w')",
            THREAD, EARLY, EARLY)
        db.execute("COMMIT")
        strict = db.execute("SELECT strict FROM pragma_table_list WHERE name='thread_mq'")
        expect(strict.fetchone(), (1,), "STRICT queue")
        # Reverse insertion at one timestamp to exercise the ID tie-breaker.
        enqueue(db, B, EARLY, 1)
        enqueue(db, A, EARLY, 1)


def enqueue(db, key, timestamp, expected):
    db.execute(BEGIN)
    result = run(db, ENQUEUE, THREAD, key, timestamp, "prompt", "user_input", POLICY, payload(key), None)
    expect(result.rowcount, expected, "conditional enqueue")
    if expected == 1:
        run(db, PROMOTE, THREAD)
    db.execute("COMMIT")


def check(path, queue, history, visible):
    with connect(path) as db:
        expect(db.execute("PRAGMA integrity_check").fetchall(), [("ok",)], "integrity")
        expect(db.execute("PRAGMA foreign_key_check").fetchall(), [], "foreign key violations")
        expect(db.execute("PRAGMA user_version").fetchone(), (VERSION,), "schema version")
        rows = run(db, QUEUE, THREAD).fetchall()
        expect([(r[0], r[1]) for r in rows], queue, "pending IDs and timestamps")
        expect([r[5] for r in rows], [payload(key) for key, _ in queue], "pending bodies")
        stored = db.execute("SELECT message_id,content FROM messages ORDER BY rowid").fetchall()
        expect(stored, [(key, payload(key)) for key in history], "stored history")
        expect([r[0] for r in run(db, ACTIVE, THREAD)], visible, "active history")
        expect(db.execute("SELECT message_count FROM threads").fetchone(), (len(history),), "count")


def handoff(db, items, checkpoint=lambda _: None):
    # Only the matching-row, no-existing-history path is exercised here.
    db.execute(BEGIN)
    checkpoint("begin")
    for n, (key, timestamp) in enumerate(items, 1):
        row = run(db, ROW, key).fetchone()
        expect(row and row[:3], (THREAD, key, timestamp), "selected row")
        expect(run(db, FACT, key).fetchone(), None, "history before insert")
        expect(run(db, APPEND, key, THREAD, "user", row[6]).rowcount, 1, "history insert")
        checkpoint(f"insert{n}")
        expect(run(db, REMOVE, THREAD, key, timestamp).rowcount, 1, "queue deletion")
        checkpoint(f"delete{n}")
    expect(run(db, REFRESH, LATE, THREAD).rowcount, 1, "refresh")
    checkpoint("refresh")
    db.execute("COMMIT")
    checkpoint("committed")


def writer(path, stage, pipe):
    def pause_at(label):
        if label == stage:
            pipe.send(label)
            # Parent kills this process while the connection is still open.
            # A disconnected parent or timeout also ends the wait.
            pipe.poll(30)
            raise RuntimeError("writer left the checkpoint without SIGKILL")

    with pipe, connect(path) as db:
        handoff(db, PENDING[0], pause_at)
        raise RuntimeError(f"unreached checkpoint {stage}")


def interrupt(path, stage, expected):
    ctx = multiprocessing.get_context("spawn")
    parent, child = ctx.Pipe()
    with parent, child:
        process = ctx.Process(target=writer, args=(path, stage, child))
        process.start()
        try:
            child.close()
            expect(parent.poll(15), True, f"writer timeout at {stage}")
            expect(parent.recv(), stage, "writer checkpoint")
            check(path, *expected)  # Independent reader while the writer is alive.
        finally:
            if process.is_alive():
                process.kill()
            process.join()
            code = process.exitcode
            process.close()
        expect(code, -signal.SIGKILL, f"writer exit at {stage}")
    check(path, *expected)  # Reopen after the writer has been reaped.


def retry(path, expected):
    with connect(path) as db:
        for key in (A, B):
            enqueue(db, key, LATE, 0)
    check(path, *expected)


def recover(path, stage):
    initialize(path)
    check(path, *PENDING)
    expected = DELIVERED if stage == "committed" else PENDING
    interrupt(path, stage, expected)
    retry(path, expected)
    if stage != "committed":
        with connect(path) as db:
            handoff(db, PENDING[0])
    check(path, *DELIVERED)
    retry(path, DELIVERED)
    print(f"{stage}: SIGKILL, reopened queue={len(expected[0])}, history={len(expected[1])}, "
          "duplicate inserts=0, final history=[A,B]")


def retention(path):
    with connect(path) as db:
        db.execute(BEGIN)
        expect(run(db, FLAGS, 0, 1, None, A, THREAD).rowcount, 1, "exclude A")
        run(db, REFRESH, LATE, THREAD)
        db.execute("COMMIT")
    check(path, [], [A, B], [B])
    with connect(path) as db:
        expect(run(db, FACT, A).fetchone(), (THREAD, payload(A)), "excluded ID")
        enqueue(db, A, LATE, 0)
    check(path, [], [A, B], [B])
    print("excluded A: active=[B], history=[A,B], duplicate inserts=0")

    with connect(path) as db:
        db.execute(BEGIN)
        expect(run(db, ERASE, A, THREAD).rowcount, 1, "erase A")
        run(db, REFRESH, LATE, THREAD)
        db.execute("COMMIT")
    check(path, [], [B], [B])
    with connect(path) as db:
        expect(run(db, FACT, A).fetchone(), None, "erased ID")
        enqueue(db, A, LATE, 1)
    check(path, [(A, LATE)], [B], [B])
    with connect(path) as db:
        db.execute(BEGIN)
        expect(run(db, REMOVE, THREAD, A, EARLY).rowcount, 0, "stale delete")
        db.execute("COMMIT")
    check(path, [(A, LATE)], [B], [B])
    with connect(path) as db:
        handoff(db, [(A, LATE)])
    retry(path, ([], [B, A], [B, A]))
    print("erased A: reinserted=1, stale deletes=0, second A handoff, history=[B,A]")


def main():
    if os.name != "posix" or not hasattr(signal, "SIGKILL"):
        raise SystemExit("This experiment requires POSIX SIGKILL.")
    if sqlite3.sqlite_version_info < (3, 37):
        raise SystemExit("This experiment requires SQLite 3.37+.")
    digest = sha256("\n".join(TABLES + INDEXES).encode()).hexdigest()
    print(f"Python {sys.version.split()[0]}, SQLite {sqlite3.sqlite_version}, WAL NORMAL foreign_keys=ON")
    print(f"v{VERSION}, {len(TABLES)} tables, {len(INDEXES)} indexes, DDL sha256={digest}")
    for stage in STAGES:
        with TemporaryDirectory(prefix="peri-mq-recovery-") as directory:
            path = Path(directory) / "messages.sqlite3"
            recover(path, stage)
            if stage == "committed":
                retention(path)
    print(f"Passed {len(STAGES)} process crash checkpoints and the exclusion/deletion checks.")


if __name__ == "__main__":
    main()
