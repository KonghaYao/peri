//! One read transaction for the entire subtree. No recovery, frozen configuration,
//! queued inputs or UI projections are involved.

use super::blob_reader::open_blob;
use super::inherited_read::map_inherited_blob_error;
use super::{corrupt, map_sqlx, unavailable, SessionResourceResult, SqliteSessionData, ThreadId};
use crate::sessions::export::{closed, validate_tree};
use peri_acp_types::session_export::{ExportEvent, ExportMessage, ExportThread};
use sqlx::sqlite::LockedSqliteHandle;
use sqlx::{Row, SqliteConnection};
use tokio::sync::{mpsc::Sender, oneshot};

// Do not put the full thread row (including frozen and inherited columns) in
// either the recursive CTE or its automatic parent index. UNION also terminates
// on corrupt cycles; validate_tree checks the resulting edges before output.
// The explicit IS NOT NULL lets SQLite use a transient partial covering
// index, skipping unrelated root sessions when building the parent lookup.
const TREE_SQL: &str = "WITH RECURSIVE subtree(id) AS (
    SELECT id FROM threads WHERE id = ?1
    UNION
    SELECT child.id FROM threads child JOIN subtree ON child.parent_thread_id = subtree.id
    WHERE child.parent_thread_id IS NOT NULL
)
SELECT t.id, t.parent_thread_id, t.workspace_id, t.title, t.created_at, t.updated_at,
       t.hidden, t.agent_status, t.work_state, t.snapshot_at_message_id, t.message_count,
       t.rowid AS source_row, CASE WHEN ?2 THEN typeof(t.inherited_context) ELSE 'null' END AS inherited
FROM subtree JOIN threads t ON t.id = subtree.id
ORDER BY (t.id = ?1) DESC, t.created_at, t.id";

// octet_length(column) reads the SQLite record header without materializing
// its body. Include small messages inline (<= 1 MiB total per page). Never use
// length(CAST(content AS BLOB)) here, which makes SQLite copy oversized rows.
const MESSAGE_SQL: &str = "SELECT rowid, message_id, role, truncated, excluded,
       CASE WHEN octet_length(content) <= 4096 THEN content END,
       typeof(content) = 'text', typeof(projection)
FROM messages WHERE thread_id = ?1 AND rowid >= ?2 ORDER BY rowid LIMIT ?3";
const PAGE_ROWS: i64 = 256;
const CHUNK_BYTES: usize = 64 * 1024;

type MessageRow = (
    i64,
    String,
    String,
    bool,
    bool,
    Option<Vec<u8>>,
    bool,
    String,
);

impl SqliteSessionData {
    pub(super) async fn export_tree(
        &self,
        root: &ThreadId,
        include_inherited: bool,
        sink: Sender<ExportEvent>,
    ) -> SessionResourceResult<()> {
        if !self.database.has_work_state_columns() {
            // Older read-only shapes do not establish the export ownership boundary.
            return Err(crate::sessions::failure::unsupported());
        }
        let pool = self.database.pool.clone();
        let root = root.clone();
        let runtime = tokio::runtime::Handle::current();
        let (mut running, request) = oneshot::channel::<()>();
        // Each incremental SQLite handle is confined to this blocking thread.
        // Cancelling the caller also releases a producer waiting on a full sink.
        let result = tokio::task::spawn_blocking(move || {
            runtime.block_on(async {
                tokio::select! {
                    biased;
                    _ = running.closed() => Err(closed()),
                    _ = sink.closed() => Err(closed()),
                    result = export_snapshot(&pool, &root, include_inherited, &sink) => result,
                }
            })
        })
        .await
        .map_err(|_| unavailable("SQLite export worker stopped"))?;
        drop(request);
        result
    }
}

async fn export_snapshot(
    pool: &sqlx::SqlitePool,
    root: &ThreadId,
    include_inherited: bool,
    sink: &Sender<ExportEvent>,
) -> SessionResourceResult<()> {
    let mut tx = pool.begin().await.map_err(|e| map_sqlx(&e))?;
    let rows = sqlx::query(TREE_SQL)
        .bind(root.as_str())
        .bind(include_inherited)
        .try_map(|row: sqlx::sqlite::SqliteRow| {
            let thread = ExportThread {
                id: row.try_get("id")?,
                parent_thread_id: row.try_get("parent_thread_id")?,
                workspace_id: row.try_get("workspace_id")?,
                title: row.try_get("title")?,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
                hidden: row.try_get("hidden")?,
                agent_status: row.try_get("agent_status")?,
                work_state: row.try_get("work_state")?,
                snapshot_at_message_id: row.try_get("snapshot_at_message_id")?,
                message_count: row.try_get("message_count")?,
            };
            let rowid: i64 = row.try_get("source_row")?;
            let inherited: String = row.try_get("inherited")?;
            Ok((thread, rowid, inherited))
        })
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| map_sqlx(&e))?;
    let mut threads = Vec::with_capacity(rows.len());
    let mut sources = Vec::with_capacity(rows.len());
    for (thread, rowid, inherited) in rows {
        sources.push((thread.id.clone(), rowid, has_text(&inherited)?));
        threads.push(thread);
    }
    validate_tree(root, &threads)?;
    send(sink, ExportEvent::Tree(threads)).await?;
    for (id, rowid, present) in sources {
        send(sink, ExportEvent::Thread(id.clone())).await?;
        if include_inherited {
            send(sink, ExportEvent::Inherited(present)).await?;
            if present {
                let mut locked = tx.lock_handle().await.map_err(|e| map_sqlx(&e))?;
                stream_blob(
                    &mut locked,
                    b"threads\0",
                    b"inherited_context\0",
                    rowid,
                    sink,
                )
                .await?;
            }
        }
        stream_messages(&mut tx, &id, sink).await?;
    }
    tx.commit().await.map_err(|e| map_sqlx(&e))
}

fn has_text(kind: &str) -> SessionResourceResult<bool> {
    match kind {
        "null" => Ok(false),
        "text" => Ok(true),
        _ => Err(corrupt("expected a text value in the export snapshot")),
    }
}

async fn stream_messages(
    connection: &mut SqliteConnection,
    id: &str,
    sink: &Sender<ExportEvent>,
) -> SessionResourceResult<()> {
    let mut first = i64::MIN;
    loop {
        let page: Vec<MessageRow> = sqlx::query_as(MESSAGE_SQL)
            .bind(id)
            .bind(first)
            .bind(PAGE_ROWS)
            .fetch_all(&mut *connection)
            .await
            .map_err(|e| map_sqlx(&e))?;
        let next = page.last().and_then(|row| row.0.checked_add(1));
        let last = page.len() < PAGE_ROWS as usize;
        let mut locked = connection.lock_handle().await.map_err(|e| map_sqlx(&e))?;
        for (rowid, message_id, role, truncated, excluded, inline, is_text, projection) in page {
            if !is_text {
                return Err(corrupt("message content must be text"));
            }
            let message = ExportMessage {
                message_id,
                role,
                truncated,
                excluded,
            };
            send(sink, ExportEvent::Message(message)).await?;
            if let Some(content) = inline {
                send(sink, ExportEvent::Chunk(content)).await?;
            } else {
                stream_blob(&mut locked, b"messages\0", b"content\0", rowid, sink).await?;
            }
            if has_text(&projection)? {
                send(sink, ExportEvent::Projection).await?;
                stream_blob(&mut locked, b"messages\0", b"projection\0", rowid, sink).await?;
            }
        }
        match next {
            Some(row) if !last => first = row,
            _ => return Ok(()),
        }
    }
}

async fn stream_blob(
    locked: &mut LockedSqliteHandle<'_>,
    table: &'static [u8],
    column: &'static [u8],
    rowid: i64,
    sink: &Sender<ExportEvent>,
) -> SessionResourceResult<()> {
    let blob = open_blob(locked, table, column, rowid).map_err(map_inherited_blob_error)?;
    let mut offset = 0;
    while offset < blob.total() {
        let bytes = blob
            .read(offset, CHUNK_BYTES)
            .map_err(map_inherited_blob_error)?;
        offset += bytes.len() as u64;
        send(sink, ExportEvent::Chunk(bytes)).await?;
    }
    Ok(())
}

async fn send(sink: &Sender<ExportEvent>, event: ExportEvent) -> SessionResourceResult<()> {
    sink.send(event).await.map_err(|_| closed())
}
