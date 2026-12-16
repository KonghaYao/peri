//! Read-only session subtree export. Body bytes stay opaque, including on older schemas.
//! The consumer must observe successful completion of the producer before publishing.

use serde::Serialize;

/// Explicit allowlist. Never serialize ThreadMeta, config, credentials or runtime state.
#[derive(Clone, Debug, Serialize)]
pub struct ExportThread {
    pub id: String,
    pub parent_thread_id: Option<String>,
    #[serde(skip)]
    pub workspace_id: String,
    pub title: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub hidden: bool,
    pub agent_status: String,
    pub work_state: String,
    pub snapshot_at_message_id: Option<String>,
    pub message_count: i64,
}

#[derive(Debug, Serialize)]
pub struct ExportMessage {
    pub message_id: String,
    pub role: String,
    pub truncated: bool,
    pub excluded: bool,
}

/// A single consistent read, including archived and hidden descendants. Tree is followed
/// by one Thread group per entry, in the same order. Inherited is emitted exactly once
/// per group if requested (false = unavailable). Each Message starts its own content.
/// Projection, when present, follows the content. Any non-chunk event ends a field.
/// Chunks are bounded byte ranges of UTF-8 and may split a code point.
#[derive(Debug)]
pub enum ExportEvent {
    Tree(Vec<ExportThread>),
    Thread(String),
    Inherited(bool),
    Message(ExportMessage),
    Projection,
    Chunk(Vec<u8>),
}
