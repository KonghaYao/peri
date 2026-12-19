//! Deterministic store failures. A fault is consumed by exactly one caller,
//! even when tests run multiple workers against the same store.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::PoisonError;

use serde_json::Value;

use super::{
    MemorySwarmStore, StoreError, SwarmBindingRow, SwarmItemRow, SwarmSessionRow, TurnStatus,
};

fn consume(counter: &AtomicUsize, reason: &'static str) -> Result<(), StoreError> {
    match counter.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)) {
        Ok(_) => Err(StoreError::Unavailable(reason.to_owned())),
        Err(_) => Ok(()),
    }
}

impl MemorySwarmStore {
    /// Test-only: report the session artifacts port as not assembled.
    pub(crate) fn detach_artifacts_port(&self) {
        self.artifacts_port_missing.store(true, Ordering::SeqCst);
    }

    /// Test-only: make the next `count` approval settlement appends fail.
    pub(crate) fn fail_next_settlement_appends(&self, count: usize) {
        self.settlement_failures.store(count, Ordering::SeqCst);
    }

    /// Test-only: make the next `count` item batches fail before any write.
    pub(crate) fn fail_next_appends(&self, count: usize) {
        self.append_failures.store(count, Ordering::SeqCst);
    }

    /// Test-only: make the next `count` terminal turn writes fail before the row
    /// is touched. Opening writes (queued/in_progress) still succeed, so a test
    /// can fail only the close and then let a later read reconcile it (#732).
    pub(crate) fn fail_next_terminal_writes(&self, count: usize) {
        self.terminal_write_failures.store(count, Ordering::SeqCst);
    }

    /// Test-only: make the next `count` `queued` reservations fail before the
    /// row is touched. The input receipt is written first, so the failed receipt
    /// can be replayed and the store keeps serving the next (new-key) input.
    pub(crate) fn fail_next_turn_reservations(&self, count: usize) {
        self.turn_reservation_failures
            .store(count, Ordering::SeqCst);
    }

    /// Commit the next reservation but lose its acknowledgement.
    pub(crate) fn lose_next_reservation_reply(&self) {
        self.lost_reservation_replies.store(1, Ordering::SeqCst);
    }

    pub(super) fn check_reservation_reply(&self) -> Result<(), StoreError> {
        consume(
            &self.lost_reservation_replies,
            "injected lost reservation reply",
        )
    }

    pub(crate) fn fail_next_binding_write(&self) {
        self.binding_write_failure.store(true, Ordering::SeqCst);
    }

    /// Test-only: persist the next hosted create, then return an error, as when
    /// the COMMIT lands but the response is lost.
    pub(crate) fn fail_next_binding_write_after_commit(&self) {
        self.binding_write_after_commit
            .store(true, Ordering::SeqCst);
    }

    /// Test-only: make the next hosted create fail with a deterministic
    /// conflict before any row is written.
    pub(crate) fn fail_next_binding_write_with_conflict(&self) {
        self.binding_write_conflict.store(true, Ordering::SeqCst);
    }

    /// Test-only: make the next hosted create persist this other session's row
    /// and binding, then fail — the identity race winner's state.
    pub(crate) fn fail_next_binding_write_with_foreign_commit(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
    ) {
        *self
            .foreign_commit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((row, binding));
    }

    /// Test-only: let the next `skips` session reads succeed, then fail every
    /// read (used to exercise an unreadable post-failure recheck).
    pub(crate) fn fail_session_reads_after(&self, skips: usize) {
        *self
            .session_read_fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(skips);
    }

    /// Test-only: re-insert this session row and binding immediately after the
    /// next session delete, modelling a same-id replacement create racing the
    /// deletion.
    pub(crate) fn replace_session_after_next_delete(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
    ) {
        *self
            .replacement_after_delete
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((row, binding));
    }

    pub(super) fn check_session_read(&self) -> Result<(), StoreError> {
        let mut fault = self
            .session_read_fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match *fault {
            Some(0) => Err(StoreError::Unavailable(
                "injected session read failure".to_owned(),
            )),
            Some(skips) => {
                *fault = Some(skips - 1);
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub(super) fn check_turn_write(&self, status: TurnStatus) -> Result<(), StoreError> {
        if status == TurnStatus::Queued {
            consume(
                &self.turn_reservation_failures,
                "injected turn reservation failure",
            )
        } else if status.is_open() {
            Ok(())
        } else {
            consume(
                &self.terminal_write_failures,
                "injected terminal turn write failure",
            )
        }
    }

    pub(super) fn check_append(
        &self,
        rows: &[SwarmItemRow],
        batch: bool,
    ) -> Result<(), StoreError> {
        if batch {
            consume(&self.append_failures, "injected append failure")?;
        }
        if rows
            .iter()
            .any(|row| row.payload.get("state").and_then(Value::as_str) == Some("settled"))
        {
            consume(
                &self.settlement_failures,
                "injected approval settlement append failure",
            )?;
        }
        Ok(())
    }

    pub(super) fn check_binding_write(&self) -> Result<(), StoreError> {
        if self.binding_write_failure.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Unavailable(
                "injected binding write failure".into(),
            ));
        }
        Ok(())
    }
}
