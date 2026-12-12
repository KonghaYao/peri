"""Read-only SQLite access, row validation and legacy crash recovery."""

from __future__ import annotations

import hashlib
import json
import sqlite3
import urllib.parse
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Sequence

from .schema import (
    BOOL,
    ENUM_COLUMNS,
    INT,
    JSON_COLUMNS,
    LEGACY_OPTIONAL_COLUMNS,
    NULLABLE_COLUMNS,
    SCHEMA_VERSION,
    TABLES,
    TEXT,
)


class ImportError(Exception):
    """The snapshot cannot be imported without losing or corrupting state."""


@dataclass
class Snapshot:
    path: Path
    sha256: str
    wal_sha256: str | None
    version: int
    rows: dict[str, list[dict[str, Any]]]
    present_columns: dict[str, list[str]]
    repairs: list[str] = field(default_factory=list)

    def source_description(self) -> str:
        wal = f", WAL sha256 {self.wal_sha256}" if self.wal_sha256 else ""
        return f"{self.path} (sha256 {self.sha256}{wal})"

    def table(self, name: str) -> list[dict[str, Any]]:
        return self.rows[name]


# ── snapshot access ─────────────────────────────────────────────────────────


def open_snapshot(path: Path, immutable: bool) -> sqlite3.Connection:
    if not path.is_file():
        raise ImportError(f"snapshot does not exist or is not a file: {path}")
    uri = "file:" + urllib.parse.quote(path.resolve().as_posix()) + "?mode=ro"
    if immutable:
        uri += "&immutable=1"
    try:
        connection = sqlite3.connect(uri, uri=True)
    except sqlite3.Error as error:
        raise ImportError(f"cannot open the snapshot read-only: {error}") from error
    connection.text_factory = bytes
    connection.row_factory = sqlite3.Row
    return connection


def file_stamp(path: Path) -> tuple[int, int, int, int, int] | None:
    """Treat a missing or empty WAL identically; SQLite can create an empty sidecar on open."""
    try:
        stat = path.stat()
    except FileNotFoundError:
        return None
    except OSError as error:
        raise ImportError(f"cannot inspect snapshot file {path}: {error}") from error
    if stat.st_size == 0:
        return None
    return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def decode_name(raw: Any) -> str:
    if isinstance(raw, bytes):
        return raw.decode("utf-8", "strict")
    return str(raw)


def existing_tables(connection: sqlite3.Connection) -> set[str]:
    rows = connection.execute(
        "SELECT name FROM sqlite_master WHERE type = 'table'"
    ).fetchall()
    return {decode_name(row[0]) for row in rows}


def table_columns(connection: sqlite3.Connection, table: str) -> list[str]:
    rows = connection.execute(f"PRAGMA table_info({table})").fetchall()
    return [decode_name(row["name"]) for row in rows]


def read_meta_version(connection: sqlite3.Connection) -> int:
    rows = connection.execute("SELECT version FROM swarm_meta").fetchall()
    if len(rows) != 1:
        raise ImportError(
            f"swarm_meta must carry exactly one row, found {len(rows)}; "
            "this is not a complete legacy state database"
        )
    version = rows[0][0]
    if isinstance(version, bool) or not isinstance(version, int):
        raise ImportError(f"swarm_meta.version must be an integer, found {version!r}")
    if version != SCHEMA_VERSION:
        raise ImportError(
            f"swarm_meta.version is {version}; this tool only imports version "
            f"{SCHEMA_VERSION} snapshots"
        )
    return version


def decode_text(value: Any, table: str, column: str, where: str) -> str | None:
    if value is None:
        return None
    if not isinstance(value, bytes):
        raise ImportError(
            f"{table}.{column} at {where} is not TEXT "
            f"(sqlite type {type(value).__name__})"
        )
    try:
        text = value.decode("utf-8")
    except UnicodeDecodeError as error:
        raise ImportError(
            f"{table}.{column} at {where} is not valid UTF-8 ({error}); "
            "PostgreSQL TEXT cannot store these bytes"
        ) from error
    if "\x00" in text:
        raise ImportError(f"{table}.{column} at {where} contains a NUL byte")
    return text


def decode_int(value: Any, table: str, column: str, where: str) -> int | None:
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int):
        raise ImportError(
            f"{table}.{column} at {where} must be an integer "
            f"(sqlite type {type(value).__name__})"
        )
    return value


def decode_bool(value: Any, table: str, column: str, where: str) -> bool | None:
    number = decode_int(value, table, column, where)
    if number is None:
        return None
    if number not in (0, 1):
        raise ImportError(f"{table}.{column} at {where} must be 0/1, found {number}")
    return bool(number)


DECODERS: dict[str, Callable[[Any, str, str, str], Any]] = {
    TEXT: decode_text,
    INT: decode_int,
    BOOL: decode_bool,
}


def row_label(row: dict[str, Any], keys: Sequence[str]) -> str:
    return "(" + ", ".join(f"{key}={row.get(key)!r}" for key in keys) + ")"


def validate_json(table: str, column: str, value: str | None, where: str) -> None:
    if value is None:
        return
    try:
        json.loads(value)
    except json.JSONDecodeError as error:
        raise ImportError(
            f"{table}.{column} at {where} is not valid JSON ({error}); "
            "the gateway decodes this column with serde"
        ) from error


def load_table(
    connection: sqlite3.Connection,
    table: str,
    columns: Sequence[tuple[str, str]],
    keys: Sequence[str],
) -> list[dict[str, Any]]:
    present = table_columns(connection, table)
    expected = [name for name, _ in columns]
    optional = LEGACY_OPTIONAL_COLUMNS.get(table, frozenset())
    missing = [name for name in expected if name not in present and name not in optional]
    if missing:
        raise ImportError(
            f"{table} is missing required column(s) {missing}; "
            "this snapshot does not match the legacy Swarm schema"
        )
    extra = [name for name in present if name not in expected]
    if extra:
        raise ImportError(
            f"{table} has column(s) this tool does not know: {extra}; "
            "dropping them would lose state. Remove them from the snapshot copy, "
            "or extend the tool deliberately"
        )

    selected = ", ".join(name for name in expected if name in present)
    order = ", ".join(keys)
    raw_rows = connection.execute(
        f"SELECT {selected} FROM {table} ORDER BY {order}"
    ).fetchall()

    rows: list[dict[str, Any]] = []
    for index, raw_row in enumerate(raw_rows):
        row: dict[str, Any] = {}
        where = f"row {index} ({table} order {order})"
        for name, kind in columns:
            if name not in present:
                row[name] = None  # additive legacy column absent from this build
                continue
            row[name] = DECODERS[kind](raw_row[name], table, name, where)
            if (
                row[name] is None
                and name not in NULLABLE_COLUMNS.get(table, frozenset())
            ):
                raise ImportError(
                    f"{table}.{name} at {where} is NULL but the target column is NOT NULL"
                )
        label = row_label(row, keys)
        for name in JSON_COLUMNS.get(table, ()):
            validate_json(table, name, row[name], label)
        for name, allowed in ENUM_COLUMNS.get(table, ()):
            if row[name] not in allowed:
                raise ImportError(
                    f"{table}.{name} at {label} is {row[name]!r}; "
                    f"the gateway only reads {sorted(allowed)}"
                )
        if table == "swarm_items" and row["seq"] < 1:
            raise ImportError(f"{table}.seq at {label} must be >= 1")
        if table == "swarm_inputs":
            try:
                uuid.UUID(row["input_id"])
            except ValueError as error:
                raise ImportError(
                    f"{table}.input_id at {label} is not a UUID; the gateway only "
                    "accepts UUID idempotency keys, so this receipt could never be replayed"
                ) from error
        if table == "swarm_sessions" and row["last_item_seq"] < 0:
            raise ImportError(f"{table}.last_item_seq at {label} must be >= 0")
        rows.append(row)
    return rows


def check_duplicates(
    table: str, rows: Sequence[dict[str, Any]], keys: Sequence[str]
) -> None:
    seen: set[tuple[Any, ...]] = set()
    for row in rows:
        key = tuple(row[name] for name in keys)
        if key in seen:
            raise ImportError(
                f"{table} has a duplicate primary key {key}; refusing to import"
            )
        seen.add(key)


def repair_rows(
    rows: dict[str, list[dict[str, Any]]], strict: bool
) -> list[str]:
    """Fix crash artefacts the legacy non-transactional statements could leave."""
    repairs: list[str] = []
    sessions = rows["swarm_sessions"]
    session_ids = {row["logical_id"] for row in sessions}

    max_seq: dict[str, int] = {}
    for item in rows["swarm_items"]:
        max_seq[item["logical_id"]] = max(
            max_seq.get(item["logical_id"], 0), item["seq"]
        )

    for row in sessions:
        observed = max_seq.get(row["logical_id"], 0)
        if row["last_item_seq"] != observed:
            message = (
                f"swarm_sessions.last_item_seq for {row['logical_id']!r} is "
                f"{row['last_item_seq']}, MAX(seq) is {observed}"
            )
            if strict:
                raise ImportError(message + " (--strict)")
            repairs.append(message + " -> set to MAX(seq)")
            row["last_item_seq"] = observed

    for table in ("swarm_items", "swarm_inputs", "swarm_turns", "swarm_bindings"):
        kept = [row for row in rows[table] if row["logical_id"] in session_ids]
        dropped = len(rows[table]) - len(kept)
        if dropped:
            message = (
                f"{table}: {dropped} row(s) reference a logical_id without a session "
                "(a legacy non-transactional delete)"
            )
            if strict:
                raise ImportError(message + " (--strict)")
            repairs.append(message + " -> dropped")
            rows[table] = kept
    return repairs


def read_snapshot(
    path: Path, immutable: bool, strict: bool, *, digest: Callable[[Path], str]
) -> Snapshot:
    """Read and fingerprint one stable main file and its optional WAL."""
    main_path = path.resolve()
    wal_path = Path(str(main_path) + "-wal")
    initial = (file_stamp(main_path), file_stamp(wal_path))
    if immutable and initial[1] is not None:
        raise ImportError(
            "--immutable ignores a non-empty WAL; omit --immutable or use a checkpointed copy"
        )
    connection = open_snapshot(main_path, immutable)
    try:
        connection.execute("BEGIN")  # read every table from the same SQLite snapshot
        tables = existing_tables(connection)
        missing = [
            name
            for name in ("swarm_meta", *(table for table, _, _ in TABLES))
            if name not in tables
        ]
        if missing:
            raise ImportError(
                "snapshot is not a legacy Swarm state database: "
                f"found tables {sorted(tables)}, missing {missing}"
            )
        version = read_meta_version(connection)
        rows: dict[str, list[dict[str, Any]]] = {}
        present: dict[str, list[str]] = {}
        for table, columns, keys in TABLES:
            rows[table] = load_table(connection, table, columns, keys)
            check_duplicates(table, rows[table], keys)
            present[table] = table_columns(connection, table)
        main_sha256 = digest(main_path)
        wal_sha256 = digest(wal_path) if initial[1] is not None else None
        if initial != (file_stamp(main_path), file_stamp(wal_path)):
            raise ImportError("snapshot files changed during the read; export from a frozen copy")
    except OSError as error:
        raise ImportError(f"cannot read snapshot files from the frozen copy: {error}") from error
    finally:
        connection.close()

    repairs = repair_rows(rows, strict)
    return Snapshot(
        path=path,
        sha256=main_sha256,
        wal_sha256=wal_sha256,
        version=version,
        rows=rows,
        present_columns=present,
        repairs=repairs,
    )
