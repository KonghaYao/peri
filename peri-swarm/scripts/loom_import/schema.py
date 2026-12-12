"""Column contracts shared by the legacy reader, PostgreSQL writer and checks."""

from __future__ import annotations

SCHEMA_VERSION = 1
ENGINE = "postgres"
CONTRACT = "peri.swarm.postgres/v1"

TEXT = "text"
INT = "int"
BOOL = "bool"

# ── legacy → target shape ───────────────────────────────────────────────────
#
# The target's column lists; the legacy schema used the same names (see
# `git show 9332fae19:peri-swarm/src/store/turso.rs`). Two additive legacy
# columns may be absent from older snapshots and are imported as NULL.

SESSIONS_COLUMNS: tuple[tuple[str, str], ...] = (
    ("logical_id", TEXT),
    ("root_session_id", TEXT),
    ("actor_key", TEXT),
    ("cwd", TEXT),
    ("state", TEXT),
    ("model", TEXT),
    ("instructions", TEXT),
    ("mcp_json", TEXT),
    ("environment_json", TEXT),
    ("metadata_json", TEXT),
    ("prompt_cache_options_json", TEXT),
    ("created_at", TEXT),
    ("last_activity_at", TEXT),
    ("last_item_seq", INT),
)
ITEMS_COLUMNS: tuple[tuple[str, str], ...] = (
    ("logical_id", TEXT),
    ("seq", INT),
    ("item_id", TEXT),
    ("kind", TEXT),
    ("source", TEXT),
    ("payload_json", TEXT),
    ("created_at", TEXT),
    ("truncated", BOOL),
)
INPUTS_COLUMNS: tuple[tuple[str, str], ...] = (
    ("logical_id", TEXT),
    ("input_id", TEXT),
    ("fingerprint", TEXT),
    ("state", TEXT),
    ("created_at", TEXT),
)
BINDINGS_COLUMNS: tuple[tuple[str, str], ...] = (
    ("logical_env_id", TEXT),
    ("logical_id", TEXT),
    ("sandbox_id", TEXT),
    ("workspace_path", TEXT),
    ("sandbox_root", TEXT),
    ("settings_profile", TEXT),
    ("token_file", TEXT),
    ("last_run_id", TEXT),
    ("last_used_at", TEXT),
)
TURNS_COLUMNS: tuple[tuple[str, str], ...] = (
    ("logical_id", TEXT),
    ("turn_id", TEXT),
    ("status", TEXT),
    ("created_at", INT),
    ("started_at", INT),
    ("completed_at", INT),
    ("error_json", TEXT),
    ("usage_json", TEXT),
    ("subagent_id", TEXT),
)

# Columns that older legacy builds added with `ALTER TABLE ... ADD COLUMN` and
# may legitimately be missing from a snapshot.
LEGACY_OPTIONAL_COLUMNS: dict[str, frozenset[str]] = {
    "swarm_sessions": frozenset({"metadata_json", "prompt_cache_options_json"}),
}

NULLABLE_COLUMNS: dict[str, frozenset[str]] = {
    "swarm_sessions": frozenset(
        {"model", "instructions", "mcp_json", "metadata_json", "prompt_cache_options_json"}
    ),
    "swarm_items": frozenset(),
    "swarm_inputs": frozenset(),
    "swarm_bindings": frozenset({"settings_profile", "token_file", "last_run_id"}),
    "swarm_turns": frozenset(
        {"started_at", "completed_at", "error_json", "usage_json", "subagent_id"}
    ),
}

# Insert order: parents before rows that reference them.
TABLES: tuple[tuple[str, tuple[tuple[str, str], ...], tuple[str, ...]], ...] = (
    ("swarm_sessions", SESSIONS_COLUMNS, ("logical_id",)),
    ("swarm_items", ITEMS_COLUMNS, ("logical_id", "seq")),
    ("swarm_inputs", INPUTS_COLUMNS, ("logical_id", "input_id")),
    ("swarm_bindings", BINDINGS_COLUMNS, ("logical_env_id",)),
    ("swarm_turns", TURNS_COLUMNS, ("logical_id", "turn_id")),
)

JSON_COLUMNS: dict[str, tuple[str, ...]] = {
    "swarm_sessions": (
        "mcp_json",
        "environment_json",
        "metadata_json",
        "prompt_cache_options_json",
    ),
    "swarm_items": ("source", "payload_json"),
    "swarm_turns": ("error_json", "usage_json"),
}

# `03-verify.sql` check name for each enum column (the tables share `state`).
ENUM_CHECK_NAMES: dict[str, str] = {
    "swarm_sessions": "session_state",
    "swarm_items": "item_kind",
    "swarm_inputs": "input_state",
    "swarm_turns": "turn_status",
}

ENUM_COLUMNS: dict[str, tuple[tuple[str, frozenset[str]], ...]] = {
    "swarm_sessions": (
        (
            "state",
            frozenset({"creating", "idle", "running", "recovering", "stopped", "failed"}),
        ),
    ),
    "swarm_items": (
        (
            "kind",
            frozenset(
                {
                    "message",
                    "thought",
                    "tool_call",
                    "tool_update",
                    "tool_result",
                    "receipt",
                    "approval",
                }
            ),
        ),
    ),
    "swarm_inputs": (("state", frozenset({"accepted", "handed_off", "failed"})),),
    "swarm_turns": (
        (
            "status",
            frozenset(
                {"queued", "in_progress", "waiting", "completed", "failed", "cancelled"}
            ),
        ),
    ),
}
