use peri_acp_types::session::MqInput;
use peri_acp_types::session_resources::SessionResourceResult;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::workspace_execution::{ExecutionReceipt, ExecutionWriter};

#[async_trait::async_trait]
impl ExecutionWriter for super::SessionResourcesImpl {
    async fn commit_execution(
        &self,
        id: &ThreadId,
        receipt: &ExecutionReceipt,
        notice: MqInput,
    ) -> SessionResourceResult<()> {
        let writer = self
            .gate
            .data()
            .execution_writer()
            .ok_or_else(crate::sessions::failure::unsupported)?;
        self.gate
            .with_mutation(id, || writer.commit_execution(id, receipt, notice))
            .await
    }
}
