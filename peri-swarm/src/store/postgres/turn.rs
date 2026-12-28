//! Turn, input-receipt and environment-binding halves of [`SwarmStore`].
//!
//! Input receipts are insert-if-absent (`ON CONFLICT DO NOTHING`): the caller
//! compares the stored fingerprint to decide between a replay and a
//! `409 input_conflict`. Turns are upserted so the terminal write replaces the
//! status, times, error and usage while keeping the opening `created_at`.

use serde_json::Value;

use super::budget::{classify, unexpected_row_count, unexplained, within_batch, within_budget};
use super::codec::{
    bind_binding, bind_input, bind_turn, bind_turn_usage, decode_binding, decode_input,
    decode_turn, decode_turn_usage, encode,
};
use super::sql::{
    binding_list_sql, CLAIM_TURN_SQL, CLOSE_OPEN_TURNS_SQL, DELETE_UNREFERENCED_BINDING_SQL,
    ENVIRONMENT_IN_USE_SQL, HAS_OPEN_TURN_SQL, INSERT_INPUT_SQL, LOCK_BINDING_SQL,
    RECORD_TURN_USAGE_SQL, RESERVE_TURN_SQL, SELECT_BINDING_SQL, SELECT_INPUT_SQL,
    SELECT_SESSION_USAGE_TURNS_SQL, SELECT_TURNS_ASC_AFTER_SQL, SELECT_TURNS_ASC_SQL,
    SELECT_TURNS_DESC_AFTER_SQL, SELECT_TURNS_DESC_SQL, SELECT_TURN_SQL,
    SELECT_TURN_USAGE_WINDOW_SQL, UPDATE_INPUT_STATE_SQL, UPSERT_BINDING_SQL, UPSERT_TURN_SQL,
};
use super::{commit, SwarmStateStore};
use crate::domain::{InputState, ItemOrder, TurnStatus, TurnsWindow};
use crate::store::{
    InputPut, StoreError, SwarmBindingRow, SwarmInputRow, SwarmTurnRow, SwarmTurnUsageRow,
    TurnClaim, TurnReservation, MAX_BINDING_PAGE,
};

impl SwarmStateStore {
    pub(super) async fn put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        let affected = within_budget(
            "put_input",
            bind_input(sqlx::query(INSERT_INPUT_SQL), &row).execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(InputPut::Inserted),
            0 => {
                let existing = self
                    .get_input(&row.logical_id, &row.input_id)
                    .await?
                    .ok_or_else(|| {
                        StoreError::Unavailable(
                            "put_input: conflicting input receipt is not readable".to_owned(),
                        )
                    })?;
                Ok(InputPut::Existing(existing))
            }
            other => Err(unexplained("put_input", other)),
        }
    }

    pub(super) async fn get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        let rows = within_budget(
            "get_input",
            sqlx::query(SELECT_INPUT_SQL)
                .bind(logical_id.to_owned())
                .bind(input_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_input(row).map(Some),
            rows => Err(unexpected_row_count("get_input", rows.len())),
        }
    }

    pub(super) async fn put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        let affected = within_budget(
            "put_binding",
            bind_binding(sqlx::query(UPSERT_BINDING_SQL), &row).execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            other => Err(unexplained("put_binding", other)),
        }
    }

    pub(super) async fn get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        let rows = within_budget(
            "get_binding",
            sqlx::query(SELECT_BINDING_SQL)
                .bind(logical_env_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_binding(row).map(Some),
            rows => Err(unexpected_row_count("get_binding", rows.len())),
        }
    }

    pub(super) async fn environment_in_use(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        within_budget(
            "environment_in_use",
            sqlx::query_scalar(ENVIRONMENT_IN_USE_SQL)
                .bind(logical_env_id.to_owned())
                .fetch_one(self.pool()),
        )
        .await
    }

    pub(super) async fn delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        let operation = "delete_binding_if_unreferenced";
        let (transaction, removed) = within_batch(operation, 2, async {
            let mut transaction = self.begin(operation).await?;
            // 与 attach 使用同一把行锁。等待 attach 后，下一条语句的
            // READ COMMITTED 快照才能看到它刚写入的 session。
            let binding = sqlx::query_scalar::<_, i32>(LOCK_BINDING_SQL)
                .bind(logical_env_id.to_owned())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| classify(operation, error))?;
            if binding.is_none() {
                return Ok((transaction, false));
            }
            let removed = sqlx::query(DELETE_UNREFERENCED_BINDING_SQL)
                .bind(logical_env_id.to_owned())
                .execute(&mut *transaction)
                .await
                .map_err(|error| classify(operation, error))?
                .rows_affected();
            Ok((transaction, removed == 1))
        })
        .await?;
        commit(operation, transaction).await?;
        Ok(removed)
    }

    pub(super) async fn list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        // The caller derives `has_more` from one extra row; the public page
        // bound is still `MAX_BINDING_PAGE`.
        let limit = limit.clamp(1, MAX_BINDING_PAGE).saturating_add(1);
        let statement = binding_list_sql(order);
        let rows = within_budget(
            "list_bindings",
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .bind(after.unwrap_or_default().to_owned())
                .bind(i64::from(limit))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_binding).collect()
    }

    pub(super) async fn upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        let affected = within_budget(
            "upsert_turn",
            bind_turn(sqlx::query(UPSERT_TURN_SQL), &row)?.execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(crate::store::turn_regression()),
            other => Err(unexplained("upsert_turn", other)),
        }
    }

    pub(super) async fn reserve_turn(
        &self,
        row: SwarmTurnRow,
    ) -> Result<TurnReservation, StoreError> {
        let affected = within_budget(
            "reserve_turn",
            bind_turn(sqlx::query(RESERVE_TURN_SQL), &row)?.execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(TurnReservation::Inserted),
            0 => {
                let existing = self
                    .get_turn(&row.logical_id, &row.turn_id)
                    .await?
                    .ok_or_else(|| {
                        StoreError::Unavailable(
                            "reserve_turn: conflicting reservation is not readable".to_owned(),
                        )
                    })?;
                Ok(TurnReservation::Existing(existing.status))
            }
            other => Err(unexplained("reserve_turn", other)),
        }
    }

    pub(super) async fn claim_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
        started_at: i64,
    ) -> Result<TurnClaim, StoreError> {
        let affected = within_budget(
            "claim_turn",
            sqlx::query(CLAIM_TURN_SQL)
                .bind(logical_id.to_owned())
                .bind(turn_id.to_owned())
                .bind(started_at)
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(TurnClaim::Claimed),
            0 => match self.get_turn(logical_id, turn_id).await? {
                None => Ok(TurnClaim::Missing),
                Some(row) if row.status == TurnStatus::Queued => Err(StoreError::Unavailable(
                    "claim_turn: the queued row was not claimed by its conditional update"
                        .to_owned(),
                )),
                Some(row) if row.status.is_open() => Ok(TurnClaim::AlreadyRunning),
                Some(row) => Ok(TurnClaim::Finished(row.status)),
            },
            other => Err(unexplained("claim_turn", other)),
        }
    }

    pub(super) async fn record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &Value,
    ) -> Result<(), StoreError> {
        let affected = within_budget(
            "record_turn_usage",
            bind_turn_usage(
                sqlx::query(RECORD_TURN_USAGE_SQL),
                logical_id,
                turn_id,
                created_at,
                started_at,
                usage,
            )?
            .execute(self.pool()),
        )
        .await?
        .rows_affected();
        // Zero rows means the turn is already terminal and kept its own usage;
        // that is the documented no-op, not a lost write.
        match affected {
            0 | 1 => Ok(()),
            other => Err(unexplained("record_turn_usage", other)),
        }
    }

    pub(super) async fn get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        let rows = within_budget(
            "get_turn",
            sqlx::query(SELECT_TURN_SQL)
                .bind(logical_id.to_owned())
                .bind(turn_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_turn(row).map(Some),
            rows => Err(unexpected_row_count("get_turn", rows.len())),
        }
    }

    pub(super) async fn set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        let affected = within_budget(
            "set_input_state",
            sqlx::query(UPDATE_INPUT_STATE_SQL)
                .bind(logical_id.to_owned())
                .bind(input_id.to_owned())
                .bind(state.as_str())
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            0 | 1 => Ok(affected == 1),
            other => Err(unexplained("set_input_state", other)),
        }
    }

    pub(super) async fn turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        // The service rejects an unknown cursor; a missing row here simply
        // selects nothing.
        let after = match window.after.as_deref() {
            Some(after) => self.get_turn(logical_id, after).await?,
            None => None,
        };
        let probe = i64::from(window.limit.saturating_add(1));
        let rows = match (window.order, after) {
            (ItemOrder::Asc, Some(after)) => {
                within_budget(
                    "turn_page",
                    sqlx::query(SELECT_TURNS_ASC_AFTER_SQL)
                        .bind(logical_id.to_owned())
                        .bind(after.created_at)
                        .bind(after.turn_id)
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Asc, None) => {
                within_budget(
                    "turn_page",
                    sqlx::query(SELECT_TURNS_ASC_SQL)
                        .bind(logical_id.to_owned())
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Desc, Some(after)) => {
                within_budget(
                    "turn_page",
                    sqlx::query(SELECT_TURNS_DESC_AFTER_SQL)
                        .bind(logical_id.to_owned())
                        .bind(after.created_at)
                        .bind(after.turn_id)
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Desc, None) => {
                within_budget(
                    "turn_page",
                    sqlx::query(SELECT_TURNS_DESC_SQL)
                        .bind(logical_id.to_owned())
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
        };
        rows.iter().map(decode_turn).collect()
    }

    pub(super) async fn session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        let rows = within_budget(
            "session_usage_turns",
            sqlx::query(SELECT_SESSION_USAGE_TURNS_SQL)
                .bind(logical_id.to_owned())
                .bind(i64::from(limit))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_turn_usage).collect()
    }

    pub(super) async fn turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        let rows = within_budget(
            "turn_usage_window",
            sqlx::query(SELECT_TURN_USAGE_WINDOW_SQL)
                .bind(start_at)
                .bind(end_at)
                .bind(i64::from(limit))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_turn_usage).collect()
    }

    pub(super) async fn transition_turns(
        &self,
        logical_id: &str,
        turn_id: Option<&str>,
        transition: crate::store::TurnTransition,
    ) -> Result<u64, StoreError> {
        let (from, to, completed_at, error) = transition.parts();
        let error = error.map(|value| encode(value, "turn error")).transpose()?;
        let result = within_budget(
            "transition_turns",
            sqlx::query(super::sql::TRANSITION_TURNS_SQL)
                .bind(logical_id.to_owned())
                .bind(turn_id.map(str::to_owned))
                .bind(from.as_str())
                .bind(to.as_str())
                .bind(completed_at)
                .bind(error)
                .execute(self.pool()),
        )
        .await?;
        Ok(result.rows_affected())
    }

    pub(super) async fn close_open_turns(
        &self,
        logical_id: &str,
        status: TurnStatus,
        completed_at: i64,
        error: Option<serde_json::Value>,
    ) -> Result<u64, StoreError> {
        crate::store::require_terminal_status(status)?;
        let error = match error {
            Some(error) => Some(encode(&error, "turn error")?),
            None => None,
        };
        let affected = within_budget(
            "close_open_turns",
            sqlx::query(CLOSE_OPEN_TURNS_SQL)
                .bind(logical_id.to_owned())
                .bind(status.as_str())
                .bind(completed_at)
                .bind(error)
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        Ok(affected)
    }

    pub(super) async fn latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        let rows = within_budget(
            "latest_failed_turn",
            sqlx::query(super::sql::SELECT_LATEST_FAILED_TURN_SQL)
                .bind(logical_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_turn(row).map(Some),
            rows => Err(unexpected_row_count("latest_failed_turn", rows.len())),
        }
    }

    pub(super) async fn has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        let open: bool = within_budget(
            "has_open_turn",
            sqlx::query_scalar(HAS_OPEN_TURN_SQL)
                .bind(logical_id.to_owned())
                .fetch_one(self.pool()),
        )
        .await?;
        Ok(open)
    }
}
