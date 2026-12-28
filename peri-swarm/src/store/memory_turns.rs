use super::{MemoryState, SwarmSessionRow, SwarmTurnRow, SwarmTurnUsageRow};
use crate::store::TurnTransition;

pub(super) fn transition_turns(
    state: &mut MemoryState,
    logical_id: &str,
    turn_id: Option<&str>,
    transition: &TurnTransition,
) -> u64 {
    let (from, to, completed_at, error) = transition.parts();
    let Some(turns) = state.turns.get_mut(logical_id) else {
        return 0;
    };
    let mut count = 0;
    for row in turns.values_mut() {
        if row.status == from && turn_id.is_none_or(|id| row.turn_id == id) {
            row.status = to;
            row.completed_at = completed_at;
            row.error = error.cloned();
            count += 1;
        }
    }
    count
}

/// 与 PostgreSQL 的会话 join 投影保持一致。
pub(super) fn usage_row(row: &SwarmTurnRow, session: &SwarmSessionRow) -> SwarmTurnUsageRow {
    SwarmTurnUsageRow {
        logical_id: row.logical_id.clone(),
        turn_id: row.turn_id.clone(),
        created_at: row.created_at,
        usage: row.usage.clone(),
        model: session.model.clone(),
        last_active_at: session.last_activity_at.clone(),
    }
}
