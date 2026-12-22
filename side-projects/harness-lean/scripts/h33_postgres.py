"""Optional H33 replay, run from side-projects/harness-lean with PostgreSQL
initdb/postgres, Lean and rustc on PATH. No daemon, socket, credentials or
existing data. The single-user backend receives only synthetic inputs."""
import os
from pathlib import Path
import re
import subprocess
import tempfile

from h33_queue import rows, stamp_controls
from mq_recovery import (A, B, EARLY, LATE, CANONICAL, THREAD, POLICY, MQ, ROW, ENQUEUE,
                         REMOVE, expect, literal, table_sql, payload, unique)


def execute(label, stmt, *args):
    params = ",".join("NULL::text" if x is None else "'" + x.replace("'", "''") + "'::text"
                      for x in args)
    return f"""DO $$ DECLARE n BIGINT; BEGIN
    EXECUTE $sql$ {stmt} $sql$ USING {params};
    GET DIAGNOSTICS n = ROW_COUNT;
    INSERT INTO audit VALUES ('{label}', n);
    END $$;"""


def replay(tmp):
    binary, coarse, fine = stamp_controls(tmp)
    tables = re.findall(r": (CREATE_\w+_TABLE_SQL)(?: => (PG_CREATE_\w+_TABLE_SQL))?",
                        unique(r"\nsession_tables! \{([^}]+)\}", CANONICAL))
    expect(len(tables), 9, "review DDL")
    ddl = [table_sql(pg or shared) + ";" for shared, pg in tables]
    ins = literal(MQ, "INSERT_MESSAGE_FROM_MQ_SQL")
    refresh = literal(MQ, "REFRESH_THREAD_COUNT_SQL")
    bodies = [None, payload(A), payload(A).replace("test-1", "replacement")]
    observed = []
    env = dict(PATH=os.environ["PATH"], HOME=str(tmp), TMPDIR=str(tmp), LC_ALL="C")
    def run(cmd, data=""):
        result = subprocess.run(cmd, env=env, cwd=tmp, input=data, capture_output=True,
                                text=True, timeout=60)
        if result.returncode or re.search(r"(ERROR|FATAL|PANIC):", result.stderr):
            raise RuntimeError(result.stderr)
        return result.stdout

    print(run(["postgres", "-V"]).strip())
    run(["initdb", "-D", "data", "--no-sync", "--locale=C", "-E", "UTF8",
         "--auth-local=trust", "--auth-host=reject"])
    def sql(*commands):
        run(["postgres", "--single", "-j", "-D", "data", "postgres"],
            "\n\n".join(commands) + "\n\n")

    sql(*ddl, "CREATE TABLE audit (label text primary key, n bigint);",
        "INSERT INTO machines VALUES ('machine','test','known');",
        "INSERT INTO workspaces(id,machine_id,path,path_source) VALUES ('w','machine','/tmp','unverified');")
    def push(label, key, stamp, body):
        return execute(label, ENQUEUE, THREAD, key, stamp, "prompt", "user_input", POLICY, body, None)
    for stamp in EARLY, LATE:
        for body in bodies[1:]:
            def dump(name, query):
                path = str(tmp / name).replace("'", "''")
                return f"COPY ({query}) TO '{path}';"
            sql("TRUNCATE threads CASCADE;", "TRUNCATE audit;",
                f"INSERT INTO threads(id,created_at,updated_at,workspace_id) VALUES ('{THREAD}','{EARLY}','{EARLY}','w');",
                push("other", B, EARLY, payload(B)), push("seed", A, EARLY, payload(A)),
                dump("selected", ROW.replace("$1", f"'{A}'")))
            selected = (tmp / "selected").read_text().strip().split("\t")
            expect(selected[:3], [THREAD, A, EARLY], "selection")
            expect(selected[6], payload(A), "original")
            sql(execute("cancel", REMOVE, THREAD, A, EARLY), push("replace", A, stamp, body),
                "BEGIN;", execute("writes", ins, THREAD, A, EARLY, "user"),
                execute("deletes", REMOVE, THREAD, A, EARLY), execute("refresh", refresh, THREAD, LATE),
                "COMMIT;")
            sql(dump("counts", "SELECT label,n FROM audit UNION ALL SELECT 'total',message_count FROM threads"),
                dump("fact", f"SELECT content FROM messages WHERE message_id = '{A}'"))
            counts = dict(line.split("\t") for line in (tmp / "counts").read_text().splitlines())
            expect(counts, {**dict.fromkeys(("other","seed","cancel","replace"), "1"),
                            **dict.fromkeys(("writes","deletes","refresh","total"), str(int(stamp == EARLY)))},
                   "PostgreSQL affected rows")
            stored = bodies.index((tmp / "fact").read_text().strip() or None)
            [pair] = rows([binary, str(bodies.index(selected[6])), str(stored),
                           counts["writes"], counts["deletes"]])
            observed.append([stored, pair[1]])
            print(stamp, bodies.index(body), counts["writes"], counts["deletes"], observed[-1])
    expect(observed, fine, "PostgreSQL remote stamp probe")
    expect([i for i in range(4) if coarse[i] != observed[i]], [1], "PG mismatch set")
    print("PostgreSQL + remote Rust [stored, returned]", observed)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as d:
        replay(Path(d).resolve())
