//! Verify the messages at the model boundary, across distinct cold executors.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport};
use peri_acp_types::session_resources::{BindingState, SessionResources};
use peri_acp_types::thread::{AgentStatus, WorkState};
use peri_acp_types::workflow::{AgentExecutor, AgentRunResult, BoardWorker};
use peri_model::{Model, ModelMessage, ModelRequest};

use super::settlement_tests::{params, workflow_context, DoneModel, NoopFactory, CWD, PARENT};
use super::WorkflowAgentExecutor;
use crate::agent::profile::ChildAdmit;
use crate::session::test_resources::mock::MockSessionResources;

struct Pool;

#[async_trait::async_trait]
impl McpPoolPort for Pool {
    fn register_board_child(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    async fn close_agent_session_scope(self: Arc<Self>, _: &str) -> Result<(), String> {
        Ok(())
    }

    async fn shutdown(&self) -> McpPoolShutdownReport {
        panic!("closing a worker must leave the coordinator pool alive")
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}

#[derive(Default)]
struct Recorder(parking_lot::Mutex<Vec<ModelRequest>>);

#[async_trait::async_trait]
impl Model for Recorder {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        DoneModel.capabilities()
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        let first = {
            let mut requests = self.0.lock();
            requests.push(request.clone());
            requests.len() == 1
        };
        if first {
            return Err(peri_model::ModelError::http_status(
                400,
                "fixture",
                None::<&str>,
            ));
        }
        DoneModel.stream(request, cancellation).await
    }
}

fn worker() -> BoardWorker {
    BoardWorker {
        thread_id: uuid::Uuid::now_v7().to_string(),
        task_id: "task-42".into(),
        original_parent_id: PARENT.into(),
        resume: false,
        guard: Arc::new(()),
        progress: Arc::new(|_| {}),
        on_created: Arc::new(|_| Ok(())),
    }
}

async fn run(
    resources: &Arc<MockSessionResources>,
    parent: &str,
    model: Arc<dyn Model>,
    worker: BoardWorker,
    prompt: &str,
) -> AgentRunResult {
    let mut ctx = workflow_context(CWD.into(), resources.clone(), model);
    ctx.session_id = Some(parent.into());
    ctx.profile.child.admit = ChildAdmit::Board;
    ctx.profile.output = crate::agent::profile::OutputMode::Raw;
    ctx.profile.publication = Some(Arc::new(|_, _, _| {
        panic!("Board workers must not publish private subagent events")
    }));
    ctx.middleware_factory = Arc::new(NoopFactory(Some(Arc::new(Pool))));
    let mut assignment = params();
    assignment.prompt = prompt.to_owned();
    assignment.run_id = uuid::Uuid::now_v7().to_string();
    WorkflowAgentExecutor::new(ctx)
        .execute_board(assignment, vec![], worker)
        .await
}

#[tokio::test]
async fn cold_retry_and_review_keep_history_after_coordinator_changes() {
    let store = MockSessionResources::new();
    store.register_bound_session(PARENT, CWD);
    let model = Arc::new(Recorder::default());
    let mut worker = worker();
    let created = Arc::new(AtomicUsize::new(0));
    let counter = created.clone();
    worker.on_created = Arc::new(move |parent| {
        assert_eq!(parent, PARENT);
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let first = run(&store, PARENT, model.clone(), worker.clone(), "remember R7").await;
    assert!(matches!(first, AgentRunResult::Dead { .. }), "{first:?}");
    let id = worker.thread_id.clone();
    assert_eq!(
        store.load_meta(&id).await.expect("child").agent_status,
        AgentStatus::Error
    );
    let BindingState::Bound(binding) = store
        .load_session_binding(&PARENT.into())
        .await
        .expect("binding")
    else {
        panic!("unbound parent")
    };
    store.register_session_with_binding("other-root", CWD, binding);
    store
        .append_message(
            &id,
            crate::messages::BaseMessage::ai_with_tool_calls(
                "dangling",
                vec![crate::messages::ToolCallRequest::new(
                    "orphan",
                    "Read",
                    serde_json::json!({}),
                )],
            ),
        )
        .await
        .expect("interrupted tool request");
    worker.resume = true;
    for prompt in ["retry now", "review requested changes"] {
        let result = run(&store, "other-root", model.clone(), worker.clone(), prompt).await;
        assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    }
    assert_eq!(created.load(Ordering::SeqCst), 1);
    let meta = store.load_meta(&id).await.expect("child");
    assert_eq!(meta.parent_thread_id.as_deref(), Some(PARENT));
    assert_eq!(meta.title.as_deref(), Some("workflow:board:task:task-42"));
    assert_eq!(meta.agent_status, AgentStatus::Done);
    assert_eq!(meta.work_state, WorkState::Idle);
    assert_eq!(store.threads().iter().filter(|m| m.hidden).count(), 1);
    let calls = model.0.lock();
    assert_eq!(calls.len(), 3);
    for call in calls.iter() {
        assert_eq!(call.session_id.as_ref(), Some(&id));
    }
    let messages = calls[2]
        .messages
        .iter()
        .filter_map(ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!messages.contains("dangling"), "{messages}");
    for text in [
        "remember R7",
        "retry now",
        "done",
        "review requested changes",
    ] {
        assert_eq!(messages.matches(text).count(), 1, "{messages}");
    }
}

#[tokio::test]
async fn missing_or_wrong_binding_never_starts_another_session() {
    let store = MockSessionResources::new();
    store.register_bound_session(PARENT, CWD);
    store.register_bound_session("unrelated-workspace", CWD);
    let mut w = worker();
    w.resume = true;
    let model = Arc::new(DoneModel);
    let missing = run(&store, PARENT, model.clone(), w.clone(), "never").await;
    assert!(matches!(missing, AgentRunResult::Dead { .. }));
    assert_eq!(store.threads().len(), 2);
    w.resume = false;
    let ok = run(&store, PARENT, model.clone(), w.clone(), "original").await;
    assert!(matches!(ok, AgentRunResult::Ok { .. }), "{ok:?}");
    w.resume = true;
    let unrelated = run(
        &store,
        "unrelated-workspace",
        model.clone(),
        w.clone(),
        "never",
    )
    .await;
    assert!(matches!(unrelated, AgentRunResult::Dead { .. }));
    w.original_parent_id = "not-original".to_owned();
    let forged = run(&store, PARENT, model.clone(), w.clone(), "never").await;
    assert!(matches!(forged, AgentRunResult::Dead { .. }));
    w.original_parent_id = PARENT.to_owned();
    w.task_id = "other-task".into();
    let foreign = run(&store, PARENT, model, w.clone(), "never").await;
    assert!(matches!(foreign, AgentRunResult::Dead { .. }));
    assert_eq!(store.threads().len(), 3);
    assert_eq!(
        store
            .load_meta(&w.thread_id)
            .await
            .expect("child")
            .agent_status,
        AgentStatus::Done
    );
}

#[tokio::test]
async fn interrupted_creation_reuses_existing_child_and_retries_marker() {
    let store = MockSessionResources::new();
    store.register_bound_session(PARENT, CWD);
    let mut w = worker();
    // A different coordinator reserved the ID, then stopped before the
    // worker existed. The durable child is born under the new coordinator.
    w.original_parent_id = "stale-reservation".to_owned();
    w.on_created = Arc::new(|parent| {
        assert_eq!(parent, PARENT);
        Err("marker failed".into())
    });
    let blocked = run(&store, PARENT, Arc::new(DoneModel), w.clone(), "first").await;
    assert!(matches!(blocked, AgentRunResult::Dead { .. }));
    let id = w.thread_id.clone();
    let meta = store.load_meta(&id).await.expect("saved before marker");
    store
        .update_thread_status(&id, "active")
        .await
        .expect("crash");
    let created = Arc::new(AtomicUsize::new(0));
    let counter = created.clone();
    w.on_created = Arc::new(move |parent| {
        assert_eq!(parent, PARENT);
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let retry = run(&store, PARENT, Arc::new(DoneModel), w, "retry").await;
    assert!(matches!(retry, AgentRunResult::Ok { .. }), "{retry:?}");
    assert_eq!(created.load(Ordering::SeqCst), 1);
    assert_eq!(
        store.load_meta(&id).await.expect("child").created_at,
        meta.created_at
    );
}

#[tokio::test]
async fn cancellation_releases_the_lock_after_cold_settlement_and_allows_retry() {
    struct Guard(Arc<tokio::sync::Notify>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    let store = MockSessionResources::new();
    store.register_bound_session(PARENT, CWD);
    let mut w = worker();
    let first = run(&store, PARENT, Arc::new(DoneModel), w.clone(), "first").await;
    assert!(matches!(first, AgentRunResult::Ok { .. }), "{first:?}");
    w.resume = true;
    let entered = Arc::new(tokio::sync::Notify::new());
    let released = Arc::new(tokio::sync::Notify::new());
    let gated = Arc::new(super::settlement_tests::GatedModel {
        entered: entered.clone(),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let mut attempt = w.clone();
    attempt.guard = Arc::new(Guard(released.clone()));
    let copy = store.clone();
    let task =
        tokio::spawn(async move { run(&copy, PARENT, gated, attempt, "interrupt this").await });
    let timeout = std::time::Duration::from_secs(15);
    tokio::time::timeout(timeout, entered.notified())
        .await
        .expect("resumed model request");
    task.abort();
    let _ = task.await;
    tokio::time::timeout(timeout, released.notified())
        .await
        .expect("release task lock");
    let meta = store.load_meta(&w.thread_id).await.expect("child");
    assert_eq!(meta.agent_status, AgentStatus::Cancelled);
    assert_eq!(meta.work_state, WorkState::Stopped);
    let retry = run(&store, PARENT, Arc::new(DoneModel), w.clone(), "retry now").await;
    assert!(matches!(retry, AgentRunResult::Ok { .. }), "{retry:?}");
    let meta = store.load_meta(&w.thread_id).await.expect("child");
    assert_eq!(meta.agent_status, AgentStatus::Done);
    assert_eq!(meta.work_state, WorkState::Idle);
}
