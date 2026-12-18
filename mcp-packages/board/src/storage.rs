//! One connection per active project in the user's shared SQLite database.
//! SDK writes, host-only commits and background work all pass the same fence.
mod database;

use crate::domain::{invalid, Result};
use rs_board::{core::Result as BoardResult, Backend, BoardError, BoardTx, ChangeSet, StoredBoard};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use uuid::Uuid;

pub(crate) const RENEW_INTERVAL: Duration = Duration::from_secs(10);
const LEASE_MS: i64 = 45_000;

#[derive(Clone, Copy)]
pub(crate) struct PeriTx<'a> {
    pub(crate) db: &'a Connection,
    pub(crate) board_id: &'a str,
}

struct BoardRows<'a>(PeriTx<'a>);

struct Binding {
    db: Mutex<Option<Connection>>,
    board_id: String,
    owner_id: String,
    generation: u64,
}

pub(crate) struct PeriSqliteBackend(Arc<Binding>);

/// A renewal loop cannot keep the project or its database connection alive.
#[derive(Clone)]
pub(crate) struct Owner(Weak<Binding>);

fn lost() -> BoardError {
    BoardError::new(
        409,
        "board_owner_lost",
        "project Board ownership expired or was replaced",
    )
}

fn sql(error: rusqlite::Error) -> BoardError {
    BoardError::new(500, "board_storage", error.to_string())
}

impl PeriSqliteBackend {
    pub(crate) fn open(path: &Path, board_id: &str) -> Result<Self> {
        let mut db = database::open(path)?;
        let owner_id = Uuid::new_v4().to_string();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let fresh = tx.execute(
            "INSERT INTO boards(board_id) VALUES(?1) ON CONFLICT(board_id) DO NOTHING",
            [board_id],
        )?;
        if fresh == 1 {
            tx.execute(
                "INSERT INTO board_state(board_id,revision,body) VALUES(?1,0,?2)",
                params![board_id, StoredBoard::default().snapshot],
            )?;
            tx.execute("INSERT INTO peri_feed(board_id) VALUES(?1)", [board_id])?;
        } else {
            // Missing state is corruption. Recreating it would discard history.
            tx.query_row(
                "SELECT 1 FROM board_state JOIN peri_feed USING(board_id) WHERE board_id=?1",
                [board_id],
                |_| Ok(()),
            )?;
        }
        // Read the clock *after* obtaining the SQLite write lock. Reusing a
        // timestamp sampled before waiting would let an expired owner renew.
        let generation = tx
            .query_row(
                "UPDATE boards SET owner_id=?2, generation=generation+1,
                    expires_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)+?3
             WHERE board_id=?1 AND (owner_id IS NULL OR expires_ms<=unixepoch('subsec')*1000)
             RETURNING generation",
                params![board_id, owner_id, LEASE_MS],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| invalid("project Board has an active owner in another host"))?;
        tx.commit()?;
        Ok(Self(Arc::new(Binding {
            db: Mutex::new(Some(db)),
            board_id: board_id.to_owned(),
            owner_id,
            generation,
        })))
    }

    pub(crate) fn owner(&self) -> Owner {
        Owner(Arc::downgrade(&self.0))
    }
}

impl Binding {
    fn check(&self, db: &Connection) -> BoardResult<()> {
        db.query_row(
            "SELECT 1 FROM boards WHERE board_id=?1 AND owner_id=?2 AND generation=?3
             AND expires_ms>unixepoch('subsec')*1000",
            params![self.board_id, self.owner_id, self.generation],
            |_| Ok(()),
        )
        .optional()
        .map_err(sql)?
        .ok_or_else(lost)
    }

    fn release(&self) -> Result<()> {
        let mut guard = self
            .db
            .lock()
            .map_err(|_| invalid("Board connection poisoned"))?;
        if let Some(db) = guard.as_ref() {
            // If takeover already happened this deliberately affects zero rows.
            db.execute(
                "UPDATE boards SET owner_id=NULL, expires_ms=NULL
                 WHERE board_id=?1 AND owner_id=?2 AND generation=?3",
                params![self.board_id, self.owner_id, self.generation],
            )?;
            *guard = None;
        }
        Ok(())
    }
}

impl Owner {
    pub(crate) fn renew(&self) -> Result<()> {
        let binding = self.0.upgrade().ok_or_else(lost)?;
        let mut guard = binding
            .db
            .lock()
            .map_err(|_| invalid("Board connection poisoned"))?;
        let db = guard.as_mut().ok_or_else(lost)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE boards SET expires_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)+?4
             WHERE board_id=?1 AND owner_id=?2 AND generation=?3
               AND expires_ms>unixepoch('subsec')*1000",
            params![
                binding.board_id,
                binding.owner_id,
                binding.generation,
                LEASE_MS
            ],
        )?;
        if changed != 1 {
            return Err(lost().into());
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn release(&self) -> Result<()> {
        if let Some(binding) = self.0.upgrade() {
            binding.release()?;
        }
        Ok(())
    }
}

impl Drop for PeriSqliteBackend {
    fn drop(&mut self) {
        // Normal shutdown has already closed the connection. Abandoned handles
        // get best-effort release; even a crashed process loses the lease.
        if self.0.db.try_lock().is_ok_and(|db| db.is_none()) {
            return;
        }
        let binding = Arc::clone(&self.0);
        let release = move || {
            if let Err(error) = binding.release() {
                tracing::warn!(%error, board_id = %binding.board_id, "failed to release Board owner");
            }
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(release);
        } else {
            release();
        }
    }
}

impl Backend for PeriSqliteBackend {
    type Host<'tx> = PeriTx<'tx>;

    fn transaction<T>(
        &mut self,
        run: impl for<'tx> FnOnce(&'tx mut dyn BoardTx, Self::Host<'tx>) -> BoardResult<T>,
    ) -> BoardResult<T> {
        let binding = &self.0;
        let mut guard = binding
            .db
            .lock()
            .map_err(|_| BoardError::new(500, "board_storage", "Board connection poisoned"))?;
        let db = guard.as_mut().ok_or_else(lost)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        binding.check(&tx)?;
        let host = PeriTx {
            db: &tx,
            board_id: &binding.board_id,
        };
        let result = run(&mut BoardRows(host), host)?;
        // Also fence a handler paused past expiry while holding the write lock.
        binding.check(&tx)?;
        tx.commit()
            .map_err(|e| BoardError::new(500, "commit_failed", e.to_string()))?;
        Ok(result)
    }
}

impl BoardTx for BoardRows<'_> {
    fn revision(&mut self) -> BoardResult<u64> {
        self.0
            .db
            .query_row(
                "SELECT revision FROM board_state WHERE board_id=?1",
                [self.0.board_id],
                |r| r.get(0),
            )
            .map_err(sql)
    }

    fn load(&mut self) -> BoardResult<StoredBoard> {
        let PeriTx { db, board_id } = self.0;
        let snapshot = db
            .query_row(
                "SELECT body FROM board_state WHERE board_id=?1",
                [board_id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        let mut query = db
            .prepare("SELECT seq,body FROM board_events WHERE board_id=?1 ORDER BY seq")
            .map_err(sql)?;
        let events = query
            .query_map([board_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql)?;
        Ok(StoredBoard { snapshot, events })
    }

    fn stage(&mut self, expected: u64, changes: ChangeSet) -> BoardResult<u64> {
        let PeriTx { db, board_id } = self.0;
        let changed = db.execute(
            "UPDATE board_state SET revision=revision+1, body=?3 WHERE board_id=?1 AND revision=?2",
            params![board_id, expected, changes.snapshot],
        ).map_err(sql)?;
        if changed != 1 {
            return Err(BoardError::new(
                409,
                "revision_conflict",
                "Board revision changed",
            ));
        }
        let mut insert = db
            .prepare("INSERT INTO board_events(board_id,seq,body) VALUES(?1,?2,?3)")
            .map_err(sql)?;
        for (seq, event) in changes.events {
            insert.execute(params![board_id, seq, event]).map_err(sql)?;
        }
        Ok(expected + 1)
    }
}

#[cfg(test)]
#[path = "storage/storage_test.rs"]
mod tests;
