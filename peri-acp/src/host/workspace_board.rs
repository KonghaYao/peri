//! Session lifecycle and executor admission for the local vb MCP child.
use std::sync::Arc;
use std::time::Duration;

use super::SessionEnvironment;
use crate::host::board_consumer::BoardTaskConsumer;
use crate::host::workflow_agent::{workflow_publish_hook, Wiring};
use peri_acp_types::workflow::AgentExecutor;
use peri_agent::agent::profile::{
    ChildAdmit, ChildProfile, ExecutionProfile, OutputMode, ProtocolTools, TerminatingTools,
};

impl SessionEnvironment {
    /// Workers may read and reply without ending the run. Only the host settles claims.
    pub(crate) fn board_wiring(&self) -> Wiring {
        Wiring {
            progress: None,
            broker: Some(Arc::clone(&self.interaction_router)
                as Arc<dyn peri_acp_types::interaction::UserInteractionBroker>),
            profile: ExecutionProfile {
                publication: Some(workflow_publish_hook(&self.cfg.controller)),
                child: ChildProfile {
                    admit: ChildAdmit::Board,
                },
                output: OutputMode::Raw,
                protocol_tools: ProtocolTools {
                    terminating: TerminatingTools::Named(Vec::new()),
                    ..Default::default()
                },
                ..Default::default()
            },
        }
    }

    pub(crate) fn board_consumer_ready(&self) -> bool {
        self.board_consumer
            .lock()
            .as_ref()
            .is_some_and(BoardTaskConsumer::ready)
    }

    pub(crate) async fn start_board_consumer(
        &self,
        executor: Arc<dyn AgentExecutor>,
    ) -> Result<bool, String> {
        #[cfg(test)]
        if let Some(outcome) = board_consumer_test_hook::take_outcome() {
            return outcome.map(|()| true).map_err(str::to_owned);
        }
        let Some(input) = self.board_input.as_ref() else {
            return Ok(false);
        };
        if self.board_consumer.lock().is_some() {
            return Ok(true);
        }
        let pool = self.cfg.mcp_pool.clone().ok_or("Board has no MCP pool")?;
        let mode = self
            .cfg
            .session_manager
            .coordinator_mode_for(&self.session_id)
            .ok_or("Board session unavailable")?;
        let inbox = self
            .cfg
            .session_manager
            .session_inbox_for(&self.session_id)
            .ok_or("Board session inbox unavailable")?;
        // A queued claim can arrive immediately. Child isolation also requires
        // the local workspace, whose tools may settle after the stdio child.
        let ready = || pool.has_instance("board") && pool.has_instance("workspace");
        let deadline = peri_time::monotonic_now() + Duration::from_secs(10);
        while !ready() {
            let snapshot = pool.snapshot();
            match snapshot["systemPhase"].as_str() {
                Some("settled") if ready() => break,
                Some("pending") if peri_time::monotonic_now() < deadline => {
                    peri_time::sleep(Duration::from_millis(10)).await;
                }
                _ => return Err("Board requires the vb stdio server and local workspace".into()),
            }
        }
        executor.bind_execution_manager(self.task_manager())?;
        let consumer = BoardTaskConsumer::start(
            pool,
            input.dir.clone(),
            executor,
            inbox.handle(),
            mode,
            self.session_id.clone(),
            Arc::downgrade(&self.interaction_router),
        )
        .await?;
        *self.board_consumer.lock() = Some(consumer);
        Ok(true)
    }

    pub(crate) async fn stop_board_consumer(&self) {
        let draining = self
            .board_consumer
            .lock()
            .as_ref()
            .map(BoardTaskConsumer::stop);
        if let Some(draining) = draining {
            draining.await;
            self.board_consumer.lock().take();
        }
    }
}

#[cfg(test)]
#[path = "workspace_board_test.rs"]
pub(crate) mod board_consumer_test_hook;
