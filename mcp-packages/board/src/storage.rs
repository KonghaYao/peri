//! One connection per active project in the user's shared SQLite database.
//! SDK writes, host-only commits and background work all pass the same connection lock.
mod database;

use crate::domain::{invalid, Result};
use rs_board::{core::Result as BoardResult, Backend, BoardError, BoardTx, ChangeSet, StoredBoard};
use rusqlite::{params, Connection, TransactionBehavior};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const BUSY_RETRIES: u32 = 3;
const BUSY_BACKOFF: Duration = Duration::from_millis(25);

#[derive(Clone, Copy)]
pub(crate) struct PeriTx<'a> {
    pub(crate) db: &'a Connection,
    pub(crate) board_id: &'a str,
}

struct BoardRows<'a>(PeriTx<'a>);

struct Binding {
    db: Mutex<Connection>,
    board_id: String,
}

#[derive(Clone)]
pub(crate) struct PeriSqliteBackend(Arc<Binding>);

fn sql(error: rusqlite::Error) -> BoardError {
    BoardError::new(500, "board_storage", error.to_string())
}

fn busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn busy_error() -> BoardError {
    BoardError::new(
        503,
        "board_busy",
        "Board database is busy; retry with the same request, claim or delivery ID",
    )
}

impl PeriSqliteBackend {
    pub(crate) fn open(path: &Path, board_id: &str) -> Result<Self> {
        let mut db = database::open(path)?;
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
        tx.commit()?;
        Ok(Self(Arc::new(Binding {
            db: Mutex::new(db),
            board_id: board_id.to_owned(),
        })))
    }

    /// SQLite's per-connection change counter. It changes only when another
    /// connection commits, so it is safe to use as an invalidation signal and
    /// never as a replacement for board revisions or CAS checks.
    pub(crate) fn data_version(&self) -> Result<i64> {
        let db = self
            .0
            .db
            .lock()
            .map_err(|_| invalid("Board connection poisoned"))?;
        Ok(db.pragma_query_value(None, "data_version", |row| row.get(0))?)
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
        let db = &mut *guard;
        // Only acquiring the write transaction is retried. Once the callback
        // runs, a busy or failed commit is never replayed because it may have
        // crossed work with side effects; callers retry by their request,
        // claim or delivery ID after reading durable state.
        let mut retries = 0;
        let tx = loop {
            match db.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => break tx,
                Err(error) if busy(&error) && retries < BUSY_RETRIES => {
                    retries += 1;
                    std::thread::sleep(BUSY_BACKOFF * retries);
                }
                Err(error) if busy(&error) => return Err(busy_error()),
                Err(error) => return Err(sql(error)),
            }
        };
        let host = PeriTx {
            db: &tx,
            board_id: &binding.board_id,
        };
        let result = run(&mut BoardRows(host), host)?;
        tx.commit().map_err(|error| {
            if busy(&error) {
                busy_error()
            } else {
                BoardError::new(500, "commit_failed", error.to_string())
            }
        })?;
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
