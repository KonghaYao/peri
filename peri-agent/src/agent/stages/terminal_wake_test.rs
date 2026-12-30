use crate::agent::async_tasks::{
    BackgroundTask, BackgroundTaskStatus, BgCancelHandle, BgTaskKind, TaskManager,
};
use crate::agent::events::BackgroundTaskResult;
use crate::agent::react::{ReactLLM, Reasoning, StreamingContext};

use crate::agent::stages::context::StageContext;
use crate::agent::stages::LoopResult;
use crate::messages::BaseMessage;
use crate::session::queue::MessageSource;
use crate::session::FrozenContext;

use std::sync::atomic::{AtomicBool as TestAtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

struct FinalAnswerLlm {
    calls: Arc<TestAtomicBool>,
}

#[async_trait::async_trait]
impl ReactLLM for FinalAnswerLlm {
    async fn generate_reasoning(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn crate::tools::BaseTool],
        _streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        self.calls.store(true, AtomicOrdering::SeqCst);
        Ok(Reasoning::with_answer("", "done"))
    }

    fn model_name(&self) -> String {
        "terminal-wake-test".to_string()
    }
}

fn make_task(id: &str) -> BackgroundTask {
    BackgroundTask {
        id: id.to_string(),
        agent_name: "test-agent".to_string(),
        prompt_summary: "terminal wake test".to_string(),
        status: BackgroundTaskStatus::Running,
        started_at: std::time::Instant::now(),
        chrono_started_at: chrono::Utc::now(),
        kind: BgTaskKind::Agent,
        cancel_handle: BgCancelHandle::Abort(tokio::spawn(async {})),
        cancel_token: None,
        pid: None,
        output_preview: None,
        agent_inbox: None,
        initiator_session_id: None,
        owner_session_id: None,
        owner_identity: None,
    }
}

#[tokio::test]
async fn only_delivery_starts_new_work_after_exit_or_stop() {
    let manager = Arc::new(TaskManager::new());
    let registration = manager.register_with_kind(make_task("bg-queued")).unwrap();
    let session = crate::session::Session::new(
        Arc::from("/tmp/terminal-wake-test"),
        FrozenContext::builder().build(),
        None,
    );
    let llm_called = Arc::new(TestAtomicBool::new(false));
    let attempt = || {
        StageContext::builder(
            session.start_attempt(),
            session.transcript(),
            session.queue().clone(),
        )
        .with_llm(Arc::new(FinalAnswerLlm {
            calls: llm_called.clone(),
        }))
        .with_task_manager(manager.clone())
        .build()
    };
    let run = |ctx| crate::agent::stages::run_react_loop(ctx, 1);
    let first = tokio::time::timeout(std::time::Duration::from_secs(1), run(attempt()))
        .await
        .unwrap();
    assert!(matches!(first, LoopResult::Completed));
    let stopped = attempt();
    stopped.session.turn.cancel_token.cancel();
    assert!(matches!(run(stopped).await, LoopResult::Interrupted));
    assert_eq!(manager.active_count(), 1);
    assert!(manager.complete(&registration, completion_result("bg-queued")));
    assert!(matches!(run(attempt()).await, LoopResult::Completed));
    assert!(!llm_called.load(AtomicOrdering::SeqCst));
    let inbox = Arc::new(crate::agent::session::SessionInbox::new(Arc::new(
        session.queue().clone(),
    )));
    inbox.handle().push_defer_sync(
        MessageSource::SubAgentComplete,
        BaseMessage::human("background done"),
    );
    assert!(matches!(run(attempt()).await, LoopResult::Completed));
    assert!(llm_called.swap(false, AtomicOrdering::SeqCst));
    assert!(matches!(run(attempt()).await, LoopResult::Completed));
    assert!(!llm_called.load(AtomicOrdering::SeqCst));
}

fn completion_result(task_id: &str) -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: task_id.to_string(),
        agent_name: "test-agent".to_string(),
        prompt_summary: "terminal wake test".to_string(),
        success: true,
        output: "done".to_string(),
        tool_calls_count: 0,
        duration_ms: 1,
        child_thread_id: None,
        timed_out: false,
        subagent_failure: None,
        shell_output: None,
    }
}
