//! The file belongs exclusively to Peri Board. Never adopt another application's
//! SQLite file or repair a missing table by silently recreating an empty one.
use crate::domain::{invalid, Result};
use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior};
use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

const APPLICATION_ID: i32 = 0x5045_5242; // PERB
const FORMAT: i32 = 1;
const WAIT: Duration = Duration::from_secs(5);
const SCHEMA: &str = "
CREATE TABLE boards (
    board_id TEXT PRIMARY KEY,
    owner_id TEXT, generation INTEGER NOT NULL DEFAULT 0 CHECK(generation>=0),
    expires_ms INTEGER,
    CHECK ((owner_id IS NULL) = (expires_ms IS NULL))
) STRICT;
CREATE TABLE board_state (
    board_id TEXT PRIMARY KEY REFERENCES boards ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision>=0), body BLOB NOT NULL
) STRICT;
CREATE TABLE board_events (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK(seq>0), body BLOB NOT NULL,
    PRIMARY KEY (board_id, seq)
) STRICT;";

fn private_file(path: &Path) -> Result<()> {
    // Create with private permissions from the first byte, including on hosts
    // with permissive umasks. Never follow links or chmod an unrelated file.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(invalid("Board database must be a regular file, not a link"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err(invalid(
                "Board database must be private and have no hard links",
            ));
        }
    }
    Ok(())
}

fn initialize(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let app: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (app, version) {
        (0, 0) => {
            let empty: bool =
                tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })?;
            if !empty {
                return Err(invalid(
                    "refusing to initialize an unrelated SQLite database",
                ));
            }
            tx.execute_batch(SCHEMA)?;
            tx.execute_batch(crate::domain::SCHEMA)?;
            tx.execute_batch(crate::factory::SCHEMA)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", FORMAT)?;
        }
        (APPLICATION_ID, FORMAT) => {
            let complete: bool = tx.query_row(
                "SELECT (SELECT count(*) FROM pragma_table_list
                 WHERE schema='main' AND type='table' AND strict=1 AND name IN
                 ('boards','board_state','board_events','peri_plan','peri_attempt',
                  'peri_result','peri_feed','peri_member','peri_delivery'))=9
                 AND EXISTS (SELECT 1 FROM pragma_index_list('peri_attempt')
                    WHERE name='peri_live_attempt' AND [unique]=1 AND partial=1)",
                [],
                |r| r.get(0),
            )?;
            if !complete {
                return Err(invalid("incomplete Peri Board database schema"));
            }
        }
        _ => return Err(invalid("unsupported Peri Board database format")),
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn open(path: &Path) -> Result<Connection> {
    // SQLITE_OPEN_NOFOLLOW also rejects paths whose parent contains a symlink
    // (for example macOS /var/folders). Resolve the parent and keep the file
    // name so private_file still verifies the final component is not a link.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| invalid("Board database requires a file path"))?;
    let path = fs::canonicalize(parent)?.join(name);
    private_file(&path)?;
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(WAIT)?;
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
    initialize(&mut db)?;
    // journal_mode persists, so only enable it after validating the file.
    // Another opener may be finishing initialization. SQLite can skip the
    // busy handler when upgrading to WAL; only retry this idempotent pragma.
    let start = Instant::now();
    let mode: String = loop {
        match db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)) {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && start.elapsed() < WAIT =>
            {
                std::thread::sleep(Duration::from_millis(20))
            }
            result => break result?,
        }
    };
    if mode != "wal" {
        return Err(invalid("Board database requires SQLite WAL mode"));
    }
    Ok(db)
}
