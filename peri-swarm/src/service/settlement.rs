use serde_json::json;

use crate::domain::{SessionState, SwarmError};
use crate::store::{
    store_failure, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, TurnTransition,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TurnSettlement {
    Interrupted,
    HostExited,
}

impl TurnSettlement {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Interrupted => "the turn was interrupted before it reached a terminal",
            Self::HostExited => "the host exited before the turn reached a terminal",
        }
    }
}

/// 仅在调用者证明宿主已失去执行权时使用。已启动的 Turn 等待恢复，不伪造失败终态。
pub(crate) async fn settle_lost_turn_rows(
    store: &dyn SwarmStore,
    logical_id: &str,
    turn_id: Option<&str>,
    cause: TurnSettlement,
) -> Result<u64, SwarmError> {
    let closed = store
        .swarm_transition_turns(
            logical_id,
            turn_id,
            TurnTransition::FailQueued {
                completed_at: crate::domain::official::unix_now(),
                error: json!({ "code": "internal_error", "message": cause.message() }),
            },
        )
        .await
        .map_err(|error| store_failure("fail_queued_turns", error))?;
    store
        .swarm_transition_turns(logical_id, turn_id, TurnTransition::Wait)
        .await
        .map_err(|error| store_failure("mark_open_turns_waiting", error))?;
    Ok(closed)
}

pub(crate) async fn settle_ownerless_turns(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
    cause: TurnSettlement,
    force_idle: bool,
) -> Result<u64, SwarmError> {
    let closed = settle_lost_turn_rows(store, &row.logical_id, None, cause).await?;
    if force_idle || row.state == SessionState::Running {
        let last_item_seq = store
            .swarm_last_seq(&row.logical_id)
            .await
            .map_err(|error| store_failure("last_seq", error))?;
        store
            .swarm_update_session(SwarmSessionUpdate {
                logical_id: row.logical_id.clone(),
                state: SessionState::Idle,
                last_item_seq,
                last_activity_at: peri_time::now_utc_rfc3339(),
            })
            .await
            .map_err(|error| store_failure("update_session", error))?;
    }
    Ok(closed)
}
