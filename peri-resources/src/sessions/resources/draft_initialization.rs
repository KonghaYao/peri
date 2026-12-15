//! 草稿会话初始化端口实现。

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::session_resources::{
    FrozenSnapshotBytes, SessionInitialization, SessionResourceResult,
};
use peri_acp_types::thread::ThreadId;

use super::mutation_gate::MutationGate;

pub(super) struct DraftInitialization {
    pub(super) id: ThreadId,
    pub(super) gate: MutationGate,
}

#[async_trait]
impl SessionInitialization for DraftInitialization {
    fn thread_id(&self) -> &ThreadId {
        &self.id
    }

    async fn commit_frozen(&self, frozen: &FrozenSnapshotBytes) -> SessionResourceResult<()> {
        self.gate
            .with_exclusive(&self.id, || {
                self.gate.data().commit_frozen(&self.id, frozen)
            })
            .await
    }

    async fn abandon(self: Arc<Self>) -> SessionResourceResult<()> {
        self.gate.ensure_session_write()?;
        self.gate
            .with_registration(&self.id, || {
                self.gate.data().revoke_unpublished_draft(&self.id)
            })
            .await
    }
}
