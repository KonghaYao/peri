"""Evaluate the same invariants on decoded rows and the imported database."""

from __future__ import annotations

import json
from typing import Any, Callable, Iterable, Sequence

from .schema import CONTRACT, ENGINE, ENUM_CHECK_NAMES, ENUM_COLUMNS, JSON_COLUMNS
from .snapshot import Snapshot


def expected_checks(snapshot: Snapshot) -> dict[str, str]:
    sessions = snapshot.table("swarm_sessions")
    items = snapshot.table("swarm_items")
    inputs = snapshot.table("swarm_inputs")
    bindings = snapshot.table("swarm_bindings")
    turns = snapshot.table("swarm_turns")
    session_ids = {row["logical_id"] for row in sessions}

    seqs: dict[str, list[int]] = {}
    for item in items:
        seqs.setdefault(item["logical_id"], []).append(item["seq"])

    def failures(predicate: Callable[[Any], bool], values: Iterable[Any]) -> int:
        return sum(1 for value in values if predicate(value))

    def duplicates(rows: Sequence[dict[str, Any]], keys: Sequence[str]) -> int:
        return len(rows) - len({tuple(row[key] for key in keys) for row in rows})

    input_counts: dict[str, int] = {}
    for row in inputs:
        input_counts[row["input_id"]] = input_counts.get(row["input_id"], 0) + 1
    shared_input_ids = sum(1 for count in input_counts.values() if count > 1)

    checks = {
        "meta_rows": "1",
        "meta_version": str(snapshot.version),
        "meta_engine": ENGINE,
        "meta_contract": CONTRACT,
        "sessions": str(len(sessions)),
        "items": str(len(items)),
        "inputs": str(len(inputs)),
        "bindings": str(len(bindings)),
        "turns": str(len(turns)),
        "items_payload_bytes": str(
            sum(len(row["payload_json"].encode("utf-8")) for row in items)
        ),
        "sessions_environment_bytes": str(
            sum(len(row["environment_json"].encode("utf-8")) for row in sessions)
        ),
        "last_item_seq_mismatch": str(
            failures(
                lambda row: row["last_item_seq"]
                != max(seqs.get(row["logical_id"], [0])),
                sessions,
            )
        ),
        "seq_starts_at_one": str(failures(lambda batch: min(batch) != 1, seqs.values())),
        "seq_gap_sessions": str(
            failures(lambda batch: len(batch) != max(batch) - min(batch) + 1, seqs.values())
        ),
        "duplicate_seq": str(duplicates(items, ("logical_id", "seq"))),
        "duplicate_inputs": str(duplicates(inputs, ("logical_id", "input_id"))),
        "duplicate_root_sessions": str(duplicates(sessions, ("root_session_id",))),
        "orphan_items": str(
            failures(lambda row: row["logical_id"] not in session_ids, items)
        ),
        "orphan_inputs": str(
            failures(lambda row: row["logical_id"] not in session_ids, inputs)
        ),
        "orphan_turns": str(
            failures(lambda row: row["logical_id"] not in session_ids, turns)
        ),
        "orphan_bindings": str(
            failures(lambda row: row["logical_id"] not in session_ids, bindings)
        ),
        "shared_input_ids": str(shared_input_ids),
    }
    # These must be 0: the loader already refused anything the gateway cannot
    # read. They stay real counts so the SQL side and this tool cannot silently
    # disagree about which shapes are accepted.
    for table, columns in ENUM_COLUMNS.items():
        for column, allowed in columns:
            # Same names `03-verify.sql` prints; `state` alone would collide
            # between sessions and inputs.
            checks[f"invalid_{ENUM_CHECK_NAMES[table]}"] = str(
                failures(lambda row: row[column] not in allowed, snapshot.table(table))
            )
    for table, columns in JSON_COLUMNS.items():
        for column in columns:
            checks[f"invalid_{column}"] = str(
                failures(
                    lambda row: row[column] is not None and not is_json(row[column]),
                    snapshot.table(table),
                )
            )
    checks["null_environment_json"] = str(
        failures(lambda row: row["environment_json"] is None, sessions)
    )
    return checks


def is_json(text: str) -> bool:
    try:
        json.loads(text)
    except json.JSONDecodeError:
        return False
    return True


def verify_sql() -> str:
    """One `key=value` line per reconciliation check, in file order."""
    checks: list[tuple[str, str]] = [
        ("meta_rows", "SELECT count(*) FROM swarm_meta"),
        ("meta_version", "SELECT coalesce(max(version)::text, '') FROM swarm_meta"),
        ("meta_engine", "SELECT coalesce(max(engine), '') FROM swarm_meta"),
        ("meta_contract", "SELECT coalesce(max(contract), '') FROM swarm_meta"),
        ("sessions", "SELECT count(*) FROM swarm_sessions"),
        ("items", "SELECT count(*) FROM swarm_items"),
        ("inputs", "SELECT count(*) FROM swarm_inputs"),
        ("bindings", "SELECT count(*) FROM swarm_bindings"),
        ("turns", "SELECT count(*) FROM swarm_turns"),
        (
            "items_payload_bytes",
            "SELECT coalesce(sum(octet_length(payload_json)), 0) FROM swarm_items",
        ),
        (
            "sessions_environment_bytes",
            "SELECT coalesce(sum(octet_length(environment_json)), 0) FROM swarm_sessions",
        ),
        (
            "last_item_seq_mismatch",
            "SELECT count(*) FROM swarm_sessions s"
            " LEFT JOIN (SELECT logical_id, max(seq) AS max_seq FROM swarm_items GROUP BY 1) i"
            " USING (logical_id) WHERE s.last_item_seq <> coalesce(i.max_seq, 0)",
        ),
        (
            "seq_starts_at_one",
            "SELECT count(*) FROM (SELECT logical_id FROM swarm_items"
            " GROUP BY 1 HAVING min(seq) <> 1) bad",
        ),
        (
            "seq_gap_sessions",
            "SELECT count(*) FROM (SELECT logical_id FROM swarm_items"
            " GROUP BY 1 HAVING count(*) <> max(seq) - min(seq) + 1) bad",
        ),
        (
            "duplicate_seq",
            "SELECT count(*) - count(DISTINCT (logical_id, seq)) FROM swarm_items",
        ),
        (
            "duplicate_inputs",
            "SELECT count(*) - count(DISTINCT (logical_id, input_id)) FROM swarm_inputs",
        ),
        (
            "duplicate_root_sessions",
            "SELECT count(*) - count(DISTINCT root_session_id) FROM swarm_sessions",
        ),
        (
            "orphan_items",
            "SELECT count(*) FROM swarm_items i WHERE NOT EXISTS"
            " (SELECT 1 FROM swarm_sessions s WHERE s.logical_id = i.logical_id)",
        ),
        (
            "orphan_inputs",
            "SELECT count(*) FROM swarm_inputs i WHERE NOT EXISTS"
            " (SELECT 1 FROM swarm_sessions s WHERE s.logical_id = i.logical_id)",
        ),
        (
            "orphan_turns",
            "SELECT count(*) FROM swarm_turns t WHERE NOT EXISTS"
            " (SELECT 1 FROM swarm_sessions s WHERE s.logical_id = t.logical_id)",
        ),
        (
            "orphan_bindings",
            "SELECT count(*) FROM swarm_bindings b WHERE NOT EXISTS"
            " (SELECT 1 FROM swarm_sessions s WHERE s.logical_id = b.logical_id)",
        ),
        (
            "shared_input_ids",
            "SELECT count(*) FROM (SELECT input_id FROM swarm_inputs"
            " GROUP BY 1 HAVING count(*) > 1) bad",
        ),
    ]
    for table, columns in ENUM_COLUMNS.items():
        for column, allowed in columns:
            values = ",".join(f"'{value}'" for value in sorted(allowed))
            checks.append(
                (
                    f"invalid_{ENUM_CHECK_NAMES[table]}",
                    f"SELECT count(*) FROM {table} WHERE {column} NOT IN ({values})",
                )
            )
    for table, columns in JSON_COLUMNS.items():
        for column in columns:
            checks.append(
                (
                    f"invalid_{column}",
                    f"SELECT count(*) FROM {table} WHERE {column} IS NOT NULL"
                    f" AND NOT ({column} IS JSON)",
                )
            )
    checks.append(
        (
            "null_environment_json",
            "SELECT count(*) FROM swarm_sessions WHERE environment_json IS NULL",
        )
    )

    parts = [
        "-- Generated by peri-swarm/scripts/import_loom_state.py",
        "-- Run with: psql -v ON_ERROR_STOP=1 -qAt -f 03-verify.sql",
        "-- Every result line is `check=value`; compare it with expected.json.",
        "",
    ]
    for name, query in checks:
        parts.append(f"SELECT '{name}=' || ({' '.join(query.split())})::text;")
    return "\n".join(parts) + "\n"


def compare_checks(expected: dict[str, str], lines: Iterable[str]) -> list[str]:
    """Report missing, mismatched and extra checks in stable input order."""
    observed: dict[str, str] = {}
    for line in lines:
        line = line.strip()
        if not line or "=" not in line:
            continue
        name, _, value = line.partition("=")
        observed[name.strip()] = value.strip()
    problems: list[str] = []
    for name, value in expected.items():
        if name not in observed:
            problems.append(f"missing check {name} (expected {value})")
        elif observed[name] != value:
            problems.append(f"{name}: expected {value}, observed {observed[name]}")
    for name in observed:
        if name not in expected:
            problems.append(f"unexpected check {name}={observed[name]}")
    return problems
