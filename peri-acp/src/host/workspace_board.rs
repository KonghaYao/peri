//! The MCP board view belongs to this session. Project storage and the
//! background clock are shared inside the package and outlive this consumer.
use std::sync::Arc;
use std::time::Duration;

use super::SessionEnvironment;
use crate::host::board_consumer::BoardTaskConsumer;
use crate::host::workflow_agent::{workflow_publish_hook, Wiring};
use peri_acp_types::workflow::AgentExecutor;
use peri_agent::agent::profile::{
    ChildAdmit, ChildProfile, ExecutionProfile, OutputMode, ProtocolTools,
};

impl SessionEnvironment {
    /// Board 侧执行器装配输入：注册 Board child、向父会话发布子运行事件、
    /// 原始文本输出、仅 `BoardSubmit` 成功终止；审批沿用本会话交互 router。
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
                protocol_tools: ProtocolTools::board_submit(),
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
        let deadline = peri_time::monotonic_now() + Duration::from_secs(10);
        while !pool.has_instance("board") {
            let snapshot = pool.snapshot();
            match snapshot["systemPhase"].as_str() {
                Some("settled") if pool.has_instance("board") => break,
                Some("pending") if peri_time::monotonic_now() < deadline => {
                    peri_time::sleep(Duration::from_millis(10)).await;
                }
                _ => return Err("Board consumer could not bind the builtin board instance".into()),
            }
        }
        executor.bind_execution_manager(self.task_manager())?;
        let consumer = BoardTaskConsumer::start(
            pool,
            input.consumer_token(),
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
