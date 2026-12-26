//! Storage for agent-accessible history and memory. Enrollment references
//! Swarm sessions, never a session-store thread id or a transcript copy.
use super::StoreError;
use crate::domain::catalog::{
    MemoryNote, NoteMetadata, StoreCursor, StoreInfo, StoreKind, StoreMember, StorePatch,
};
use async_trait::async_trait;

/// List methods return at most `limit + 1` entries. Unknown resources return
/// NotFound, duplicate paths and stale revisions return Conflict.
#[async_trait]
pub trait AgentStoreCatalog: Send + Sync {
    async fn create_store(&self, kind: StoreKind, info: StoreInfo)
        -> Result<StoreInfo, StoreError>;
    async fn get_store(&self, kind: StoreKind, id: &str) -> Result<StoreInfo, StoreError>;
    async fn list_stores(
        &self,
        kind: StoreKind,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreInfo>, StoreError>;
    async fn update_store(
        &self,
        kind: StoreKind,
        id: &str,
        patch: StorePatch,
    ) -> Result<StoreInfo, StoreError>;
    async fn delete_history_store(&self, id: &str) -> Result<(), StoreError>;
    async fn enroll_session(
        &self,
        store: &str,
        logical_id: &str,
        root_session_id: &str,
        enrolled_at: i64,
    ) -> Result<(), StoreError>;
    async fn list_members(
        &self,
        store: &str,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreMember>, StoreError>;
    async fn create_note(&self, store: &str, note: MemoryNote) -> Result<MemoryNote, StoreError>;
    async fn get_note(&self, store: &str, id: &str) -> Result<MemoryNote, StoreError>;
    /// Locate the current note at a stable path. Writes always use its id.
    async fn get_note_by_path(&self, store: &str, path: &str) -> Result<MemoryNote, StoreError>;
    async fn list_notes(
        &self,
        store: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<NoteMetadata>, StoreError>;
    async fn update_note(
        &self,
        store: &str,
        id: &str,
        expected: i64,
        content: &str,
        now: i64,
    ) -> Result<MemoryNote, StoreError>;
    async fn delete_note(&self, store: &str, id: &str, expected: i64) -> Result<(), StoreError>;
}
