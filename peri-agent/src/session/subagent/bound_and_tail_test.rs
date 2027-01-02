//! Bound subagent identity and background tail behavior.

use crate::agent::async_tasks::TaskManager;
use crate::messages::{BaseMessage, ContentBlock};

use crate::session::subagent::tests::EmptyChainAssembler;
use crate::session::subagent::tests::TailChunkLLM;
use crate::session::subagent::tests::TailOutcome;

use crate::session::subagent::SessionFactory;
use crate::session::subagent::SubagentCancelPolicy;
use crate::session::subagent::SubagentSpawnConfig;
use crate::session::test_resources::mock::MockSessionResources;
use crate::session::FrozenContext;
use crate::session::Session;
use peri_acp_types::identity::AgentId;
use peri_acp_types::session_resources::FrozenSnapshotBytes;
use peri_acp_types::session_resources::SessionResources as _;
use peri_acp_types::tasks::TaskManager as _;
use peri_acp_types::thread::AgentStatus;
use std::sync::Arc;

#[derive(Clone, Default)]
struct LogBuffer(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

fn matching_log(logs: &LogBuffer, message: &str) -> String {
    let text =
        String::from_utf8(logs.0.lock().clone()).expect("the fixture text must be valid UTF-8");
    let lines: Vec<_> = text.lines().filter(|line| line.contains(message)).collect();
    assert_eq!(lines.len(), 1, "日志必须恰好出现一次：{text}");
    // --nocapture 时输出实际捕获行，便于核验字段；不安装全局 subscriber。
    std::io::Write::write_all(&mut std::io::stdout(), format!("{}\n", lines[0]).as_bytes())
        .expect("the write all fixture result is required for this assertion");
    lines[0].to_owned()
}

async fn wait_execution_idle(manager: &TaskManager) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !manager.is_execution_idle() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("后台执行必须确认停止，不能遗留 owned 不确定性");
}

#[tokio::test(flavor = "current_thread")]
async fn background_subagent_panic_settles_and_logs() {
    for with_callback in [false, true] {
        let (logs, _capture) = capture_logs();
        let manager = Arc::new(TaskManager::new());
        let mut config = tail_spawn_config(MockSessionResources::new(), TailOutcome::Completed);
        config.task_manager = Some(manager.clone());
        config.on_subagent_start = Some(Arc::new(|_, _, _| panic!("后台执行测试 panic")));
        let results = Arc::new(parking_lot::Mutex::new(Vec::new()));
        if with_callback {
            let results = results.clone();
            config.on_bg_complete = Some(Arc::new(move |result, _| {
                results.lock().push(result.clone());
                Ok(())
            }));
        }
        let spawned = SessionFactory::spawn_subagent(None, config)
            .await
            .expect("the spawn subagent fixture result is required for this assertion");
        let task_id = spawned.task_id.clone();
        wait_execution_idle(&manager).await;
        assert_eq!(manager.active_count(), 0);
        assert_eq!(manager.snapshot().tasks[0].status, "failed");
        if with_callback {
            let results = results.lock();
            assert_eq!(results.len(), 1);
            assert!(!results[0].success);
            assert_eq!(results[0].task_id, task_id);
            assert_eq!(
                results[0].child_thread_id.as_deref(),
                Some(spawned.child_thread_id.as_str())
            );
        }
        let line = matching_log(&logs, "background subagent execution panicked");
        assert!(line.contains("ERROR"));
        assert!(line.contains(&format!("task_id={task_id}")));
        assert!(line.contains(&format!("thread_id={}", spawned.child_thread_id)));
        assert!(!String::from_utf8(logs.0.lock().clone())
            .expect("the clone fixture result is required for this assertion")
            .contains("scope still uncertain"));
        manager.begin_session_close();
        assert!(manager.wait_session_close().await);
        assert!(manager.session_close_settled());
        assert!(manager.is_execution_idle());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn subagent_terminal_write_failure_logs_and_background_reports_failure() {
    let (logs, _capture) = capture_logs();
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    let stopped_store = store.clone();
    config.on_subagent_stop = Some(Arc::new(move |_, _, _, _, _| {
        // 只在最后的状态 patch 前注入失败，不干扰执行与持久化结算。
        stopped_store.restrict_to_history_read_only();
    }));
    let delivered = Arc::new(parking_lot::Mutex::new(Vec::new()));
    config.task_manager = Some(manager.clone());
    let delivered_sink = delivered.clone();
    config.on_bg_complete = Some(Arc::new(move |result, _| {
        delivered_sink.lock().push(result.success);
        Ok(())
    }));
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("后台注册应成功，终态失败经结果交付");
    wait_execution_idle(&manager).await;
    assert_eq!(*delivered.lock(), vec![false]);
    assert_eq!(manager.snapshot().tasks[0].status, "failed");
    let line = matching_log(&logs, "subagent terminal status write failed");
    assert!(line.contains(&format!("thread_id={}", spawned.child_thread_id)));
    assert!(line.contains("ERROR"));
    let error = peri_acp_types::session_resources::SessionResourceError::new(
        peri_acp_types::session_resources::SessionResourceErrorKind::Unsupported,
    );
    assert!(line.contains(&format!("error={error}")));
}

#[tokio::test]
async fn test_bound_subagent_resume_requires_same_root_but_allows_siblings() {
    // 真门面：绑定、父子链都由真实实现提供（不可用 mock 自证）。
    let repo = crate::session::test_resources::git_repository();
    let db = tempfile::tempdir().expect("the temporary test directory must be available");
    let store: Arc<dyn peri_acp_types::session_resources::SessionResources> = Arc::new(
        peri_resources::sessions::SessionResourcesImpl::open(db.path().join("sessions.db"))
            .await
            .expect("the temporary session store fixture must open successfully"),
    );
    let workspace = store
        .resolve_workspace(repo.path())
        .await
        .expect("the resolve workspace fixture result is required for this assertion");
    let cwd = workspace
        .cwd
        .to_str()
        .expect("the fixture text must be valid UTF-8");
    let root_a_id =
        crate::session::subagent::tests::create_bound_root(&store, &workspace, None).await;
    let root_b_id =
        crate::session::subagent::tests::create_bound_root(&store, &workspace, None).await;
    // child 的 frozen 必须是直接父会话已保存快照的逐字节副本（门面在 save_child 内校验）。
    let frozen = FrozenSnapshotBytes::new("{\"version\":1,\"root\":true}");
    let child_id =
        crate::session::subagent::tests::save_bound_child(&store, &workspace, &root_a_id, &frozen)
            .await;
    let sibling_id =
        crate::session::subagent::tests::save_bound_child(&store, &workspace, &root_a_id, &frozen)
            .await;
    let caller_b = Session::new(
        Arc::from(cwd),
        FrozenContext::builder().build(),
        Some(root_b_id),
    );
    let mut config = crate::session::subagent::tests::resume_config(
        MockSessionResources::new(),
        child_id.clone(),
    );
    config.session_resources = Arc::clone(&store);
    let error = crate::session::subagent::tests::resume_err(Some(&caller_b), config).await;
    assert!(error.contains("another root session"), "{error}");
    assert_eq!(
        store
            .load_session_meta(&child_id)
            .await
            .expect("the load session meta fixture result is required for this assertion")
            .agent_status,
        AgentStatus::Done
    );
    let sibling = Session::new(
        Arc::from(cwd),
        FrozenContext::builder().build(),
        Some(sibling_id),
    );
    let mut config = crate::session::subagent::tests::resume_config(
        MockSessionResources::new(),
        child_id.clone(),
    );
    config.session_resources = Arc::clone(&store);
    SessionFactory::resume_subagent(Some(&sibling), config)
        .await
        .expect("same-root siblings can resume");
    crate::session::subagent::tests::wait_status_settled(&*store, &child_id).await;
    assert_eq!(
        store
            .load_session_meta(&child_id)
            .await
            .expect("the load session meta fixture result is required for this assertion")
            .agent_status,
        AgentStatus::Done
    );
}

/// 构造已绑定父会话的后台子 agent 配置。
fn tail_spawn_config(
    store: Arc<MockSessionResources>,
    outcome: TailOutcome,
) -> SubagentSpawnConfig {
    // child 落库继承已绑定父会话的 binding 与 frozen，夹具显式建立这些事实。
    store.register_bound_session("tail-parent", "/tmp/tail-fixture");
    SubagentSpawnConfig {
        agent_name: "tail-agent".into(),
        prompt: "task".into(),
        parent_messages: Vec::new(),
        cancel_policy: SubagentCancelPolicy::Independent,
        max_iterations: 10,
        fork_directive_kind: None,
        skill_names: Vec::new(),
        llm: crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(TailChunkLLM(outcome)),
            "fixture-scripted",
        ),
        chain_assembler: Arc::new(EmptyChainAssembler),
        tools: Vec::new(),
        tool_filter: Arc::new(|_| true),
        system_prompt: None,
        tool_invocation_resolver: None,
        compact_config: None,
        context_budget: None,
        compact_llm: None,
        session_resources: Some(store),
        event_handler: None,
        bg_event_sender: None,
        task_manager: None,
        on_bg_complete: None,
        langfuse_bridge: None,
        on_subagent_start: None,
        on_subagent_stop: None,
        register_runtime: None,
        deregister_runtime: None,
        parent_agent_id: Some(AgentId::new()),
        parent_tool_call_id: None,
        cancel_token: None,
        cwd: Some("/tmp/tail-fixture".into()),
        parent_thread_id: Some("tail-parent".into()),
        frozen_claude_md: None,
        frozen_claude_local_md: None,
        frozen_skill_summary: None,
        frozen_date: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn named_children_skip_parent_image_history_in_parallel() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let parent = Session::new(
        Arc::from("/tmp/tail-fixture"),
        FrozenContext::builder().build(),
        Some("tail-parent".into()),
    );
    let configs: Vec<_> = (0..4)
        .map(|i| {
            let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
            config.agent_name = format!("worker-{i}");
            config.task_manager = Some(manager.clone());
            config
        })
        .collect();
    let image = ContentBlock::image_base64("image/png", "AAAA".repeat(65_536));
    let message = BaseMessage::human(vec![image]);
    parent.transcript().write().append(message.clone());
    store
        .append_message(&"tail-parent".to_owned(), message)
        .await
        .expect("parent image must be persisted");
    store.fail_snapshot_load_at(1);
    *store.child_save_barrier.lock().expect("child save barrier") =
        Some(Arc::new(tokio::sync::Barrier::new(configs.len())));
    let pending = configs
        .into_iter()
        .map(|config| SessionFactory::spawn_subagent(Some(&parent), config));
    let children = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        futures::future::try_join_all(pending),
    )
    .await
    .expect("all four child creations must overlap at save_child")
    .expect("named children only need the parent binding, metadata and frozen state");
    wait_execution_idle(&manager).await;
    assert_eq!(store.snapshot_reads(), 0);
    assert_eq!(children.len(), 4);
    for child in children {
        assert_eq!(child.session.transcript().read().ancestor_len(), 0);
        let meta = store
            .load_session_meta(&child.child_thread_id)
            .await
            .expect("persisted worker");
        assert_eq!(meta.parent_thread_id.as_deref(), Some("tail-parent"));
        assert_eq!(meta.agent_status, AgentStatus::Done);
    }
}

#[tokio::test]
async fn fork_rejects_duplicate_inherited_ids_before_child_creation() {
    use peri_acp_types::store::history::HistoryError;

    for persisted in [false, true] {
        let store = MockSessionResources::new();
        let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
        config.fork_directive_kind = Some(crate::session::subagent::ForkDirectiveKind::Fork);
        if !persisted {
            config.session_resources = None;
        }
        let message = BaseMessage::human("canonical");
        let id = message.id();
        config.parent_messages = vec![message, BaseMessage::human("alias").with_message_id(id)];
        let Err(error) = SessionFactory::spawn_subagent(None, config).await else {
            panic!("a duplicate message ID must not create a child");
        };
        assert_eq!(
            error.downcast_ref::<HistoryError>(),
            Some(&HistoryError::DuplicateId { id })
        );
        assert_eq!(store.snapshot_reads(), 0);
        assert_eq!(store.threads().len(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_guard_accepts_same_directory_with_trailing_separator() {
    // session/resume 恢复后的 live cwd 带尾分隔符，父快照保留创建时的无分隔符形态。
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.task_manager = Some(manager.clone());
    config.cwd = Some("/tmp/tail-fixture/".into());
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    wait_execution_idle(&manager).await;
    let child = store
        .load_meta(&spawned.child_thread_id)
        .await
        .expect("the load meta fixture result is required for this assertion");
    assert_eq!(child.cwd, "/tmp/tail-fixture/");
    assert_eq!(
        store
            .load_session_binding(&spawned.child_thread_id)
            .await
            .expect("the load session binding fixture result is required for this assertion"),
        store
            .load_session_binding(&"tail-parent".to_owned())
            .await
            .expect("the to owned fixture result is required for this assertion")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_guard_accepts_subdirectory_session_path() {
    // sessionPath 非空：父会话 cwd 是工作区子目录，派发继承同一目录。
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.task_manager = Some(manager.clone());
    store.register_bound_session("tail-parent", "/tmp/tail-fixture/sub");
    config.cwd = Some("/tmp/tail-fixture/sub".into());
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    wait_execution_idle(&manager).await;
    let child = store
        .load_meta(&spawned.child_thread_id)
        .await
        .expect("the load meta fixture result is required for this assertion");
    assert_eq!(child.cwd, "/tmp/tail-fixture/sub");
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_guard_rejects_different_directory() {
    let store = MockSessionResources::new();
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.cwd = Some("/tmp/tail-fixture/sub".into());
    let error = match SessionFactory::spawn_subagent(None, config).await {
        Ok(_) => panic!("different execution directory must be rejected"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("session execution binding does not match the requested environment"),
        "unexpected error: {error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn subagent_start_uses_model_call_identity_for_spawn_and_resume() {
    use crate::agent::events::{ExecutorEvent, FnEventHandler};
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let capture = events.clone();
    let handler = Arc::new(FnEventHandler(move |event| capture.lock().push(event)));
    let (event_sender, mut event_receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.parent_tool_call_id = Some("spawn-model-call".into());
    config.event_handler = Some(handler.clone());
    config.bg_event_sender = Some(event_sender.clone());
    config.task_manager = Some(manager.clone());
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    wait_execution_idle(&manager).await;
    let parent = Session::new(
        Arc::from("/tmp/tail-fixture"),
        FrozenContext::builder().build(),
        Some("tail-parent".into()),
    );
    let mut config = crate::session::subagent::tests::resume_config(
        store.clone(),
        spawned.child_thread_id.clone(),
    );
    config.parent_tool_call_id = Some("resume-model-call".into());
    config.event_handler = Some(handler);
    config.bg_event_sender = Some(event_sender);
    config.task_manager = Some(manager.clone());
    SessionFactory::resume_subagent(Some(&parent), config)
        .await
        .expect("the resume subagent fixture result is required for this assertion");
    wait_execution_idle(&manager).await;
    while let Ok(event) = event_receiver.try_recv() {
        events.lock().push(event);
    }
    let starts: Vec<_> = events
        .lock()
        .iter()
        .filter_map(|event| match event.payload() {
            ExecutorEvent::SubagentStarted {
                parent_tool_call_id,
                instance_id,
                is_background,
                ..
            } => Some((
                parent_tool_call_id.clone(),
                instance_id.clone(),
                *is_background,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts,
        vec![
            (
                Some("spawn-model-call".into()),
                spawned.child_thread_id.clone(),
                true
            ),
            (
                Some("resume-model-call".into()),
                spawned.child_thread_id,
                true
            ),
        ]
    );
}

struct TailPanicBridge {
    stops: Arc<std::sync::atomic::AtomicUsize>,
    panic_on_chunk: bool,
    lifecycle_turns: Arc<parking_lot::Mutex<Vec<peri_acp_types::identity::AttemptId>>>,
}

impl crate::agent::LangfuseBridgeLike for TailPanicBridge {
    fn process_render_event(&self, event: &crate::agent::events_v2::RenderEvent) {
        if self.panic_on_chunk
            && matches!(
                event,
                crate::agent::events_v2::RenderEvent::TextChunk { .. }
            )
        {
            panic!("tail forwarding fixture panic");
        }
    }
    fn process_observe_event(&self, event: &crate::agent::events_v2::ObserveEvent) {
        if let crate::agent::events_v2::ObserveEvent::SubagentStart { attempt_id, .. }
        | crate::agent::events_v2::ObserveEvent::SubagentStop { attempt_id, .. } = event
        {
            self.lifecycle_turns.lock().push(attempt_id.clone());
        }
        if matches!(
            event,
            crate::agent::events_v2::ObserveEvent::SubagentStop { .. }
        ) {
            self.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

async fn assert_background_tail_completion(outcome: TailOutcome, panic_forwarder: bool) {
    use crate::agent::events::{BackgroundTaskResult, ExecutorEvent};
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
    let event_rx = Arc::new(parking_lot::Mutex::new(event_rx));
    let (complete_tx, complete_rx) = tokio::sync::oneshot::channel();
    let complete_tx = parking_lot::Mutex::new(Some(complete_tx));
    let callback_rx = event_rx.clone();
    let callback_manager = manager.clone();
    let bridge_stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let lifecycle_turns = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let mut config = tail_spawn_config(store.clone(), outcome);
    config.task_manager = Some(manager.clone());
    config.bg_event_sender = Some(event_tx);
    config.langfuse_bridge = Some(Arc::new(TailPanicBridge {
        stops: bridge_stops.clone(),
        panic_on_chunk: panic_forwarder,
        lifecycle_turns: lifecycle_turns.clone(),
    }));
    config.on_bg_complete = Some(Arc::new(move |result: &BackgroundTaskResult, _| {
        let mut events = Vec::new();
        while let Ok(event) = callback_rx.lock().try_recv() {
            events.push(event);
        }
        complete_tx
            .lock()
            .take()
            .expect("complete tx lock fixture must provide its pending value exactly once")
            .send((result.clone(), events, callback_manager.active_count()))
            .expect("complete tx lock test receiver must remain available for this delivery");
        Ok(())
    }));
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("后台注册成功");
    let (result, events, active_at_callback) =
        tokio::time::timeout(std::time::Duration::from_secs(5), complete_rx)
            .await
            .expect("关闭 producer 后必须完成排空，不能被 guard 持有死锁")
            .expect("the expect fixture result is required for this assertion");
    assert_eq!(active_at_callback, 1, "通知先于 TaskManager 终态");
    // 投递结论返回后终态才提交；结算可能落在阻塞池，等待它完成而不是假设同拍发生。
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while manager.active_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("真实执行收尾后任务结束");
    let turns = lifecycle_turns.lock();
    assert_eq!(turns.len(), if panic_forwarder { 1 } else { 2 });
    if !panic_forwarder {
        assert_eq!(
            turns[0], turns[1],
            "Started/Stopped use the same current turn"
        );
    }
    drop(turns);
    assert_eq!(
        result.child_thread_id.as_deref(),
        Some(spawned.child_thread_id.as_str())
    );
    let stop_index = events
        .iter()
        .position(|e| matches!(e.payload(), ExecutorEvent::SubagentStopped { .. }))
        .expect("必须配对 Stopped");
    let stop_origin = events[stop_index]
        .child_origin()
        .expect("terminal carries producer identity");
    assert_eq!(stop_origin.child_thread_id, spawned.child_thread_id);
    for event in &events[..=stop_index] {
        if !matches!(
            event.payload(),
            ExecutorEvent::SubagentStarted { .. }
                | ExecutorEvent::SubagentStopped { .. }
                | ExecutorEvent::TextChunk { .. }
                | ExecutorEvent::AiReasoning { .. }
                | ExecutorEvent::ToolStart { .. }
                | ExecutorEvent::ToolEnd { .. }
        ) {
            continue;
        }
        let origin = event
            .child_origin()
            .expect("child lifecycle and body carry identity");
        assert_eq!(origin.execution, stop_origin.execution);
        assert_eq!(origin.run_order, stop_origin.run_order);
        assert!(origin.sequence <= stop_origin.sequence);
    }
    let completed_index = events
        .iter()
        .position(|e| matches!(e.payload(), ExecutorEvent::BackgroundTaskCompleted(_)));
    let expected_success = matches!(outcome, TailOutcome::Completed) && !panic_forwarder;
    let expected_completed = expected_success || matches!(outcome, TailOutcome::Cancelled);
    if expected_completed {
        assert_eq!(
            completed_index,
            Some(stop_index + 1),
            "成功/协作取消时 Stopped 后紧接 Completed"
        );
    } else {
        assert!(
            completed_index.is_none(),
            "模型/转发错误通过 callback 和 TaskManager 交付，不合成 Completed 事件"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload(), ExecutorEvent::SubagentStopped { .. }))
            .count(),
        1
    );
    assert_eq!(
        completed_index.unwrap_or(stop_index),
        events.len() - 1,
        "callback 已收到所有事件，终态后不能有尾事件"
    );
    assert!(
        event_rx.lock().try_recv().is_err(),
        "callback 后没有滞留事件"
    );
    if !panic_forwarder {
        let chunk_index = events.iter().position(|e| matches!(e.payload(), ExecutorEvent::TextChunk { chunk, source_agent_id, .. } if chunk == "tail-chunk" && source_agent_id.as_deref() == Some(spawned.child_thread_id.as_str()))).expect("callback 必须收到末条增量");
        assert!(chunk_index < stop_index, "末条增量必须先于 Stopped");
    }
    assert_eq!(result.success, expected_success);
    assert!(
        matches!(events[stop_index].payload(), ExecutorEvent::SubagentStopped { is_error, .. } if *is_error != expected_success)
    );
    if let Some(completed_index) = completed_index {
        assert!(
            matches!(events[completed_index].payload(), ExecutorEvent::BackgroundTaskCompleted(completed) if completed.success == expected_success)
        );
    }
    let expected_status = match outcome {
        TailOutcome::Cancelled => "cancelled",
        TailOutcome::Completed if !panic_forwarder => "done",
        _ => "error",
    };
    assert_eq!(
        store.statuses().last().map(|(_, status)| status.as_str()),
        Some(expected_status)
    );
    if matches!(outcome, TailOutcome::ModelError) {
        assert!(
            result.subagent_failure.is_some(),
            "模型错误必须保留 typed failure"
        );
        assert!(result.output.contains("429"));
    }
    if panic_forwarder {
        assert_eq!(
            bridge_stops.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "失败的 forwarder 不得提前发布遥测 Stop"
        );
    }
    if panic_forwarder && matches!(outcome, TailOutcome::Completed) {
        assert!(result.output.contains("Subagent event forwarding failed"));
        assert_eq!(
            result
                .subagent_failure
                .as_ref()
                .map(|failure| failure.child_thread_id()),
            Some(spawned.child_thread_id.as_str())
        );
        assert!(matches!(
            events[stop_index].payload(),
            ExecutorEvent::SubagentStopped {
                subagent_failure: Some(failure),
                ..
            } if failure.child_thread_id() == spawned.child_thread_id
        ));
    }
}

/// [回归测试] background 曾丢弃 forwarder handle，callback 可在最后增量之前执行。
#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_drains_tail_before_completion() {
    assert_background_tail_completion(TailOutcome::Completed, false).await;
}

/// [回归测试] 模型失败也要排空尾事件；错误终态通过 callback 交付，保持 wire 契约。
#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_error_drains_tail_before_completion() {
    assert_background_tail_completion(TailOutcome::ModelError, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_cancel_drains_tail_before_completion() {
    assert_background_tail_completion(TailOutcome::Cancelled, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_forwarder_panic_is_failure() {
    assert_background_tail_completion(TailOutcome::Completed, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_forwarder_panic_preserves_model_failure() {
    assert_background_tail_completion(TailOutcome::ModelError, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_background_forwarder_panic_preserves_cancellation() {
    assert_background_tail_completion(TailOutcome::Cancelled, true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_terminal_bridge_panic_is_failure() {
    use crate::agent::events::{BackgroundTaskResult, ExecutorEvent};
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
    let event_rx = Arc::new(parking_lot::Mutex::new(event_rx));
    let (complete_tx, complete_rx) = tokio::sync::oneshot::channel();
    let complete_tx = parking_lot::Mutex::new(Some(complete_tx));
    let callback_rx = event_rx.clone();
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.task_manager = Some(manager.clone());
    config.bg_event_sender = Some(event_tx);
    config.langfuse_bridge = Some(Arc::new(TerminalPanicBridge));
    config.on_bg_complete = Some(Arc::new(move |result: &BackgroundTaskResult, _| {
        let mut events = Vec::new();
        while let Ok(event) = callback_rx.lock().try_recv() {
            events.push(event);
        }
        complete_tx
            .lock()
            .take()
            .expect("terminal bridge completion must be delivered once")
            .send((result.clone(), events))
            .expect("terminal bridge result receiver must remain available");
        Ok(())
    }));
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("后台注册成功，终态失败经结果交付");
    let (result, events) = tokio::time::timeout(std::time::Duration::from_secs(5), complete_rx)
        .await
        .expect("terminal bridge failure must complete the background task")
        .expect("the completion fixture result is required for this assertion");
    wait_execution_idle(&manager).await;
    assert!(!result.success);
    assert!(
        result
            .output
            .contains("Subagent terminal event forwarding failed"),
        "背景结果必须保留终态转发失败原因: {}",
        result.output
    );
    assert_eq!(
        result
            .subagent_failure
            .as_ref()
            .map(|failure| failure.child_thread_id()),
        Some(spawned.child_thread_id.as_str())
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event.payload(),
                ExecutorEvent::SubagentStopped { is_error: true, .. }
            ))
            .count(),
        1
    );
    assert_eq!(
        store
            .load_meta(&spawned.child_thread_id)
            .await
            .expect("the load meta fixture result is required for this assertion")
            .agent_status,
        AgentStatus::Error
    );
}

struct TerminalPanicBridge;

#[tokio::test]
async fn terminal_retry_does_not_clear_event_drain_failure() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let mut config = tail_spawn_config(store.clone(), TailOutcome::Completed);
    config.task_manager = Some(manager.clone());
    config.langfuse_bridge = Some(Arc::new(TerminalPanicBridge));
    store.fail_next_finalizations(2);
    let spawned = SessionFactory::spawn_subagent(None, config)
        .await
        .expect("start child");
    wait_execution_idle(&manager).await;
    let owner = spawned
        .session
        .subagent_host()
        .unwrap()
        .child_owner
        .clone()
        .unwrap();
    let attempts = store.finalized_message_ids();
    assert_eq!(attempts, [attempts[0]; 3]);
    assert_eq!(manager.snapshot().tasks[0].status, "failed");
    assert!(owner.failure().unwrap().contains("event drain failed"));
    assert!(owner.check_resume().is_err());
    assert!(owner.requires_live_host());
}

impl crate::agent::LangfuseBridgeLike for TerminalPanicBridge {
    fn process_render_event(&self, _event: &crate::agent::events_v2::RenderEvent) {}
    fn process_observe_event(&self, event: &crate::agent::events_v2::ObserveEvent) {
        if matches!(
            event,
            crate::agent::events_v2::ObserveEvent::SubagentStop { .. }
        ) {
            panic!("terminal forwarding fixture panic");
        }
    }
}

/// [回归] 子 agent 的初始指令未被 MQ 接纳时，启动必须失败并把已持久化的 child
/// 标记为 Error；不得留下没有输入却继续运行的幽灵任务。
#[tokio::test(flavor = "current_thread")]
async fn test_spawn_subagent_fails_when_initial_prompt_cannot_be_admitted() {
    let store = MockSessionResources::new();
    store.fail_mq_enqueues();
    let config = tail_spawn_config(store.clone(), TailOutcome::Completed);

    let error = match SessionFactory::spawn_subagent(None, config).await {
        Ok(_) => panic!("初始指令未接纳不得返回成功"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("child initial prompt could not be admitted"),
        "错误必须指认初始指令入队失败: {error}"
    );

    let child = store
        .threads()
        .into_iter()
        .find(|meta| meta.parent_thread_id.as_deref() == Some("tail-parent"))
        .expect("child thread was persisted before the failed enqueue");
    assert_eq!(
        child.agent_status,
        AgentStatus::Error,
        "失败启动的 child 必须标记为 Error"
    );
}

/// [回归] 初始指令已接纳但后台 dispatch 不可用时，已持久化的 child 不得停留在
/// hidden/Active 且没有任务支撑。
#[tokio::test(flavor = "current_thread")]
async fn test_spawn_dispatch_failure_marks_persisted_child_error() {
    let store = MockSessionResources::new();
    let config = tail_spawn_config(store.clone(), TailOutcome::Completed);

    let error = match SessionFactory::spawn_subagent(None, config).await {
        Ok(_) => panic!("后台任务不可用时 spawn 必须失败"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("Background tasks not available"),
        "必须保留原始 dispatch 错误: {error}"
    );

    let child = store
        .threads()
        .into_iter()
        .find(|meta| meta.parent_thread_id.as_deref() == Some("tail-parent"))
        .expect("child thread was persisted before the failed dispatch");
    assert_eq!(
        child.agent_status,
        AgentStatus::Error,
        "dispatch 失败后已持久化的 child 必须标记为 Error"
    );
}
