#!/usr/bin/env python3
"""One-off offline import of a legacy Loom/libSQL Swarm state database into PostgreSQL.

The gateway no longer carries a Loom/Turso client, so the cutover is an offline,
operator-driven job: take a **read-only snapshot** of the old Swarm state
database, translate it here, import it into an **empty, dedicated** PostgreSQL
database, and reconcile the result before the new build starts.

This tool is Python-3 standard library only. It never runs the gateway and never
adds a runtime dependency to it.

## Supported snapshot

The snapshot must be an SQLite-format file whose schema is the one the Loom
build wrote (`swarm_meta` + the five `swarm_*` tables). Accepted ways to obtain
it, all read-only on the source:

1. the storage provider's physical backup/export of the logical database
   (a libSQL database file, optionally with its `-wal`/`-shm` siblings), or
2. `sqlite3 old.db '.dump' > dump.sql` against a restored copy, then
   `sqlite3 snapshot.db < dump.sql` to materialize a plain SQLite file.

A hot copy without its `-wal` file may miss the newest commits: stop writes
first (see README「从 Loom 割接」). Use a frozen copy and keep its WAL beside it.
Use `--immutable` only for a checkpointed snapshot with no non-empty WAL.
The manifest records the main file and non-empty WAL checksums separately.

## Cutover sequence

    1. stop the old gateway, keep the old Loom database read-only
    2. take the snapshot and checksum it (the manifest records sha256)
    3. create a dedicated empty PostgreSQL database (never the session database)
    4. python3 import_loom_state.py inspect --snapshot snapshot.db
    5. python3 import_loom_state.py export --snapshot snapshot.db --out-dir out/
    6. psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -f out/01-schema.sql
       psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -f out/02-data.sql
       psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -qAt -f out/03-verify.sql > out/observed.txt
    7. python3 import_loom_state.py check --expected out/expected.json --observed out/observed.txt
    8. start the new build; keep the old Loom database read-only for comparison

`01-schema.sql` creates the gateway's v1 schema (mirrored from
`src/store/postgres/schema.rs`) and pins the `swarm_meta` identity row. It refuses
a schema that already contains any relation. Use `--no-ddl` only for a target
with a pre-existing v1 identity and empty data tables. Start the current gateway
after reconciliation so it can migrate the imported database to v4.

The tool repairs three legacy crash artefacts (reported in the manifest and on
stdout): a stale `swarm_sessions.last_item_seq` (set to `MAX(seq)`), orphan
items/inputs/turns, and bindings that point at a session that no longer exists.
`--strict` turns any repair into an error instead.

Refused, because the new build cannot read them: unknown enum text, invalid
JSON in a JSON column, non-integer `seq`/turn timestamp, a `truncated` value
outside `0`/`1`, NUL bytes or invalid UTF-8 in TEXT, duplicate primary keys,
and a `swarm_meta.version` other than `1`.
"""

from __future__ import annotations

import argparse
import datetime
import json
import sqlite3
import sys
from pathlib import Path
from typing import Any, Sequence

from loom_import.postgres import (
    CREATE_INDEX_SQL,
    CREATE_META_TABLE_SQL,
    CREATE_TABLE_SQL,
    data_sql,
    schema_sql,
)
from loom_import.reconciliation import compare_checks, expected_checks, verify_sql
from loom_import.schema import CONTRACT, ENGINE, SCHEMA_VERSION, TABLES
from loom_import.snapshot import ImportError, Snapshot, read_snapshot, sha256_file

# Keep the fixture and schema checks usable through the original entry module.
__all__ = [
    "CREATE_INDEX_SQL",
    "CREATE_META_TABLE_SQL",
    "CREATE_TABLE_SQL",
    "ImportError",
    "Snapshot",
    "expected_checks",
    "load_snapshot",
    "main",
    "manifest",
    "sha256_file",
]


def load_snapshot(path: Path, immutable: bool, strict: bool) -> Snapshot:
    return read_snapshot(path, immutable, strict, digest=sha256_file)


def manifest(snapshot: Snapshot, created_at: str, include_ddl: bool) -> dict[str, Any]:
    return {
        "tool": "peri-swarm/scripts/import_loom_state.py",
        "created_at": created_at,
        "source_snapshot": str(snapshot.path),
        "source_sha256": snapshot.sha256,
        "source_wal_sha256": snapshot.wal_sha256,
        "legacy_meta_version": snapshot.version,
        "target_identity": {
            "version": SCHEMA_VERSION,
            "engine": ENGINE,
            "contract": CONTRACT,
        },
        "includes_ddl": include_ddl,
        "source_columns": snapshot.present_columns,
        "rows": {table: len(snapshot.table(table)) for table, _, _ in TABLES},
        "repairs": snapshot.repairs,
    }


def command_inspect(args: argparse.Namespace) -> int:
    snapshot = load_snapshot(Path(args.snapshot), args.immutable, strict=False)
    checks = expected_checks(snapshot)
    print(f"snapshot: {snapshot.path}")
    print(f"sha256:   {snapshot.sha256}")
    if snapshot.wal_sha256:
        print(f"wal sha256: {snapshot.wal_sha256}")
    print(f"legacy swarm_meta.version: {snapshot.version}")
    for table, _, _ in TABLES:
        print(f"  {table}: {len(snapshot.table(table))} row(s)")
    print("invariants:")
    for name in (
        "last_item_seq_mismatch",
        "seq_starts_at_one",
        "seq_gap_sessions",
        "duplicate_inputs",
        "duplicate_root_sessions",
        "shared_input_ids",
        "orphan_items",
        "orphan_inputs",
        "orphan_turns",
        "orphan_bindings",
    ):
        print(f"  {name}={checks[name]}")
    if snapshot.repairs:
        print("repairs `export` would apply (use --strict to fail instead):")
        for repair in snapshot.repairs:
            print(f"  - {repair}")
    print("status: importable")
    return 0


def command_export(args: argparse.Namespace) -> int:
    snapshot = load_snapshot(Path(args.snapshot), args.immutable, strict=args.strict)
    created_at = args.created_at or datetime.datetime.now(
        datetime.timezone.utc
    ).strftime("%Y-%m-%dT%H:%M:%SZ")
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    written: list[Path] = []
    if not args.no_ddl:
        written.append(write(out_dir / "01-schema.sql", schema_sql(snapshot, created_at)))
    written.append(write(out_dir / "02-data.sql", data_sql(snapshot)))
    written.append(write(out_dir / "03-verify.sql", verify_sql()))
    written.append(
        write(
            out_dir / "expected.json",
            json.dumps(
                {
                    "checks": expected_checks(snapshot),
                    "manifest": manifest(snapshot, created_at, not args.no_ddl),
                },
                indent=2,
                ensure_ascii=False,
            )
            + "\n",
        )
    )

    print(f"snapshot: {snapshot.source_description()}")
    for table, _, _ in TABLES:
        print(f"  {table}: {len(snapshot.table(table))} row(s)")
    for repair in snapshot.repairs:
        print(f"repair: {repair}")
    print(f"identity created_at: {created_at}")
    print("written:")
    for path in written:
        print(f"  {path}")
    print("next:")
    if not args.no_ddl:
        print(
            '  psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 '
            f"-f {out_dir}/01-schema.sql"
        )
    print(
        '  psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 '
        f"-f {out_dir}/02-data.sql"
    )
    print(
        '  psql "$PERI_SWARM_STATE_STORE" -v ON_ERROR_STOP=1 -qAt '
        f"-f {out_dir}/03-verify.sql > {out_dir}/observed.txt"
    )
    print(
        "  python3 peri-swarm/scripts/import_loom_state.py check "
        f"--expected {out_dir}/expected.json --observed {out_dir}/observed.txt"
    )
    return 0


def write(path: Path, content: str) -> Path:
    path.write_text(content, encoding="utf-8")
    return path


def command_check(args: argparse.Namespace) -> int:
    expected = json.loads(Path(args.expected).read_text(encoding="utf-8"))["checks"]
    lines = Path(args.observed).read_text(encoding="utf-8").splitlines()
    problems = compare_checks(expected, lines)
    if problems:
        print("reconciliation FAILED:")
        for problem in problems:
            print(f"  - {problem}")
        return 1
    print(f"reconciliation OK: {len(expected)} checks match")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Offline import of a legacy Loom/libSQL Swarm state snapshot into PostgreSQL."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    sub = parser.add_subparsers(dest="command", required=True)

    def common(name: str, help_text: str) -> argparse.ArgumentParser:
        subparser = sub.add_parser(name, help=help_text)
        subparser.add_argument(
            "--snapshot", required=True, help="read-only legacy SQLite snapshot"
        )
        subparser.add_argument(
            "--immutable",
            action="store_true",
            help="open a checkpointed snapshot with immutable=1; a non-empty -wal is refused",
        )
        return subparser

    common("inspect", "validate a snapshot and print its invariants").set_defaults(
        func=command_inspect
    )
    export = common("export", "write the import and reconciliation SQL")
    export.add_argument("--out-dir", required=True)
    export.add_argument(
        "--created-at",
        help="RFC3339 timestamp for swarm_meta.created_at (default: now, UTC seconds)",
    )
    export.add_argument(
        "--strict",
        action="store_true",
        help="fail instead of repairing legacy crash artefacts",
    )
    export.add_argument(
        "--no-ddl",
        action="store_true",
        help="skip 01-schema.sql only for a pre-initialized v1 target with empty data tables",
    )
    export.set_defaults(func=command_export)

    check = sub.add_parser("check", help="compare psql output with expected.json")
    check.add_argument("--expected", required=True)
    check.add_argument("--observed", required=True)
    check.set_defaults(func=command_check)
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        return args.func(args)
    except ImportError as error:
        print(f"refusing to import: {error}", file=sys.stderr)
        return 2
    except sqlite3.Error as error:
        print(
            f"refusing to import: cannot read the snapshot ({error}); "
            "make sure it is a plain SQLite/libSQL file and copy its -wal/-shm "
            "siblings when it was not checkpointed",
            file=sys.stderr,
        )
        return 2


if __name__ == "__main__":
    sys.exit(main())
