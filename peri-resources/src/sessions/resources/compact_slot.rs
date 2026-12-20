use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session_resources::{CompactSlotWriter, SessionResourceResult};
use peri_acp_types::store::CompactionChange;
use peri_acp_types::thread::ThreadId;

#[async_trait::async_trait]
impl CompactSlotWriter for super::SessionResourcesImpl {
    async fn activate(
        &self,
        id: &ThreadId,
        summary: &BaseMessage,
        change: &CompactionChange,
    ) -> SessionResourceResult<()> {
        let writer = self
            .gate
            .data()
            .compact_slots()
            .ok_or_else(crate::sessions::failure::unsupported)?;
        self.gate
            .with_mutation(id, || writer.activate(id, summary, change))
            .await
    }
}
