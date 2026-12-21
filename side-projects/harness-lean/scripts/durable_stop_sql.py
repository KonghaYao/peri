"""H07.5.4 SQL-only control. Python 3.10+, SQLite WAL, two OS processes.

Run python3 scripts/durable_stop_sql.py [path/to/Peri-at-826]. Without a path
the fixed revision must exist in this repository. Extract the SQLite threads
DDL and both writes from Rust, using only a stub workspaces(id) dependency.
No Rust runtime, MQ, model or remote service runs here. A matched row is not
necessarily a changed value, particularly for done/working.
"""
import argparse
from contextlib import closing
import json
import multiprocessing
from pathlib import Path
import re
import sqlite3
import subprocess
from tempfile import TemporaryDirectory

REV = "9ca8745a7e8d775beed063aba878216aac25eb9d"
ROUNDS = 32
CASES = [("active", "stopped"), ("done", "working"), ("cancelled", "idle"), ("error", "idle")]
STAMP = "2000-01-01T00:00:00Z"
READ = "SELECT agent_status, work_state, updated_at FROM threads WHERE id = ?"


def expect(actual, expected, label):
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected!r}, got {actual!r}")


def unique(source, pattern, label):
    matches = re.findall(pattern, source, re.S | re.M)
    expect(len(matches), 1, label + " match count")
    return matches[0]


def statements(worktree):
    def rust(name):
        path = "peri-resources/src/sessions/" + name
        if worktree is not None:
            return (worktree / path).read_text(encoding="utf-8")
        return subprocess.check_output(
            ["git", "show", f"{REV}:{path}"], cwd=Path(__file__).resolve().parent, text=True
        )

    rows = rust("sqlite_store/session_rows.rs")
    canonical = rust("canonical.rs")
    method = unique(rows, r"async fn write_work_state_on\(.*?^}", "write_work_state_on")
    old = unique(method, r'sqlx::query\("([^"]+)"\)', "legacy SQL")
    new = unique(canonical, r'const BEGIN_AUTOMATIC_WORK_SQL: &str =\s*"([^"]+)";', "guarded SQL")
    parts = unique(canonical, r'macro_rules! threads_table \{.*?concat!\((.*?)\n\s*\)\s*\};', "threads DDL")
    types = unique(canonical, r'const CREATE_THREADS_TABLE_SQL: &str = threads_table!\("([A-Z]+)", "([A-Z]+)"\);', "SQLite types")
    parts = parts.replace("$integer_type", json.dumps(types[0])).replace("$flag_type", json.dumps(types[1]))
    ddl = "".join(json.loads("[" + parts + "]", strict=False))
    return ddl, old, new


def receive(pipe):
    if not pipe.poll(15):
        raise TimeoutError("timed out waiting for the other process")
    return pipe.recv()


def late_writer(path, pipe, old, new):
    with pipe, closing(sqlite3.connect(path, isolation_level=None, timeout=10)) as db:
        expect(db.execute("PRAGMA journal_mode").fetchone(), ("wal",), "writer journal")
        while (request := receive(pipe)) is not None:
            key, guarded = request
            pipe.send(db.execute(READ, (key,)).fetchone())
            expect(receive(pipe), "release", key)
            pipe.send("attempt")
            db.execute("BEGIN IMMEDIATE")
            before = db.execute(READ, (key,)).fetchone()
            result = db.execute(new, (key,)) if guarded else db.execute(old, ("working", key))
            db.execute("COMMIT")
            pipe.send((before, result.rowcount))


def run(db, pipe, old):
    for status, state in CASES:
        totals = []
        for guarded in (False, True):
            hits = 0
            for i in range(ROUNDS):
                key = f"{status}-{guarded}-{i}"
                db.execute(
                    "INSERT INTO threads(id,created_at,updated_at,workspace_id,parent_thread_id,work_state) "
                    "VALUES (?,?,?,'w',?,'working')",
                    (key, STAMP, STAMP, None if status == "active" else "parent"),
                )
                pipe.send((key, guarded))
                expect(receive(pipe), ("active", "working", STAMP), key + " stale read")
                db.execute("BEGIN IMMEDIATE")
                if status == "active":
                    changed = db.execute(old, ("stopped", key))
                else:
                    changed = db.execute("UPDATE threads SET agent_status=?, work_state=? WHERE id=?",
                                         (status, state, key))
                expect(changed.rowcount, 1, key + " setup")
                pipe.send("release")
                expect(receive(pipe), "attempt", key)
                db.execute("COMMIT")
                before, count = receive(pipe)
                expect(before, (status, state, STAMP), key + " committed precondition")
                expect(count, 0 if guarded else 1, key + " row count")
                final = (status, state if guarded else "working", STAMP)
                expect(db.execute(READ, (key,)).fetchone(), final, key + " committed result")
                hits += count
            totals.append(hits)
        print(f"{status}/{state} matched old={totals[0]}/{ROUNDS} guarded={totals[1]}/{ROUNDS}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("worktree", nargs="?", type=Path)
    root = parser.parse_args().worktree
    ddl, old, new = statements(root)
    print(f"source={root or REV} sqlite={sqlite3.sqlite_version} WAL")
    ctx = multiprocessing.get_context("spawn")
    with TemporaryDirectory() as tmp:
        path = Path(tmp) / "threads.db"
        with closing(sqlite3.connect(path, isolation_level=None, timeout=10)) as db:
            expect(db.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",), "journal")
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("CREATE TABLE workspaces(id TEXT PRIMARY KEY)")
            db.execute("INSERT INTO workspaces VALUES ('w')")
            db.execute(ddl)
            db.execute("INSERT INTO threads(id,created_at,updated_at,workspace_id) VALUES ('parent',?,?,'w')",
                       (STAMP, STAMP))
            parent, child = ctx.Pipe()
            worker = ctx.Process(target=late_writer, args=(path, child, old, new))
            worker.start()
            child.close()
            try:
                run(db, parent, old)
                parent.send(None)
                worker.join(10)
                expect(worker.exitcode, 0, "writer exit")
            finally:
                parent.close()
                if worker.is_alive():
                    worker.terminate()
                worker.join()
    print(f"verified {len(CASES) * 2 * ROUNDS} committed rows, updated_at unchanged at {STAMP}")


if __name__ == "__main__":
    main()
