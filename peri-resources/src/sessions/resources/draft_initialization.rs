//! 草稿会话初始化端口实现。

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::session_resources::{
    FrozenSnapshotBytes, SessionInitialization, SessionResourceResult,
};
use peri_acp_types::thread::ThreadId;

use super::mutation_gate::MutationGate;
use peri_acp_types::session_resources::{BindingState, NewSessionDraft, SessionResourceError};

impl super::SessionResourcesImpl {
    pub(super) async fn begin_draft(
        &self,
        draft: &NewSessionDraft,
    ) -> SessionResourceResult<Arc<dyn SessionInitialization>> {
        self.gate.ensure_registration_write()?;
        let workspace = self.recheck_binding(Some(&draft.binding), false).await?;
        self.gate
            .with_registration(&draft.thread_id, || {
                self.gate
                    .data()
                    .save_new_session_draft_in_workspace(draft, &workspace)
            })
            .await?;
        Ok(Arc::new(DraftInitialization {
            id: draft.thread_id.clone(),
            gate: self.gate.clone(),
        }))
    }

    pub(super) async fn discard_draft(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate
            .with_exclusive(id, || async {
                if !matches!(
                    self.gate.data().load_binding(id).await?,
                    BindingState::Bound(_)
                ) {
                    return Err(SessionResourceError::conflict(
                        "session is not a bound draft",
                    ));
                }
                self.gate.data().revoke_unpublished_draft(id).await
            })
            .await
    }
}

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
