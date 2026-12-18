use super::*;
use rs_board::{core::Request, EmbeddedBoard};
use serde_json::json;
use std::{fs, process::Command};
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
         WHERE owner_id IS NULL AND revision=0 AND peri_feed.generation=10",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 8);
}

#[test]
fn owner_excludes_another_process_and_abandoned_project_can_be_reclaimed() {
    const CHILD: &str = "PERI_TEST_BOARD_FILE";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = Path::new(&path);
        assert!(PeriSqliteBackend::open(path, "active").is_err());
        let other = PeriSqliteBackend::open(path, "abandoned").unwrap();
        other.owner().renew().unwrap();
        // Simulate process exit without running destructors. The parent
        // must not reclaim this row until the project lease expires.
        std::mem::forget(other);
        return;
    }
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let active = PeriSqliteBackend::open(&path, "active").unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "storage::tests::owner_excludes_another_process_and_abandoned_project_can_be_reclaimed",
        ])
        .env(CHILD, &path)
        .output()
        .unwrap();
    assert!(output.status.success(), "child failed: {output:?}");
    assert!(PeriSqliteBackend::open(&path, "abandoned").is_err());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE boards SET expires_ms=0 WHERE board_id='abandoned'",
            []
        )
        .unwrap(),
        1
    );
    let replacement = PeriSqliteBackend::open(&path, "abandoned").unwrap();
    assert_eq!(replacement.0.generation, 2);
    active.owner().renew().unwrap();
}

#[test]
fn a_replaced_owner_cannot_run_commands_renew_or_release_the_successor() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let mut old = PeriSqliteBackend::open(&path, "one").unwrap();
    let owner = old.owner();
    let db = Connection::open(&path).unwrap();
    db.execute("UPDATE boards SET expires_ms=0", []).unwrap();
    assert!(owner.renew().is_err());
    let mut current = PeriSqliteBackend::open(&path, "one").unwrap();
    let error = old
        .transaction::<()>(|_, _| panic!("stale callback ran"))
        .unwrap_err();
    assert_eq!(error.code, "board_owner_lost");
    assert!(owner.renew().is_err());
    owner.release().unwrap();
    current.owner().renew().unwrap();
    assert!(PeriSqliteBackend::open(&path, "one").is_err());

    // A handler crossing its deadline must roll back even a host-only write.
    let result = current.transaction(|_, host| {
        host.db
            .execute("UPDATE peri_feed SET generation=10", [])
            .map_err(sql)?;
        host.db
            .execute("UPDATE boards SET expires_ms=0", [])
            .map_err(sql)?;
        Ok(())
    });
    assert_eq!(result.unwrap_err().code, "board_owner_lost");
    assert_eq!(
        db.query_row("SELECT generation FROM peri_feed", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
    current.owner().renew().unwrap();
    current.owner().release().unwrap();
    assert!(current
        .transaction::<()>(|_, _| panic!("released callback ran"))
        .is_err());
    let reopened = PeriSqliteBackend::open(&path, "one").unwrap();
    assert_eq!(reopened.0.generation, 3);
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
