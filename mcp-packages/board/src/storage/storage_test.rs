use super::*;
use rs_board::{core::Request, EmbeddedBoard};
use serde_json::json;
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn post(board: &EmbeddedBoard<PeriSqliteBackend>, text: &str) {
    let request = Request::new("POST", "/messages")
        .as_user(crate::domain::PRINCIPAL, None)
        .with_body(json!({"channel":"work","text":text}));
    board
        .transact(|commands, host| {
            commands.execute(&request)?;
            host.db
                .execute(
                    "INSERT INTO peri_delivery(board_id,session_id,delivery_id,state)
             VALUES(?1,'session','shared','acked')",
                    [host.board_id],
                )
                .map_err(sql)?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn projects_share_one_file_with_independent_sdk_state_events_and_receipts() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let scopes = [("a", "alpha"), ("b", "beta")];
    let boards =
        scopes.map(|(id, _)| EmbeddedBoard::new(PeriSqliteBackend::open(&path, id).unwrap()));
    std::thread::scope(|scope| {
        for (board, (_, text)) in boards.iter().zip(scopes) {
            scope.spawn(move || post(board, text));
        }
    });
    drop(boards);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    for (id, text) in scopes {
        let mut backend = PeriSqliteBackend::open(&path, id).unwrap();
        backend
            .transaction(|rows, host| {
                assert_eq!(rows.revision()?, 1);
                let data = rows.load()?;
                assert!(!data.events.is_empty());
                assert_eq!(data.events[0].0, 1);
                assert!(data
                    .events
                    .iter()
                    .any(|(_, event)| String::from_utf8_lossy(event).contains(text)));
                let count: u64 = host
                    .db
                    .query_row(
                        "SELECT count(*) FROM peri_delivery
                         WHERE board_id=?1 AND delivery_id='shared'",
                        [id],
                        |row| row.get(0),
                    )
                    .map_err(sql)?;
                assert_eq!(count, 1);
                Ok(())
            })
            .unwrap();
        let board = EmbeddedBoard::new(backend);
        let read =
            Request::new("GET", "/messages?channel=work").as_user(crate::domain::PRINCIPAL, None);
        let response = board
            .transact(|commands, _| commands.execute(&read))
            .unwrap();
        assert_eq!(response["messages"].as_array().unwrap().len(), 1);
        assert_eq!(response["messages"][0]["text"], text);
    }
}

#[test]
fn concurrent_first_bind_initializes_one_database_and_preserves_host_only_writes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for index in 0..8 {
            let barrier = &barrier;
            let path = &path;
            scope.spawn(move || {
                barrier.wait();
                let mut backend = PeriSqliteBackend::open(path, &index.to_string()).unwrap();
                backend
                    .transaction(|_, host| {
                        host.db
                            .execute(
                                "UPDATE peri_feed SET generation=10 WHERE board_id=?1",
                                [host.board_id],
                            )
                            .map_err(sql)?;
                        Ok(())
                    })
                    .unwrap();
            });
        }
    });
    let db = Connection::open(&path).unwrap();
    let count: u64 = db
        .query_row(
            "SELECT count(*) FROM boards JOIN board_state USING(board_id)
         JOIN peri_feed USING(board_id)
         WHERE revision=0 AND peri_feed.generation=10",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 8);
    let app: i32 = db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .unwrap();
    let version: i32 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!((app, version), (0x5045_5242, 2));
    super::database::validate(&db, false).unwrap();
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('boards') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(columns, ["board_id"]);
    assert!(!super::database::backup_location(&path).exists());
}

#[test]
fn project_connections_share_one_board_without_owner_leases() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut first = PeriSqliteBackend::open(&path, "one").unwrap();
    let mut second = PeriSqliteBackend::open(&path, "one").unwrap();
    first
        .transaction(|_, host| {
            host.db
                .execute(
                    "UPDATE peri_feed SET generation=1 WHERE board_id=?1",
                    [host.board_id],
                )
                .map_err(sql)?;
            Ok(())
        })
        .unwrap();
    second
        .transaction(|rows, host| {
            assert_eq!(rows.revision()?, 0);
            let generation: u64 = host
                .db
                .query_row(
                    "SELECT generation FROM peri_feed WHERE board_id=?1",
                    [host.board_id],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            assert_eq!(generation, 1);
            Ok(())
        })
        .unwrap();
    let db = Connection::open(&path).unwrap();
    let board_id: String = db
        .query_row(
            "SELECT board_id FROM boards WHERE board_id='one'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(board_id, "one");
    let generation: u64 = db
        .query_row(
            "SELECT generation FROM peri_feed WHERE board_id='one'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(generation, 1);
    super::database::validate(&db, false).unwrap();
}

#[test]
fn busy_lock_retries_are_bounded_and_run_the_callback_once() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut backend = PeriSqliteBackend::open(&path, "one").unwrap();
    backend
        .0
        .db
        .lock()
        .unwrap()
        .busy_timeout(Duration::ZERO)
        .unwrap();
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        other.execute_batch("COMMIT").unwrap();
    });
    let calls = AtomicUsize::new(0);
    let revision = backend
        .transaction(|rows, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            rows.revision()
        })
        .unwrap();
    assert_eq!(revision, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.join().unwrap();
}

#[test]
fn exhausted_busy_lock_returns_a_distinct_error_without_running_the_callback() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut backend = PeriSqliteBackend::open(&path, "one").unwrap();
    backend
        .0
        .db
        .lock()
        .unwrap()
        .busy_timeout(Duration::ZERO)
        .unwrap();
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    let error = backend
        .transaction::<()>(|_, _| panic!("busy callback must not run"))
        .unwrap_err();
    assert_eq!(error.code, "board_busy");
    assert_ne!(error.code, "board_storage");
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert!(started.elapsed() < Duration::from_secs(5));
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(backend.transaction(|rows, _| rows.revision()).unwrap(), 0);
}

#[test]
fn data_version_detects_only_other_connection_commits() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut first = PeriSqliteBackend::open(&path, "one").unwrap();
    let mut second = PeriSqliteBackend::open(&path, "one").unwrap();
    let first_before = first.data_version().unwrap();
    let second_before = second.data_version().unwrap();
    second
        .transaction(|_, host| {
            host.db
                .execute(
                    "UPDATE peri_feed SET generation=7 WHERE board_id=?1",
                    [host.board_id],
                )
                .map_err(sql)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(second.data_version().unwrap(), second_before);
    assert_ne!(first.data_version().unwrap(), first_before);

    let first_after = first.data_version().unwrap();
    let second_after = second.data_version().unwrap();
    first
        .transaction(|_, host| {
            host.db
                .execute(
                    "UPDATE peri_feed SET generation=8 WHERE board_id=?1",
                    [host.board_id],
                )
                .map_err(sql)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(first.data_version().unwrap(), first_after);
    assert_ne!(second.data_version().unwrap(), second_after);
}

#[test]
fn reject_mismatched_revision_and_incomplete_or_unrelated_databases() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut backend = PeriSqliteBackend::open(&path, "one").unwrap();
    let failure = backend
        .transaction(|rows, _| {
            rows.stage(
                1,
                ChangeSet {
                    snapshot: vec![1],
                    events: Vec::new(),
                },
            )
        })
        .unwrap_err();
    assert_eq!(failure.code, "revision_conflict");
    backend
        .transaction(|rows, host| {
            assert_eq!(rows.revision()?, 0);
            assert_eq!(rows.load()?.snapshot, StoredBoard::default().snapshot);
            assert_eq!(
                host.db
                    .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "wal"
            );
            assert_eq!(
                host.db
                    .query_row("PRAGMA foreign_keys", [], |r| r.get::<_, u32>(0))
                    .unwrap(),
                1
            );
            Ok(())
        })
        .unwrap();
    drop(backend);
    let db = Connection::open(&path).unwrap();
    db.execute("DROP TABLE board_events", []).unwrap();
    assert!(PeriSqliteBackend::open(&path, "one").is_err());
    db.execute_batch("PRAGMA application_id=0; PRAGMA user_version=0;")
        .unwrap();
    assert!(PeriSqliteBackend::open(&path, "one").is_err());
    fs::write(dir.path().join("corrupt"), b"not a SQLite database").unwrap();
    assert!(PeriSqliteBackend::open(&dir.path().join("corrupt"), "one").is_err());
}

#[cfg(unix)]
#[test]
fn private_database_does_not_follow_links_or_reuse_public_files() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let backend = PeriSqliteBackend::open(&path, "one").unwrap();
    for file in fs::read_dir(dir.path()).unwrap() {
        assert_eq!(file.unwrap().metadata().unwrap().mode() & 0o077, 0);
    }
    drop(backend);
    let link = dir.path().join("alias");
    symlink(&path, &link).unwrap();
    assert!(PeriSqliteBackend::open(&link, "two").is_err());
    fs::remove_file(&link).unwrap();
    fs::hard_link(&path, &link).unwrap();
    assert!(PeriSqliteBackend::open(&path, "two").is_err());
    fs::remove_file(&link).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(PeriSqliteBackend::open(&path, "two").is_err());
}
