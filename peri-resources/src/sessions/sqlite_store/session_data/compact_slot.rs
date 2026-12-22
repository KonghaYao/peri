use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session_resources::{compact_slot_flags, CompactSlotWriter};

use super::{compaction, CompactionChange, SessionResourceResult, SqliteSessionData, ThreadId};

impl SqliteSessionData {
    pub(super) async fn begin_compaction(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<sqlx::Transaction<'static, sqlx::Sqlite>> {
        self.writable()?;
        let mut tx = self
            .database
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| super::map_sqlx(&e))?;
        self.require_session(&mut tx, id).await?;
        Ok(tx)
    }
}

#[async_trait::async_trait]
impl CompactSlotWriter for SqliteSessionData {
    async fn activate(
        &self,
        id: &ThreadId,
        summary: &BaseMessage,
        change: &CompactionChange,
    ) -> SessionResourceResult<()> {
        let mut tx = self.begin_compaction(id).await?;
        fill(&mut tx, id, summary, change)
            .await
            .map_err(super::write_failure)?;
        tx.commit()
            .await
            .map_err(|_| super::commit_failure(Some(id.clone())))?;
        Ok(())
    }
}

async fn fill(
    tx: &mut sqlx::SqliteConnection,
    id: &ThreadId,
    summary: &BaseMessage,
    change: &CompactionChange,
) -> anyhow::Result<()> {
    let slot = summary.id();
    let placeholder = BaseMessage::human("").with_message_id(slot);
    let mut updates = change.flag_updates.iter().filter(|(key, _)| *key == slot);
    anyhow::ensure!(
        matches!(summary, BaseMessage::Human { .. })
            && !summary.content().trim().is_empty()
            && updates
                .next()
                .is_some_and(|(_, flags)| !flags.excluded && !flags.is_recovery_only())
            && updates.next().is_none(),
        "invalid compact slot activation"
    );
    // Keep the original row position. Never upsert a missing or already filled slot.
    let updated = sqlx::query(
        "UPDATE messages SET content = ?1
         WHERE thread_id = ?2 AND message_id = ?3 AND content = ?4
           AND excluded = 1 AND truncated = 0 AND projection = ?5",
    )
    .bind(serde_json::to_string(summary)?)
    .bind(id.as_str())
    .bind(slot.as_uuid().to_string())
    .bind(serde_json::to_string(&placeholder)?)
    .bind(serde_json::to_string(&compact_slot_flags().projection)?)
    .execute(&mut *tx)
    .await?;
    anyhow::ensure!(updated.rows_affected() == 1, "stale compact slot");
    compaction::commit_compaction_lifecycle_on(tx, id, change).await
}
