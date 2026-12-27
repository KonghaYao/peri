//! Statements of the Swarm state database.
//!
//! Every statement is static with `$n` binding parameters; dynamic values (ids,
//! timestamps, JSON text) only travel as bound parameters. `$n` covers exactly
//! `1..=bind_count` for every statement — [`super::sql_test`] pins that, so a
//! rewrite cannot silently leave a hole.
//!
//! Two SQLite-isms of the Loom-era adapter are gone:
//!
//! - `changes()` sequencing is replaced by an explicit transaction check
//!   (`create_hosted_session` inspects `rows_affected` of the guarded binding
//!   update before inserting the session);
//! - `json_extract` / `json_each` are `jsonb` operators on the stored TEXT
//!   columns (`metadata_json`, `environment_json`), which keeps the stored
//!   bytes unchanged.

use crate::domain::ItemOrder;

/// Same identity rule as the in-memory fake: only `root_session_id` and `cwd`
/// may repeat for one `logical_id`, otherwise the update affects 0 rows and the
/// caller sees a conflict. A second `logical_id` claiming the same
/// `root_session_id` fails on the unique constraint, also a conflict.
pub(super) const UPSERT_SESSION_SQL: &str = "INSERT INTO swarm_sessions (
    logical_id, root_session_id, actor_key, cwd, state, model, instructions,
    mcp_json, environment_json, metadata_json, prompt_cache_options_json,
    created_at, last_activity_at, last_item_seq, agent_id, agent_json)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
ON CONFLICT (logical_id) DO UPDATE SET
    actor_key = excluded.actor_key,
    state = excluded.state,
    model = excluded.model,
    instructions = excluded.instructions,
    mcp_json = excluded.mcp_json,
    environment_json = excluded.environment_json,
    metadata_json = excluded.metadata_json,
    prompt_cache_options_json = excluded.prompt_cache_options_json,
    last_activity_at = excluded.last_activity_at,
    last_item_seq = excluded.last_item_seq
WHERE swarm_sessions.root_session_id = excluded.root_session_id
  AND swarm_sessions.cwd = excluded.cwd
  AND swarm_sessions.agent_id = excluded.agent_id
  AND swarm_sessions.agent_json = excluded.agent_json
  AND swarm_sessions.model IS NOT DISTINCT FROM excluded.model
  AND swarm_sessions.instructions IS NOT DISTINCT FROM excluded.instructions
  AND swarm_sessions.mcp_json IS NOT DISTINCT FROM excluded.mcp_json";

/// Unconditional insert of a brand-new hosted session identity.
pub(super) const INSERT_SESSION_SQL: &str = "INSERT INTO swarm_sessions (
    logical_id, root_session_id, actor_key, cwd, state, model, instructions,
    mcp_json, environment_json, metadata_json, prompt_cache_options_json,
    created_at, last_activity_at, last_item_seq, agent_id, agent_json)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)";

pub(super) const SELECT_SESSION_SQL: &str =
    "SELECT logical_id, root_session_id, actor_key, cwd, state,
    model, instructions, mcp_json, environment_json, metadata_json,
    prompt_cache_options_json, created_at, last_activity_at, last_item_seq,
    agent_id, agent_json
    FROM swarm_sessions WHERE logical_id = $1";

pub(super) const UPDATE_SESSION_SQL: &str = "UPDATE swarm_sessions
    SET state = CASE WHEN state IN ('vault_stop_unconfirmed', 'vault_mutating', 'vault_opening') THEN state ELSE $2 END,
        last_item_seq = $3, last_activity_at = $4 WHERE logical_id = $1";

/// `sessions.update`. Each boolean decides whether the paired value replaces
/// the stored one; the two fields whose official spelling can also "clear"
/// bind `NULL` with the boolean set.
pub(super) const PATCH_SESSION_SQL: &str = "UPDATE swarm_sessions SET
    model = CASE WHEN $2 THEN $3 ELSE model END,
    mcp_json = CASE WHEN $4 THEN $5 ELSE mcp_json END,
    metadata_json = CASE WHEN $6 THEN $7 ELSE metadata_json END,
    prompt_cache_options_json = CASE WHEN $8 THEN $9 ELSE prompt_cache_options_json END,
    last_activity_at = CASE WHEN $10 THEN $11 ELSE last_activity_at END
    WHERE logical_id = $1";

/// `sessions.list` base statement; metadata predicates are inserted by
/// [`session_list_sql`]. `$1` is the exclusive id cursor (`''` = none), `$2` is
/// `limit + 1`.
const SESSION_LIST_ASC_PREFIX: &str = "SELECT logical_id, root_session_id, actor_key, cwd, state,
    model, instructions, mcp_json, environment_json, metadata_json,
    prompt_cache_options_json, created_at, last_activity_at, last_item_seq,
    agent_id, agent_json
    FROM swarm_sessions s
    WHERE ($1 = '' OR s.logical_id > $1)";

const SESSION_LIST_DESC_PREFIX: &str = "SELECT logical_id, root_session_id, actor_key, cwd, state,
    model, instructions, mcp_json, environment_json, metadata_json,
    prompt_cache_options_json, created_at, last_activity_at, last_item_seq,
    agent_id, agent_json
    FROM swarm_sessions s
    WHERE ($1 = '' OR s.logical_id < $1)";

const SESSION_LIST_ASC_SUFFIX: &str = " ORDER BY s.logical_id ASC LIMIT $2";
const SESSION_LIST_DESC_SUFFIX: &str = " ORDER BY s.logical_id DESC LIMIT $2";

/// Mini startup reconciliation page: durable `running` rows plus rows whose
/// turn row outlived its writer. `$1` is the exclusive `logical_id` cursor
/// (`''` = none), `$2` the page limit. The turn predicate matches
/// [`crate::domain::TurnStatus::is_open`].
pub(super) const UNSETTLED_SESSIONS_SQL: &str =
    "SELECT logical_id, root_session_id, actor_key, cwd, state,
    model, instructions, mcp_json, environment_json, metadata_json,
    prompt_cache_options_json, created_at, last_activity_at, last_item_seq,
    agent_id, agent_json
    FROM swarm_sessions s
    WHERE ($1 = '' OR s.logical_id > $1)
      AND (s.state = 'running' OR EXISTS (
          SELECT 1 FROM swarm_turns t
          WHERE t.logical_id = s.logical_id
            AND t.status IN ('queued', 'in_progress', 'waiting')))
    ORDER BY s.logical_id ASC LIMIT $2";

/// Environment id of one session, read before the binding lock. `NULL` when the
/// session does not exist or its environment carries no id (for example `none`).
pub(super) const SELECT_SESSION_ENV_ID_SQL: &str =
    "SELECT environment_json::jsonb ->> 'id' FROM swarm_sessions WHERE logical_id = $1";

/// Transaction-scoped row lock on one environment binding.
///
/// Two sessions of one hosted environment must not hand the binding to a
/// session the other transaction is deleting, so every delete of such a session
/// takes this lock first; the second deleter blocks and then re-reads under
/// READ COMMITTED.
pub(super) const LOCK_BINDING_SQL: &str =
    "SELECT 1 FROM swarm_bindings WHERE logical_env_id = $1 FOR UPDATE";

pub(super) const ENVIRONMENT_IN_USE_SQL: &str = "SELECT EXISTS (
    SELECT 1 FROM swarm_sessions
    WHERE (environment_json::jsonb ->> 'type') = 'openai_hosted'
      AND (environment_json::jsonb ->> 'id') = $1
)";

pub(super) const DELETE_UNREFERENCED_BINDING_SQL: &str = "DELETE FROM swarm_bindings
    WHERE logical_env_id = $1 AND NOT EXISTS (
        SELECT 1 FROM swarm_sessions
        WHERE (environment_json::jsonb ->> 'type') = 'openai_hosted'
          AND (environment_json::jsonb ->> 'id') = $1
    )";

/// Remove a binding of this environment whose owner session no longer exists.
///
/// The hand-over above keeps the binding on a live session; a binding left
/// pointing at a deleted session (out-of-band `DELETE`, restored dump) would
/// otherwise survive forever. Scoped to the environment the delete already
/// locked.
///
/// The empty `logical_id` sentinel is deliberately **not** dangling: it marks a
/// standalone environment with no owning session, and deleting it here would
/// lose the identity of an environment that is still listed.
pub(super) const DELETE_DANGLING_BINDING_SQL: &str = "DELETE FROM swarm_bindings b
      WHERE b.logical_env_id = $1
        AND b.logical_id <> ''
        AND NOT EXISTS (SELECT 1 FROM swarm_sessions s WHERE s.logical_id = b.logical_id)";

pub(super) const DELETE_SESSION_SQL: &str = "DELETE FROM swarm_sessions WHERE logical_id = $1";
pub(super) const DELETE_ITEMS_SQL: &str = "DELETE FROM swarm_items WHERE logical_id = $1";
pub(super) const DELETE_INPUTS_SQL: &str = "DELETE FROM swarm_inputs WHERE logical_id = $1";
pub(super) const DELETE_TURNS_SQL: &str = "DELETE FROM swarm_turns WHERE logical_id = $1";

/// The binding records the most recent session to attach. Before deleting that
/// session, give another user of the same environment the binding in this
/// transaction. `environment_json` is TEXT this build wrote; a corrupt value
/// fails the delete visibly instead of silently keeping a stale binding.
pub(super) const REASSIGN_BINDINGS_SQL: &str = "UPDATE swarm_bindings SET logical_id = COALESCE((
    SELECT s.logical_id FROM swarm_sessions s
    WHERE s.logical_id <> $1
      AND (s.environment_json::jsonb ->> 'type') = 'openai_hosted'
      AND (s.environment_json::jsonb ->> 'id') = swarm_bindings.logical_env_id
    ORDER BY s.logical_id LIMIT 1
), logical_id) WHERE logical_id = $1";

pub(super) const DELETE_BINDINGS_SQL: &str = "DELETE FROM swarm_bindings WHERE logical_id = $1";

pub(super) const UPSERT_TURN_SQL: &str = "INSERT INTO swarm_turns
    (logical_id, turn_id, status, created_at, started_at, completed_at,
     error_json, usage_json, subagent_id)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (logical_id, turn_id) DO UPDATE SET
        status = excluded.status,
        started_at = excluded.started_at,
        completed_at = excluded.completed_at,
        error_json = excluded.error_json,
        usage_json = COALESCE(excluded.usage_json, swarm_turns.usage_json),
        subagent_id = excluded.subagent_id
    WHERE excluded.status IN ('completed', 'failed', 'cancelled')
       OR swarm_turns.status = 'queued'
       OR (swarm_turns.status IN ('in_progress', 'waiting')
           AND excluded.status IN ('in_progress', 'waiting'))";

/// Registration is insert-only: the first acceptance owns the turn row and a
/// replay must observe it instead of replacing its status.
pub(super) const RESERVE_TURN_SQL: &str = "INSERT INTO swarm_turns
    (logical_id, turn_id, status, created_at, started_at, completed_at,
     error_json, usage_json, subagent_id)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (logical_id, turn_id) DO NOTHING";

/// The single `queued → in_progress` claim. A runner that affects zero rows
/// lost the race or found a terminal and must not prompt.
pub(super) const CLAIM_TURN_SQL: &str = "UPDATE swarm_turns
    SET status = 'in_progress', started_at = $3
    WHERE logical_id = $1 AND turn_id = $2 AND status = 'queued'";

/// Usage-only turn write. An observation touches `usage_json` and nothing
/// else: a late `usage_update` must neither revive a terminal row nor replace
/// the usage the terminal write recorded. A missing row is created open so a
/// usage fact that arrives before the opening write is not lost.
pub(super) const RECORD_TURN_USAGE_SQL: &str = "INSERT INTO swarm_turns
    (logical_id, turn_id, status, created_at, started_at, usage_json)
    VALUES ($1, $2, 'in_progress', $3, $4, $5)
    ON CONFLICT (logical_id, turn_id) DO UPDATE SET usage_json = excluded.usage_json
    WHERE swarm_turns.status IN ('queued', 'in_progress', 'waiting')";

pub(super) const SELECT_TURN_SQL: &str =
    "SELECT logical_id, turn_id, status, created_at, started_at,
    completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1 AND turn_id = $2";

/// `session.error` source: the most recent failed turn of one session. Keyset
/// comes from the same `(created_at, turn_id)` order `turns.list` uses, so the
/// projection names the same row a caller reading the list would treat as last.
pub(super) const SELECT_LATEST_FAILED_TURN_SQL: &str =
    "SELECT logical_id, turn_id, status, created_at, started_at,
    completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1 AND status = 'failed'
    ORDER BY created_at DESC, turn_id DESC LIMIT 1";

pub(super) const SELECT_TURNS_ASC_SQL: &str = "SELECT logical_id, turn_id, status, created_at,
    started_at, completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1
    ORDER BY created_at ASC, turn_id ASC LIMIT $2";

pub(super) const SELECT_TURNS_ASC_AFTER_SQL: &str =
    "SELECT logical_id, turn_id, status, created_at,
    started_at, completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1 AND
    (created_at > $2 OR (created_at = $2 AND turn_id > $3))
    ORDER BY created_at ASC, turn_id ASC LIMIT $4";

pub(super) const SELECT_TURNS_DESC_SQL: &str = "SELECT logical_id, turn_id, status, created_at,
    started_at, completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1
    ORDER BY created_at DESC, turn_id DESC LIMIT $2";

pub(super) const SELECT_TURNS_DESC_AFTER_SQL: &str =
    "SELECT logical_id, turn_id, status, created_at,
    started_at, completed_at, error_json, usage_json, subagent_id
    FROM swarm_turns WHERE logical_id = $1 AND
    (created_at < $2 OR (created_at = $2 AND turn_id < $3))
    ORDER BY created_at DESC, turn_id DESC LIMIT $4";

/// Session usage aggregate: every turn plus the session's configured model and
/// last activity in one read.
pub(super) const SELECT_SESSION_USAGE_TURNS_SQL: &str =
    "SELECT t.logical_id, t.turn_id, t.created_at, t.usage_json,
    s.model, s.last_activity_at
    FROM swarm_turns t
    JOIN swarm_sessions s ON s.logical_id = t.logical_id
    WHERE t.logical_id = $1
    ORDER BY t.created_at DESC, t.turn_id DESC LIMIT $2";

/// Agent-metrics window: cross-session turn rows in `[start_at, end_at]`
/// (Unix seconds), newest first.
pub(super) const SELECT_TURN_USAGE_WINDOW_SQL: &str =
    "SELECT t.logical_id, t.turn_id, t.created_at, t.usage_json,
    s.model, s.last_activity_at
    FROM swarm_turns t
    JOIN swarm_sessions s ON s.logical_id = t.logical_id
    WHERE t.created_at >= $1 AND t.created_at <= $2
    ORDER BY t.created_at DESC, t.turn_id DESC LIMIT $3";

// 条件更新只转换既有状态，不触碰 started_at、usage 或表结构。
pub(super) const TRANSITION_TURNS_SQL: &str = "UPDATE swarm_turns \
    SET status = $4, completed_at = $5, error_json = $6 \
    WHERE logical_id = $1 AND ($2::text IS NULL OR turn_id = $2) AND status = $3";

pub(super) const CLOSE_OPEN_TURNS_SQL: &str = "UPDATE swarm_turns
    SET status = $2, completed_at = $3, error_json = $4
    WHERE logical_id = $1 AND status IN ('queued', 'in_progress', 'waiting')";

/// Crash-recovery probe: does the session still own a non-terminal turn row?
/// Predicate matches [`crate::domain::TurnStatus::is_open`].
pub(super) const HAS_OPEN_TURN_SQL: &str = "SELECT EXISTS(SELECT 1 FROM swarm_turns
    WHERE logical_id = $1 AND status IN ('queued', 'in_progress', 'waiting'))";

pub(super) const INSERT_ITEM_SQL: &str = "INSERT INTO swarm_items
    (logical_id, seq, item_id, kind, source, payload_json, created_at, truncated)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";

pub(super) const SELECT_ITEMS_AFTER_SQL: &str = "SELECT logical_id, seq, item_id, kind, source,
    payload_json, created_at, truncated FROM swarm_items
    WHERE logical_id = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3";

pub(super) const SELECT_ITEMS_BEFORE_SQL: &str = "SELECT logical_id, seq, item_id, kind, source,
    payload_json, created_at, truncated FROM swarm_items
    WHERE logical_id = $1 AND seq < $2 ORDER BY seq DESC LIMIT $3";

pub(super) const SELECT_ITEMS_TAIL_SQL: &str = "SELECT logical_id, seq, item_id, kind, source,
    payload_json, created_at, truncated FROM swarm_items
    WHERE logical_id = $1 ORDER BY seq DESC LIMIT $2";

pub(super) const SELECT_ITEM_BY_ID_SQL: &str = "SELECT logical_id, seq, item_id, kind, source,
    payload_json, created_at, truncated FROM swarm_items
    WHERE logical_id = $1 AND item_id = $2 ORDER BY seq DESC LIMIT 1";

// Item-grouped pagination (`design §4.2`). `page` selects items by their
// greatest `seq` — never by rows — so a cursor resolved from an item id cannot
// land inside the same item and repeat it. The outer query then returns every
// row of the selected items; the caller derives `data` from each item's last
// row. The join carries `logical_id` so a caller-supplied input id that repeats
// across sessions can never pull another session's rows.
pub(super) const SELECT_ITEM_PAGE_ASC_SQL: &str = "WITH page AS (
    SELECT logical_id, item_id, MAX(seq) AS last_seq FROM swarm_items
    WHERE logical_id = $1 GROUP BY logical_id, item_id HAVING MAX(seq) > $2
    ORDER BY last_seq ASC LIMIT $3)
  SELECT i.logical_id, i.seq, i.item_id, i.kind, i.source, i.payload_json,
    i.created_at, i.truncated
  FROM swarm_items i
  JOIN page p ON i.logical_id = p.logical_id AND i.item_id = p.item_id
  ORDER BY i.seq ASC";

pub(super) const SELECT_ITEM_PAGE_DESC_SQL: &str = "WITH page AS (
    SELECT logical_id, item_id, MAX(seq) AS last_seq FROM swarm_items
    WHERE logical_id = $1 GROUP BY logical_id, item_id HAVING MAX(seq) < $2
    ORDER BY last_seq DESC LIMIT $3)
  SELECT i.logical_id, i.seq, i.item_id, i.kind, i.source, i.payload_json,
    i.created_at, i.truncated
  FROM swarm_items i
  JOIN page p ON i.logical_id = p.logical_id AND i.item_id = p.item_id
  ORDER BY i.seq DESC";

pub(super) const SELECT_ITEM_PAGE_TAIL_SQL: &str = "WITH page AS (
    SELECT logical_id, item_id, MAX(seq) AS last_seq FROM swarm_items
    WHERE logical_id = $1 GROUP BY logical_id, item_id
    ORDER BY last_seq DESC LIMIT $2)
  SELECT i.logical_id, i.seq, i.item_id, i.kind, i.source, i.payload_json,
    i.created_at, i.truncated
  FROM swarm_items i
  JOIN page p ON i.logical_id = p.logical_id AND i.item_id = p.item_id
  ORDER BY i.seq DESC";

pub(super) const SELECT_LAST_SEQ_SQL: &str =
    "SELECT COALESCE(MAX(seq), 0) FROM swarm_items WHERE logical_id = $1";

pub(super) const INSERT_INPUT_SQL: &str = "INSERT INTO swarm_inputs
    (logical_id, input_id, fingerprint, state, created_at)
    VALUES ($1, $2, $3, $4, $5)
    ON CONFLICT (logical_id, input_id) DO NOTHING";

pub(super) const SELECT_INPUT_SQL: &str =
    "SELECT logical_id, input_id, fingerprint, state, created_at
    FROM swarm_inputs WHERE logical_id = $1 AND input_id = $2";

/// Receipt delivery-state transition. `state` is the only column a turn
/// outcome changes; the fingerprint and creation time are fixed at acceptance.
pub(super) const UPDATE_INPUT_STATE_SQL: &str =
    "UPDATE swarm_inputs SET state = $3 WHERE logical_id = $1 AND input_id = $2
       AND (state = 'accepted' OR state = $3)";

pub(super) const INSERT_BINDING_SQL: &str = "INSERT INTO swarm_bindings
    (logical_env_id, logical_id, sandbox_id, workspace_path, sandbox_root,
     settings_profile, token_file, last_run_id, last_used_at)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";

pub(super) const UPSERT_BINDING_SQL: &str = "INSERT INTO swarm_bindings
    (logical_env_id, logical_id, sandbox_id, workspace_path, sandbox_root,
     settings_profile, token_file, last_run_id, last_used_at)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (logical_env_id) DO UPDATE SET
        logical_id = excluded.logical_id,
        sandbox_id = excluded.sandbox_id,
        workspace_path = excluded.workspace_path,
        sandbox_root = excluded.sandbox_root,
        settings_profile = excluded.settings_profile,
        token_file = excluded.token_file,
        last_run_id = excluded.last_run_id,
        last_used_at = excluded.last_used_at";

/// Attach an existing environment: only a binding whose sandbox and workspace
/// still match is handed to the new session. 0 rows means "not ours" (the
/// caller reports `NotFound` and changes nothing).
pub(super) const ATTACH_BINDING_SQL: &str = "UPDATE swarm_bindings
    SET logical_id = $2, last_used_at = $6, last_run_id = COALESCE($5, last_run_id)
    WHERE logical_env_id = $1 AND sandbox_id = $3 AND workspace_path = $4";

pub(super) const SELECT_BINDING_SQL: &str =
    "SELECT logical_env_id, logical_id, sandbox_id, workspace_path,
    sandbox_root, settings_profile, token_file, last_run_id, last_used_at
    FROM swarm_bindings WHERE logical_env_id = $1";

/// `GET /v1/agents/environments` keyset page. `$1` is the exclusive id cursor
/// (`''` = none), `$2` is `limit + 1`. The order is over the public environment
/// id, which is unique.
const BINDING_LIST_ASC_SQL_PREFIX: &str =
    "SELECT logical_env_id, logical_id, sandbox_id, workspace_path,
    sandbox_root, settings_profile, token_file, last_run_id, last_used_at
    FROM swarm_bindings b
    WHERE ($1 = '' OR b.logical_env_id > $1)";

const BINDING_LIST_DESC_SQL_PREFIX: &str =
    "SELECT logical_env_id, logical_id, sandbox_id, workspace_path,
    sandbox_root, settings_profile, token_file, last_run_id, last_used_at
    FROM swarm_bindings b
    WHERE ($1 = '' OR b.logical_env_id < $1)";

const BINDING_LIST_ASC_SQL_SUFFIX: &str = " ORDER BY b.logical_env_id ASC LIMIT $2";
const BINDING_LIST_DESC_SQL_SUFFIX: &str = " ORDER BY b.logical_env_id DESC LIMIT $2";

/// Statement for one binding page in the requested order.
#[must_use]
pub(super) fn binding_list_sql(order: ItemOrder) -> String {
    let (prefix, suffix) = match order {
        ItemOrder::Asc => (BINDING_LIST_ASC_SQL_PREFIX, BINDING_LIST_ASC_SQL_SUFFIX),
        ItemOrder::Desc => (BINDING_LIST_DESC_SQL_PREFIX, BINDING_LIST_DESC_SQL_SUFFIX),
    };
    format!("{prefix}{suffix}")
}

/// `sessions.list` with an optional snapshot-identity filter and one metadata
/// predicate per `(key, value)` pair.
///
/// `$1` is the cursor, `$2` the limit, `$3` the exact `agent_id` when the
/// filter is present, and each metadata pair then binds two parameters. The
/// filter is part of the same statement as the keyset/metadata/limit clauses,
/// so a page can never be filtered after pagination. No caller string becomes
/// SQL; `jsonb_each_text` keeps metadata comparisons textual.
pub(super) fn session_list_sql(order: ItemOrder, has_agent: bool, filters: usize) -> String {
    let (prefix, suffix) = match order {
        ItemOrder::Asc => (SESSION_LIST_ASC_PREFIX, SESSION_LIST_ASC_SUFFIX),
        ItemOrder::Desc => (SESSION_LIST_DESC_PREFIX, SESSION_LIST_DESC_SUFFIX),
    };
    let mut sql = String::from(prefix);
    let mut next = 3;
    if has_agent {
        sql.push_str(" AND s.agent_id = $3");
        next = 4;
    }
    for index in 0..filters {
        let key_param = next + index * 2;
        let value_param = key_param + 1;
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM jsonb_each_text(s.metadata_json::jsonb) m(key, value) \
             WHERE m.key = ${key_param} AND m.value = ${value_param})"
        ));
    }
    sql.push_str(suffix);
    sql
}

#[cfg(test)]
#[path = "sql_test.rs"]
mod tests;
