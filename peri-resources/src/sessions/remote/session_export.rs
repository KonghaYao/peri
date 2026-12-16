//! PostgreSQL export owns one read-only snapshot, including child discovery.
//! The client holds one wire row at a time. In particular a large TEXT never
//! goes through the generic transport's fetch_all or text decoder.

use super::{
    before, PgPool, PgRow, RemoteFailureClass, Row, SessionResourceResult, TransportError,
    TransportResult, REQUEST_BUDGET,
};
use crate::sessions::export::{closed, validate_tree};
use peri_acp_types::session_export::{ExportEvent, ExportMessage, ExportThread};
use peri_acp_types::session_resources::{SessionResourceError, SessionResourceErrorKind};
use sqlx::PgConnection;
use std::future::{poll_fn, Future};
use std::time::Duration;
use tokio::sync::mpsc::Sender;

const TREE: &str = "WITH RECURSIVE subtree(id) AS (
    SELECT id FROM threads WHERE id = $1
    UNION
    SELECT child.id FROM threads child JOIN subtree ON child.parent_thread_id = subtree.id
    WHERE child.parent_thread_id IS NOT NULL
)
SELECT t.id, t.parent_thread_id, t.workspace_id, t.title, t.created_at, t.updated_at,
       t.hidden, t.agent_status, t.work_state, t.snapshot_at_message_id, t.message_count
FROM subtree JOIN threads t ON t.id = subtree.id
ORDER BY (t.id = $1) DESC, t.created_at COLLATE \"C\", t.id COLLATE \"C\"";

const CHUNK_BYTES: i32 = 64 * 1024;
const PAGE_ROWS: i64 = 256;

// Convert a field to UTF-8 once per source row, not once per piece. The
// lateral subquery sorts only offsets, never bodies (an outer ORDER BY would
// spool every chunk of the page). Verify the resulting order as we consume it.
const MESSAGES: &str = "SELECT m.rowid, m.message_id, m.role, m.truncated, m.excluded,
       f.projection, f.pos, f.bytes,
       substring(CASE WHEN f.projection THEN m.proj ELSE m.body END FROM f.pos FOR $4)
FROM (
    SELECT rowid, message_id, role, truncated, excluded, convert_to(content, 'UTF8') AS body,
           convert_to(projection, 'UTF8') AS proj
    FROM messages WHERE thread_id = $1 AND rowid >= $2 ORDER BY rowid LIMIT $3
) m
CROSS JOIN LATERAL (
    SELECT p.projection, p.bytes, pos
    FROM (VALUES(false, octet_length(m.body)), (true, octet_length(m.proj))) p(projection, bytes)
    CROSS JOIN LATERAL generate_series(1, greatest(p.bytes, 1), $4) pos
    WHERE p.bytes IS NOT NULL ORDER BY p.projection, pos OFFSET 0
) f";

// Include a NULL sentinel row for an absent legacy context, and distinguish
// SQL NULL from a present but empty field. This query is opt-in only.
const INHERITED: &str = "SELECT pos, octet_length(body), substring(body FROM pos FOR $2)
FROM (SELECT convert_to(inherited_context, 'UTF8') AS body FROM threads WHERE id = $1 OFFSET 0) t
CROSS JOIN LATERAL (
    SELECT pos FROM generate_series(1, greatest(octet_length(body), 1), $2) pos ORDER BY pos OFFSET 0
) f";

enum ReadError {
    Timeout,
    Database(sqlx::Error),
    Domain(SessionResourceError),
}

impl From<sqlx::Error> for ReadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<SessionResourceError> for ReadError {
    fn from(error: SessionResourceError) -> Self {
        Self::Domain(error)
    }
}

type ReadResult<T> = Result<T, ReadError>;

fn corrupt() -> ReadError {
    SessionResourceError::new(SessionResourceErrorKind::Corrupt {
        detail: "inconsistent PostgreSQL export stream".into(),
    })
    .into()
}

pub(super) async fn stream(
    pool: &PgPool,
    root: &str,
    include_inherited: bool,
    sink: &Sender<ExportEvent>,
) -> TransportResult<SessionResourceResult<()>> {
    match snapshot(pool, root, include_inherited, sink).await {
        Ok(()) => Ok(Ok(())),
        Err(ReadError::Timeout) => Err(TransportError::Before(RemoteFailureClass::Timeout)),
        Err(ReadError::Database(error)) => Err(before(error)),
        Err(ReadError::Domain(error)) => Ok(Err(error)),
    }
}

// Use a fresh deadline for each I/O; a large but progressing export
// must not expire merely because the aggregate took several minutes.
async fn request<T>(future: impl Future<Output = T>) -> ReadResult<T> {
    peri_time::timeout(REQUEST_BUDGET, future)
        .await
        .map_err(|_| ReadError::Timeout)
}

async fn send(sink: &Sender<ExportEvent>, event: ExportEvent) -> ReadResult<()> {
    peri_time::timeout(Duration::from_secs(120), sink.send(event))
        .await
        .map_err(|_| ReadError::Timeout)?
        .map_err(|_| closed())?;
    Ok(())
}

async fn snapshot(
    pool: &PgPool,
    root: &str,
    include_inherited: bool,
    sink: &Sender<ExportEvent>,
) -> ReadResult<()> {
    let mut tx =
        request(pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")).await??;
    let threads = request(
        sqlx::query(TREE)
            .bind(root)
            .try_map(|row: PgRow| {
                Ok(ExportThread {
                    id: row.try_get("id")?,
                    parent_thread_id: row.try_get("parent_thread_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                    title: row.try_get("title")?,
                    created_at: row.try_get("created_at")?,
                    updated_at: row.try_get("updated_at")?,
                    hidden: row.try_get::<i64, _>("hidden")? != 0,
                    agent_status: row.try_get("agent_status")?,
                    work_state: row.try_get("work_state")?,
                    snapshot_at_message_id: row.try_get("snapshot_at_message_id")?,
                    message_count: row.try_get("message_count")?,
                })
            })
            .fetch_all(&mut *tx),
    )
    .await??;
    validate_tree(root, &threads)?;
    let ids: Vec<_> = threads.iter().map(|t| t.id.clone()).collect();
    send(sink, ExportEvent::Tree(threads)).await?;
    for id in ids {
        send(sink, ExportEvent::Thread(id.clone())).await?;
        if include_inherited {
            inherited(&mut tx, &id, sink).await?;
        }
        messages(&mut tx, &id, sink).await?;
    }
    request(tx.commit()).await??;
    Ok(())
}

// Byte offsets are one-based on the server. A page or field ending with
// outstanding bytes is an error, even if the last wire row looked valid.
#[derive(Default)]
struct Field {
    consumed: i32,
    total: i32,
}

impl Field {
    fn finish(&self) -> ReadResult<()> {
        if self.consumed != self.total {
            return Err(corrupt());
        }
        Ok(())
    }

    async fn push(
        &mut self,
        sink: &Sender<ExportEvent>,
        pos: i32,
        total: i32,
        chunk: Vec<u8>,
    ) -> ReadResult<()> {
        if pos != self.consumed + 1
            || total < self.consumed
            || (self.consumed != 0 && total != self.total)
            || chunk.len() != (total - self.consumed).min(CHUNK_BYTES) as usize
        {
            return Err(corrupt());
        }
        self.total = total;
        self.consumed += chunk.len() as i32;
        send(sink, ExportEvent::Chunk(chunk)).await
    }
}

async fn inherited(
    conn: &mut PgConnection,
    id: &str,
    sink: &Sender<ExportEvent>,
) -> ReadResult<()> {
    let mut rows = sqlx::query(INHERITED)
        .bind(id)
        .bind(CHUNK_BYTES)
        .fetch(conn);
    let mut field = Field::default();
    let mut first = true;
    while let Some(row) = request(poll_fn(|cx| rows.as_mut().poll_next(cx))).await? {
        let row = row?;
        let len: Option<i32> = row.try_get(1)?;
        if first {
            send(sink, ExportEvent::Inherited(len.is_some())).await?;
            first = false;
        }
        if let Some(len) = len {
            field
                .push(sink, row.try_get(0)?, len, row.try_get(2)?)
                .await?;
        }
    }
    if first {
        return Err(corrupt());
    }
    field.finish()
}

async fn messages(conn: &mut PgConnection, id: &str, sink: &Sender<ExportEvent>) -> ReadResult<()> {
    let mut first = i64::MIN;
    loop {
        let mut rows = sqlx::query(MESSAGES)
            .bind(id)
            .bind(first)
            .bind(PAGE_ROWS)
            .bind(CHUNK_BYTES)
            .fetch(&mut *conn);
        let mut current = None;
        let mut projection = false;
        let mut count = 0;
        let mut field = Field::default();
        while let Some(row) = request(poll_fn(|cx| rows.as_mut().poll_next(cx))).await? {
            let row = row?;
            let rowid: i64 = row.try_get(0)?;
            let is_projection: bool = row.try_get(5)?;
            if current != Some(rowid) {
                if current.is_some_and(|prev| prev >= rowid) || is_projection {
                    return Err(corrupt());
                }
                field.finish()?;
                field = Field::default();
                current = Some(rowid);
                count += 1;
                projection = false;
                send(
                    sink,
                    ExportEvent::Message(ExportMessage {
                        message_id: row.try_get(1)?,
                        role: row.try_get(2)?,
                        truncated: row.try_get::<i64, _>(3)? != 0,
                        excluded: row.try_get::<i64, _>(4)? != 0,
                    }),
                )
                .await?;
            } else if is_projection != projection {
                if projection {
                    return Err(corrupt());
                }
                field.finish()?;
                field = Field::default();
                projection = true;
                send(sink, ExportEvent::Projection).await?;
            }
            field
                .push(sink, row.try_get(6)?, row.try_get(7)?, row.try_get(8)?)
                .await?;
        }
        field.finish()?;
        match current.and_then(|rowid| rowid.checked_add(1)) {
            Some(next) if count == PAGE_ROWS => first = next,
            _ => return Ok(()),
        }
    }
}
