"""H07 forward replay. Python 3.10+, SQLite 3.37+, Lean via Lake.

Run python3 -B scripts/long_context.py after building H07.Durable.Context.
Read the checked-out SQL and evaluate the checked-out Lean source. Only the
candidate IDs and positions are compared, not Rust decoding or ACP output.
All database operations use a fresh private in-memory SQLite connection.
"""

from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
import subprocess

from mq_recovery import (
    APPEND, CANONICAL, EARLY, ERASE, HISTORY, INDEXES, TABLES, VERSION,
    expect, literal, payload, run, unique,
)

ROOT = Path(__file__).resolve().parents[1]
# Pin the four raw Rust literals at 48877a8. Require review if any change.
DIGESTS = {
    "TAIL": "83eff5a724ee281bacfbd1402696a6371a71c357527aa9e2985a3470931c81a4",
    "HEAD": "fb1a34ddfb47e25a552ce2d7f60273e7ec808e4af347146be6dbe0f8dbf5b352",
    "ANCHOR": "d0cf9775e72e29855af590e9964b115cdc522828cf3f23e6123b212a7467fe89",
    "NEXT": "af65df036010b43b70e70dfbaec50d00961c5d09322341ccb52309a000a17b74",
}


def statements():
    replay = (ROOT.parents[1] / "peri-acp/src/dispatch/session_replay.rs").read_text(encoding="utf-8")
    for name, value in (("ROWS", "50"), ("BYTE_BUDGET", "512 * 1024")):
        pattern = rf"pub const REPLAY_SEGMENT_{name}: usize = ([^;]+);"
        expect(unique(pattern, replay), value, f"review replay constant {name}")
    queries = {}
    for name, digest in DIGESTS.items():
        key = f"HISTORY_SEGMENT_{name}_SQL"
        queries[name] = literal(HISTORY, key)
        expect(sha256(queries[name].encode()).hexdigest(), digest, f"review changed {key}")
    return queries


# Records in p have ID equal to their initial position. Intervening rows
# belong to q. Four new p rows are appended after freezing the upper bound.
PROBE = """
open H07.LongContext
def initial := (List.range 101).map (fun i => record (2 * (i + 1)))
def updated := initial ++ (List.range 4).map (fun i => record (203 + i))
def ids (xs : List Row) := xs.map fun x => [x.payload.id, x.pos]
#eval IO.println (toString (ids (initial.take 51)))
#eval IO.println (toString (initial.map fun a => ids ((query a.pos 202 updated).take 51)))
#eval IO.println (toString ((segments 49 524288 101 initial).map List.length))
#eval IO.println (toString (ids (query 2 3
    [callPair, resultA, { resultB with payload := ⟨4, .message, "replacement"⟩ }])))
"""


def evaluate():
    model = (ROOT / "H07/LongContext.lean").read_text(encoding="utf-8")
    proc = subprocess.run(
        ["lake", "env", "lean", "-DwarningAsError=true", "--stdin"], cwd=ROOT,
        input=model + "\n" + PROBE, capture_output=True, text=True, timeout=120,
    )
    if proc.returncode:
        raise RuntimeError(f"Lean query evaluation failed\n{proc.stdout}\n{proc.stderr}")
    lines = proc.stdout.splitlines()
    expect(len(lines), 4, "Lean result count")
    return [json.loads(line) for line in lines]


def initialize(db):
    db.execute("PRAGMA foreign_keys=ON")
    for ddl in TABLES + INDEXES:
        db.execute(ddl)
    run(db, literal(CANONICAL, "INSERT_CURRENT_MACHINE_SQL"), "machine")
    db.execute("INSERT INTO workspaces(id,machine_id,path,path_source) "
               "VALUES ('w','machine','/tmp','unverified')")
    for thread in ("p", "q"):
        db.execute("INSERT INTO threads(id,created_at,updated_at,workspace_id) "
                   "VALUES (?,?,?,'w')", (thread, EARLY, EARLY))


def check(db, sql, head, suffixes, pages, replacement):
    def put(thread, key):
        item = run(db, APPEND, str(key), thread, "user", payload(str(key)))
        expect(item.rowcount, 1, f"insert {key}")
        return item.lastrowid

    def read(name, *args):
        return db.execute(sql[name], ("p", *args)).fetchall()

    def candidates(name, *args):
        return [[int(key), pos] for key, pos in read(name, *args)]

    expect(read("TAIL"), [(None,)], "empty thread")
    anchors = []
    for i in range(1, 102):
        put("q", 2 * i - 1)
        anchors.append(put("p", 2 * i))
    expect(anchors, list(range(2, 203, 2)), "interleaved rowids")
    expect(read("TAIL"), [(202,)], "initial tail")
    expect(candidates("HEAD", 51), head, "first candidates")
    for key in range(203, 207):
        expect(put("p", key), key, "append beyond tail")
    for anchor, expected in zip(anchors, suffixes, strict=True):
        expect(read("ANCHOR", anchor), [(anchor,)], f"anchor {anchor}")
        expect(candidates("NEXT", anchor, 202, 51), expected, f"after {anchor}")
    expect(pages, [50, 50, 1], "Lean unit-byte page sizes")
    print(f"HEAD and {len(anchors)} ANCHOR/NEXT cases matched Lean. Model pages {pages}.")

    db.execute("DELETE FROM messages")
    for key in (1, 2, 3):
        expect(put("p", key), key, "initial rowid")
    expect(read("TAIL"), [(3,)], "tail before rewind")
    expect(candidates("HEAD", 3), [[1, 1], [2, 2], [3, 3]], "before rewind")
    expect(run(db, ERASE, "3", "p").rowcount, 1, "remove tail")
    expect(put("p", 4), 3, "reuse tail position")
    expect(read("ANCHOR", 2), [(2,)], "anchor survives")
    expect(replacement, [[4, 3]], "Lean replacement")
    expect(candidates("NEXT", 2, 3, 3), replacement, "after rewind")
    expect(run(db, ERASE, "2", "p").rowcount, 1, "remove anchor")
    expect(read("ANCHOR", 2), [(None,)], "missing anchor")
    print("Reused position 3 returned ID 4. Deleted anchor returned NULL.")


if __name__ == "__main__":
    queries = statements()
    reference = evaluate()
    print(f"SQLite {sqlite3.sqlite_version}, canonical schema v{VERSION}, :memory:")
    with closing(sqlite3.connect(":memory:")) as connection:
        initialize(connection)
        check(connection, queries, *reference)
