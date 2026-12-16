//! Verify the persisted stream, independent of the CLI encoder and the UI window.

use super::{
    database, frozen, payload_bytes, payloads, session, workspace, BaseMessage, ChildSnapshot,
    PersistedPayload, SessionDataPort, SqliteSessionData, SqliteThreadStore, TempDir,
};
use peri_acp_types::session_export::ExportEvent;
use peri_acp_types::session_resources::SessionResourceErrorKind;
use peri_acp_types::store::InheritedContext;
use std::time::Duration;
use tokio::sync::mpsc;

async fn fixture() -> (SqliteThreadStore, SqliteSessionData, TempDir) {
    let (store, data, dir) = database().await;
    let owner = workspace(&store, dir.path()).await;
    let new = |id| session(id, owner.cwd.to_str().unwrap(), &owner, frozen("private"));
    for id in ["root", "independent"] {
        data.save_new_session(&new(id)).await.unwrap();
    }
    for (id, parent_id) in [("child", "root"), ("leaf", "child")] {
        let mut target = new(id);
        target.meta.parent_thread_id = Some(parent_id.into());
        target.meta.hidden = true;
        let inherited = InheritedContext {
            payloads: vec![PersistedPayload::Message(BaseMessage::human(
                "子会话快照".repeat(10_000),
            ))],
            flags: Default::default(),
        };
        data.save_child(&ChildSnapshot {
            target,
            parent_id: parent_id.into(),
            root_id: "root".into(),
            inherited,
        })
        .await
        .unwrap();
    }
    (store, data, dir)
}

async fn collect(data: &SqliteSessionData, root: &str, inherited: bool) -> Vec<ExportEvent> {
    let (sink, mut rx) = mpsc::channel(1);
    let root = root.to_owned();
    let (result, events) = tokio::join!(data.export_session(&root, inherited, sink), async {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    });
    result.unwrap();
    events
}

fn take_chunks(events: &mut std::iter::Peekable<std::vec::IntoIter<ExportEvent>>) -> Vec<u8> {
    let mut value = Vec::new();
    while let Some(ExportEvent::Chunk(_)) = events.peek() {
        let Some(ExportEvent::Chunk(bytes)) = events.next() else {
            unreachable!()
        };
        assert!(!bytes.is_empty() && bytes.len() <= 64 * 1024);
        value.extend(bytes);
    }
    value
}

#[tokio::test]
async fn session_export_hidden_descendants_and_large_fields_are_exact() {
    let (store, data, _dir) = fixture().await;
    let history = [PersistedPayload::Message(BaseMessage::human(
        "数据\n\t\"🙂".repeat(21_000),
    ))];
    data.append_history(&"child".to_owned(), &history)
        .await
        .unwrap();
    let projection = serde_json::json!({"body": "长".repeat(70_000)}).to_string();
    sqlx::query("UPDATE messages SET projection = ?1, excluded = 1, truncated = 1")
        .bind(&projection)
        .execute(&store.database.pool)
        .await
        .unwrap();
    let expected: String =
        sqlx::query_scalar("SELECT inherited_context FROM threads WHERE id = 'child'")
            .fetch_one(&store.database.pool)
            .await
            .unwrap();
    let read_only = SqliteThreadStore::open_existing_read_only(&store.database.db_path)
        .await
        .unwrap();
    let reader = SqliteSessionData::new(read_only.database.clone());

    let mut events = collect(&reader, "root", false).await.into_iter().peekable();
    let Some(ExportEvent::Tree(tree)) = events.next() else {
        panic!("missing metadata")
    };
    assert_eq!(tree.len(), 3);
    assert_eq!(tree[0].id, "root");
    assert_eq!(tree[1].parent_thread_id.as_deref(), Some("root"));
    assert!(tree[1].hidden && tree[2].hidden);
    assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "root"));
    assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "child"));
    let Some(ExportEvent::Message(meta)) = events.next() else {
        panic!("missing message")
    };
    assert_eq!(meta.message_id, history[0].id().as_uuid().to_string());
    assert!(meta.excluded && meta.truncated);
    assert_eq!(
        take_chunks(&mut events),
        payload_bytes(&history)[0].as_bytes()
    );
    assert!(matches!(events.next(), Some(ExportEvent::Projection)));
    assert_eq!(take_chunks(&mut events), projection.as_bytes());
    assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "leaf"));
    assert!(events.next().is_none());

    let mut subtree = collect(&reader, "child", true).await.into_iter().peekable();
    let Some(ExportEvent::Tree(tree)) = subtree.next() else {
        panic!("missing subtree")
    };
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].parent_thread_id.as_deref(), Some("root"));
    assert_eq!(tree[1].id, "leaf");
    assert!(matches!(subtree.next(), Some(ExportEvent::Thread(id)) if id == "child"));
    assert!(matches!(subtree.next(), Some(ExportEvent::Inherited(true))));
    assert_eq!(take_chunks(&mut subtree), expected.as_bytes());
    assert!(matches!(subtree.next(), Some(ExportEvent::Message(_))));
}

#[tokio::test]
async fn session_export_rewind_and_rowid_reuse_stay_outside_the_snapshot() {
    let (store, data, _dir) = fixture().await;
    let original = payloads(513);
    let id = "root".to_owned();
    data.append_history(&id, &original).await.unwrap();
    let (sink, mut rx) = mpsc::channel(1);
    let export = data.export_session(&id, true, sink);
    let rewrite = async {
        // The first event pins the snapshot. Backpressure blocks the producer
        // before it can finish even the first page, irrespective of scheduling.
        assert!(matches!(rx.recv().await, Some(ExportEvent::Tree(_))));
        sqlx::query("DELETE FROM messages WHERE thread_id = 'root' AND rowid > 2")
            .execute(&store.database.pool)
            .await
            .unwrap();
        data.append_history(&id, &payloads(4)).await.unwrap();
        assert!(matches!(rx.recv().await, Some(ExportEvent::Thread(thread)) if thread == id));
        assert!(matches!(
            rx.recv().await,
            Some(ExportEvent::Inherited(false))
        ));
        let mut ids = Vec::new();
        while let Some(event) = rx.recv().await {
            if let ExportEvent::Message(message) = event {
                ids.push(message.message_id);
            }
        }
        ids
    };
    let (result, ids) = tokio::join!(export, rewrite);
    result.unwrap();
    let expected: Vec<_> = original
        .iter()
        .map(|p| p.id().as_uuid().to_string())
        .collect();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn session_export_rejects_missing_or_cyclic_tree_before_output() {
    let (store, data, _dir) = fixture().await;
    let (sink, mut rx) = mpsc::channel(1);
    let error = data
        .export_session(&"missing".into(), false, sink)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), SessionResourceErrorKind::NotFound));
    assert!(rx.recv().await.is_none());

    sqlx::query("UPDATE threads SET parent_thread_id = 'leaf' WHERE id = 'root'")
        .execute(&store.database.pool)
        .await
        .unwrap();
    let (sink, mut rx) = mpsc::channel(1);
    let error = data
        .export_session(&"root".into(), false, sink)
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::Corrupt { .. }
    ));
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn session_export_cancellation_releases_the_single_read_connection() {
    let (store, _data, _dir) = fixture().await;
    let read_only = SqliteThreadStore::open_existing_read_only(&store.database.db_path)
        .await
        .unwrap();
    let reader = SqliteSessionData::new(read_only.database.clone());
    let (sink, mut rx) = mpsc::channel(1);
    let task = tokio::spawn(async move { reader.export_session(&"root".into(), true, sink).await });
    assert!(matches!(rx.recv().await, Some(ExportEvent::Tree(_))));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    // Keep the receiver open to test cancellation while the producer is blocked.
    let connection =
        tokio::time::timeout(Duration::from_secs(5), read_only.database.pool.acquire())
            .await
            .expect("cancelled export retained a connection")
            .unwrap();
    drop(connection);
    drop(rx);
}

#[tokio::test]
async fn session_export_does_not_coerce_non_text_values_into_message_bodies() {
    let (store, data, _dir) = fixture().await;
    data.append_history(&"root".into(), &payloads(1))
        .await
        .unwrap();
    // Identical bytes, but stored with an invalid SQLite type. Check both
    // the inline optimization and the incremental large-field path.
    for bytes in [vec![b'x'; 3], vec![b'x'; 70_000]] {
        sqlx::query("UPDATE messages SET content = ?1")
            .bind(bytes)
            .execute(&store.database.pool)
            .await
            .unwrap();
        let (sink, mut rx) = mpsc::channel(8);
        let root = "root".to_owned();
        let (outcome, ()) = tokio::join!(data.export_session(&root, false, sink), async {
            while let Some(event) = rx.recv().await {
                assert!(!matches!(event, ExportEvent::Chunk(_)));
            }
        });
        assert!(matches!(
            outcome.unwrap_err().kind(),
            SessionResourceErrorKind::Corrupt { .. }
        ));
    }
}
