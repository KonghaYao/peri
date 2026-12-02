//! Session-agent invariants shared by the in-memory write paths.
//!
//! PostgreSQL's v4 CHECKs require `agent_id` to hold 1..=64 characters
//! (`char_length` semantics) and `agent_id = 'root'` to carry a null
//! `agent_json.name`; the fake store must refuse the same combinations before
//! writing any row.

use super::{StoreError, SwarmSessionRow};

/// Longest accepted `agent_id`, matching the v4 `char_length(agent_id)<=64`
/// CHECK.
const MAX_AGENT_ID_CHARS: usize = 64;

/// Refuse a session row the v4 CHECK constraints would reject, with the store
/// error class a PostgreSQL CHECK violation maps to.
pub(super) fn validate(row: &SwarmSessionRow) -> Result<(), StoreError> {
    // `char_length` counts characters, not UTF-8 bytes.
    let length = row.agent_id.chars().count();
    if !(1..=MAX_AGENT_ID_CHARS).contains(&length) {
        return Err(StoreError::Unavailable(format!(
            "swarm session row rejected by the agent_id CHECK: the saved-agent identity must be \
             1..={MAX_AGENT_ID_CHARS} characters (got {length})"
        )));
    }
    if row.agent_id == crate::domain::SESSION_AGENT_ROOT_ID && row.agent.name.is_some() {
        return Err(StoreError::Unavailable(
            "swarm session row rejected by the agent_json CHECK: the root session requires a \
             null name"
                .to_owned(),
        ));
    }
    Ok(())
}
