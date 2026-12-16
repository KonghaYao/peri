//! Real PostgreSQL tests. Every fixture is either a private temporary schema
//! or a synthetic run cleaned up by the existing shared-database harness.
use std::sync::Arc;

use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session_export::ExportEvent;
use peri_acp_types::session_resources::SessionResourceErrorKind;
use peri_acp_types::store::PersistedPayload;
use tokio::sync::mpsc;

use super::cloud_tests as cloud;
use super::generation::ConnectionGate;
use super::mutation::{RemoteStore, StoreAccess};
use super::postgres_fixture::{store_pool, PgTestTransport};
use crate::sessions::data::SessionDataPort;

async fn fixture() -> (RemoteStore, Arc<PgTestTransport>) {
    let pool = store_pool("export-test").await;
    sqlx::raw_sql(
        "INSERT INTO machines VALUES ('machine', 'name', 'known');
         INSERT INTO workspaces(id, machine_id, path, path_source)
             VALUES ('workspace','machine','/fixture','unverified'),
                    ('other','machine','/other','unverified');
         INSERT INTO threads(id, parent_thread_id, hidden, created_at, updated_at, workspace_id,
                             message_count, agent_status, config, frozen_context)
             VALUES ('root', NULL, 0, '3', '4', 'workspace', 257, 'active', 'secret', 'secret'),
                    ('child', 'root', 1, '1', '4', 'workspace', 0, 'error', 'secret', 'secret'),
                    ('leaf', 'child', 1, '2', '4', 'workspace', 1, 'cancelled', 'secret', 'secret'),
                    ('fork', NULL, 0, '1', '4', 'workspace', 0, 'done', 'secret', 'secret');
         UPDATE threads SET inherited_context = repeat('旧', 50000) WHERE id = 'child';
         INSERT INTO messages(thread_id, message_id, role, content)
             SELECT 'root', 'id-' || n, 'user', 'msg-' || n FROM generate_series(1,257) n ORDER BY n;
         INSERT INTO messages(thread_id, message_id, role, content, truncated, excluded, projection)
             VALUES ('leaf', 'leaf-mid', 'tool', repeat('中𐀀', 23000), 1, 1, repeat('图', 40000));",
    )
    .execute(&pool).await.unwrap();
    let transport = Arc::new(PgTestTransport::for_test(pool));
    let gate = Arc::new(ConnectionGate::default());
    (
        RemoteStore::new(transport.clone(), StoreAccess::ReadOnly, gate.mint(), gate),
        transport,
    )
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn tree_order_large_utf8_fields_and_subtree_scope() {
    let (store, transport) = fixture().await;
    for include in [true, false] {
        let root = if include { "root" } else { "child" };
        let (sink, mut rx) = mpsc::channel(1);
        let (result, records) =
            tokio::join!(store.export_session(root, include, sink), async move {
                let mut records = Vec::new();
                while let Some(event) = rx.recv().await {
                    records.push(event);
                }
                records
            });
        result.unwrap();
        let mut events = records.into_iter();
        let Some(ExportEvent::Tree(threads)) = events.next() else {
            panic!("missing tree")
        };
        assert_eq!(threads.len(), if include { 3 } else { 2 });
        assert_eq!(threads[0].id, root);
        let leaf = threads.last().unwrap();
        assert!(leaf.hidden);
        assert_eq!(leaf.agent_status, "cancelled");
        assert_eq!(leaf.parent_thread_id.as_deref(), Some("child"));
        assert!(!serde_json::to_string(&threads).unwrap().contains("secret"));
        if include {
            assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "root"));
            assert!(matches!(events.next(), Some(ExportEvent::Inherited(false))));
            for i in 1..=257 {
                assert!(
                    matches!(events.next(), Some(ExportEvent::Message(m)) if m.message_id == format!("id-{i}"))
                );
                assert!(
                    matches!(events.next(), Some(ExportEvent::Chunk(c)) if c == format!("msg-{i}").as_bytes())
                );
            }
        }
        assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "child"));
        let mut events = events.peekable();
        if include {
            assert!(matches!(events.next(), Some(ExportEvent::Inherited(true))));
            assert_field(&mut events, &"旧".repeat(50000));
        }
        assert!(matches!(events.next(), Some(ExportEvent::Thread(id)) if id == "leaf"));
        if include {
            assert!(matches!(events.next(), Some(ExportEvent::Inherited(false))));
        }
        assert!(
            matches!(events.next(), Some(ExportEvent::Message(m)) if m.truncated && m.excluded && m.role == "tool")
        );
        assert_field(&mut events, &"中𐀀".repeat(23000));
        assert!(matches!(events.next(), Some(ExportEvent::Projection)));
        assert_field(&mut events, &"图".repeat(40000));
        assert!(events.next().is_none());
    }
    assert_eq!(
        transport.writes.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

fn assert_field<I: Iterator<Item = ExportEvent>>(
    events: &mut std::iter::Peekable<I>,
    expected: &str,
) {
    let mut seen = 0;
    while let Some(ExportEvent::Chunk(bytes)) =
        events.next_if(|ev| matches!(ev, ExportEvent::Chunk(_)))
    {
        assert!(bytes.len() <= 64 * 1024);
        assert_eq!(
            bytes.as_slice(),
            &expected.as_bytes()[seen..seen + bytes.len()]
        );
        seen += bytes.len();
    }
    assert_eq!(seen, expected.len());
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn rejects_missing_or_corrupt_tree_before_sending_anything() {
    let (store, transport) = fixture().await;
    for update in [
        None,
        Some("UPDATE threads SET parent_thread_id='leaf' WHERE id='root'"),
        Some(
            "UPDATE threads SET parent_thread_id=NULL WHERE id='root';
              UPDATE threads SET workspace_id='other' WHERE id='leaf'",
        ),
    ] {
        if let Some(sql) = update {
            sqlx::raw_sql(sql).execute(&transport.pool).await.unwrap();
        }
        let root = if update.is_none() { "missing" } else { "root" };
        let (sink, mut rx) = mpsc::channel(1);
        let err = store.export_session(root, false, sink).await.unwrap_err();
        if update.is_none() {
            assert!(matches!(err.kind(), SessionResourceErrorKind::NotFound));
        } else {
            assert!(matches!(
                err.kind(),
                SessionResourceErrorKind::Corrupt { .. }
            ));
        }
        assert!(rx.recv().await.is_none());
    }
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn cancelling_blocked_sink_returns_single_pool_connection() {
    let (store, transport) = fixture().await;
    let (sink, mut rx) = mpsc::channel(1);
    let (result, ()) = tokio::join!(store.export_session("root", true, sink), async move {
        assert!(matches!(rx.recv().await, Some(ExportEvent::Tree(_))));
        assert!(matches!(rx.recv().await, Some(ExportEvent::Thread(_))));
        drop(rx);
    });
    assert!(matches!(
        result.unwrap_err().kind(),
        SessionResourceErrorKind::Unavailable { .. }
    ));
    let available: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&transport.pool)
        .await
        .unwrap();
    assert_eq!(available, 1);
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL pointing to a dedicated PostgreSQL database"]
async fn reader_keeps_one_snapshot_while_another_connection_appends() {
    let target = cloud::CloudTarget::load();
    let root = cloud::unique_run_label("peri-export");
    cloud::with_cleanup(&target, &root, || async {
        let writer = target
            .session_data(StoreAccess::ReadWrite)
            .await
            .map_err(cloud::failure)?;
        let (_dir, ws) = cloud::workspace(&writer).await?;
        let created = chrono::Utc::now().to_rfc3339();
        let session = cloud::session_input(&root, &created, &ws, "{}", None);
        writer
            .save_new_session_in_workspace(&session, &ws)
            .await
            .map_err(cloud::failure)?;
        let reader = target
            .session_data(StoreAccess::ReadOnly)
            .await
            .map_err(cloud::failure)?;
        let (sink, mut rx) = mpsc::channel(1);
        let (stream, check) = tokio::join!(reader.export_session(&root, true, sink), async move {
            cloud::check(
                matches!(rx.recv().await, Some(ExportEvent::Tree(_))),
                "missing export tree",
            )?;
            // The one-slot channel holds Thread. Inherited cannot be sent before
            // we drain, so the messages query necessarily runs after this commit.
            let message = PersistedPayload::Message(BaseMessage::human("after snapshot"));
            writer
                .append_history(&session.thread_id, &[message])
                .await
                .map_err(cloud::failure)?;
            while let Some(ev) = rx.recv().await {
                cloud::check(
                    !matches!(ev, ExportEvent::Message(_)),
                    "late append leaked into export",
                )?;
            }
            Ok::<_, String>(())
        });
        stream.map_err(cloud::failure)?;
        check
    })
    .await
    .unwrap();
}
