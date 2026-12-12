"""Build transactional DDL and batched inserts for a dedicated empty target."""

from __future__ import annotations

from typing import Any, Sequence

from .schema import BOOL, CONTRACT, ENGINE, INT, SCHEMA_VERSION, TABLES, TEXT
from .snapshot import Snapshot

# The gateway's own DDL, mirrored (whitespace-normalized) from
# `src/store/postgres/schema.rs`. `test-import-loom-state.py` compares the two so this tool
# cannot drift from the build that will open the imported database.
CREATE_META_TABLE_SQL = """CREATE TABLE IF NOT EXISTS swarm_meta (
    singleton  SMALLINT PRIMARY KEY CHECK (singleton = 0),
    version    BIGINT NOT NULL,
    engine     TEXT   NOT NULL,
    contract   TEXT   NOT NULL,
    created_at TEXT   NOT NULL
)"""

CREATE_TABLE_SQL: tuple[str, ...] = (
    """CREATE TABLE IF NOT EXISTS swarm_sessions (
        logical_id       TEXT PRIMARY KEY,
        root_session_id  TEXT NOT NULL UNIQUE,
        actor_key        TEXT NOT NULL,
        cwd              TEXT NOT NULL,
        state            TEXT NOT NULL,
        model            TEXT,
        instructions     TEXT,
        mcp_json         TEXT,
        environment_json TEXT NOT NULL,
        metadata_json    TEXT,
        prompt_cache_options_json TEXT,
        created_at       TEXT NOT NULL,
        last_activity_at TEXT NOT NULL,
        last_item_seq    BIGINT NOT NULL DEFAULT 0
    )""",
    """CREATE TABLE IF NOT EXISTS swarm_items (
        logical_id   TEXT NOT NULL,
        seq          BIGINT NOT NULL,
        item_id      TEXT NOT NULL,
        kind         TEXT NOT NULL,
        source       TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        truncated    BOOLEAN NOT NULL DEFAULT FALSE,
        PRIMARY KEY (logical_id, seq)
    )""",
    """CREATE TABLE IF NOT EXISTS swarm_inputs (
        logical_id   TEXT NOT NULL,
        input_id     TEXT NOT NULL,
        fingerprint  TEXT NOT NULL,
        state        TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        PRIMARY KEY (logical_id, input_id)
    )""",
    """CREATE TABLE IF NOT EXISTS swarm_bindings (
        logical_env_id   TEXT PRIMARY KEY,
        logical_id       TEXT NOT NULL,
        sandbox_id       TEXT NOT NULL,
        workspace_path   TEXT NOT NULL,
        sandbox_root     TEXT NOT NULL,
        settings_profile TEXT,
        token_file       TEXT,
        last_run_id      TEXT,
        last_used_at     TEXT NOT NULL
    )""",
    """CREATE TABLE IF NOT EXISTS swarm_turns (
        logical_id   TEXT NOT NULL,
        turn_id      TEXT NOT NULL,
        status       TEXT NOT NULL,
        created_at   BIGINT NOT NULL,
        started_at   BIGINT,
        completed_at BIGINT,
        error_json   TEXT,
        usage_json   TEXT,
        subagent_id  TEXT,
        PRIMARY KEY (logical_id, turn_id)
    )""",
)

CREATE_INDEX_SQL: tuple[str, ...] = (
    "CREATE INDEX IF NOT EXISTS swarm_items_by_id ON swarm_items (logical_id, item_id)",
    "CREATE INDEX IF NOT EXISTS swarm_turns_by_created "
    "ON swarm_turns (logical_id, created_at, turn_id)",
)

# A relation-free schema only: the same rule the gateway applies before it pins
# its identity row.
EMPTY_SCHEMA_GUARD_SQL = """DO $$
DECLARE n integer;
BEGIN
  SELECT count(*) INTO n
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace ns ON ns.oid = c.relnamespace
   WHERE ns.nspname = current_schema()
     AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f');
  IF n <> 0 THEN
    RAISE EXCEPTION 'refusing to import: schema % already has % relation(s); import into a dedicated empty database', current_schema(), n;
  END IF;
END $$"""

EMPTY_TABLES_GUARD_SQL = f"""DO $$
DECLARE n bigint;
BEGIN
  IF (SELECT count(*) FROM swarm_meta) <> 1 THEN
    RAISE EXCEPTION 'swarm_meta must carry exactly one identity row';
  END IF;
  IF NOT EXISTS (
    SELECT 1 FROM swarm_meta
     WHERE version = {SCHEMA_VERSION} AND engine = '{ENGINE}' AND contract = '{CONTRACT}'
  ) THEN
    RAISE EXCEPTION 'swarm_meta is not the expected identity ({SCHEMA_VERSION}, {ENGINE}, {CONTRACT})';
  END IF;
  SELECT count(*) INTO n FROM swarm_sessions;
  IF n <> 0 THEN
    RAISE EXCEPTION 'swarm_sessions is not empty (% row(s)); import needs an empty state database', n;
  END IF;
  SELECT count(*) INTO n FROM swarm_items;
  IF n <> 0 THEN
    RAISE EXCEPTION 'swarm_items is not empty (% row(s)); import needs an empty state database', n;
  END IF;
  SELECT count(*) INTO n FROM swarm_inputs;
  IF n <> 0 THEN
    RAISE EXCEPTION 'swarm_inputs is not empty (% row(s)); import needs an empty state database', n;
  END IF;
  SELECT count(*) INTO n FROM swarm_bindings;
  IF n <> 0 THEN
    RAISE EXCEPTION 'swarm_bindings is not empty (% row(s)); import needs an empty state database', n;
  END IF;
  SELECT count(*) INTO n FROM swarm_turns;
  IF n <> 0 THEN
    RAISE EXCEPTION 'swarm_turns is not empty (% row(s)); import needs an empty state database', n;
  END IF;
END $$"""

CHUNK_ROWS = 200


def sql_literal(kind: str, value: Any) -> str:
    if value is None:
        return "NULL"
    if kind == BOOL:
        return "TRUE" if value else "FALSE"
    if kind == INT:
        return str(value)
    return "'" + str(value).replace("'", "''") + "'"


def insert_statements(
    table: str, columns: Sequence[tuple[str, str]], rows: Sequence[dict[str, Any]]
) -> list[str]:
    if not rows:
        return [f"-- {table}: no rows"]
    column_list = ", ".join(name for name, _ in columns)
    statements: list[str] = []
    for offset in range(0, len(rows), CHUNK_ROWS):
        chunk = rows[offset : offset + CHUNK_ROWS]
        values = ",\n    ".join(
            "("
            + ", ".join(sql_literal(kind, row[name]) for name, kind in columns)
            + ")"
            for row in chunk
        )
        statements.append(
            f"INSERT INTO {table} ({column_list}) VALUES\n    {values};"
        )
    return statements


def schema_sql(snapshot: Snapshot, created_at: str) -> str:
    parts = [
        "-- Generated by peri-swarm/scripts/import_loom_state.py",
        f"-- Source snapshot: {snapshot.source_description()}",
        "-- Target: PostgreSQL 16+, dedicated empty database, UTF8 encoding",
        "",
        "SET standard_conforming_strings = on;",
        "SET client_encoding = 'UTF8';",
        "",
        "BEGIN;",
        "",
        EMPTY_SCHEMA_GUARD_SQL + ";",
        "",
        CREATE_META_TABLE_SQL + ";",
        *[statement + ";" for statement in CREATE_TABLE_SQL],
        *[statement + ";" for statement in CREATE_INDEX_SQL],
        "",
        "INSERT INTO swarm_meta (singleton, version, engine, contract, created_at) VALUES",
        f"  (0, {SCHEMA_VERSION}, {sql_literal(TEXT, ENGINE)}, "
        f"{sql_literal(TEXT, CONTRACT)}, {sql_literal(TEXT, created_at)});",
        "",
        "COMMIT;",
    ]
    return "\n".join(parts) + "\n"


def data_sql(snapshot: Snapshot) -> str:
    parts = [
        "-- Generated by peri-swarm/scripts/import_loom_state.py",
        f"-- Source snapshot: {snapshot.source_description()}",
        "-- Rows are emitted in primary-key order; the guard refuses a non-empty target.",
        "",
        "SET standard_conforming_strings = on;",
        "SET client_encoding = 'UTF8';",
        "",
        "BEGIN;",
        "",
        EMPTY_TABLES_GUARD_SQL + ";",
        "",
    ]
    for table, columns, _ in TABLES:
        parts.append(f"-- {table}")
        parts.extend(insert_statements(table, columns, snapshot.table(table)))
        parts.append("")
    parts.append("COMMIT;")
    return "\n".join(parts) + "\n"
