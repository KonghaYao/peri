use crate::agent::async_tasks::TaskManager;
use crate::messages::BaseMessage;
use crate::session::queue::{MessageSource, QueuedMessage};

use crate::session::subagent::tests::EchoLLM;
use crate::session::subagent::tests::EmptyChainAssembler;
use crate::session::subagent::SessionFactory;
use crate::session::subagent::SubagentCancelPolicy;
use crate::session::subagent::SubagentHost;
use crate::session::subagent::SubagentSpawnConfig;
use crate::session::test_resources::mock::MockSessionResources;
use crate::session::FrozenContext;
use crate::session::MessageQueue;
use crate::session::Session;
use crate::thread::ThreadId;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport};
use peri_acp_types::session::MqFilter;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::tasks::{
    BgTaskKind, BgTaskRegistration, OnBgCompleteFn, TaskManager as TaskManagerPort,
};
use std::sync::Arc;
use std::time::Duration;

/// 记录 bind/park 事件；park 后从注册集合移除，模拟真实 broadcast 收件人。
#[derive(Default)]
struct RecordingPool {
    events: parking_lot::Mutex<Vec<(&'static str, String)>>,
    registered: parking_lot::Mutex<std::collections::HashSet<String>>,
}

impl RecordingPool {
    fn is_registered(&self, session: &str) -> bool {
        self.registered.lock().contains(session)
    }

    fn count(&self, event: &str, session: &str) -> usize {
        self.events
            .lock()
            .iter()
            .filter(|(kind, id)| *kind == event && id == session)
            .count()
    }
}

#[async_trait::async_trait]
impl McpPoolPort for RecordingPool {
    fn bind_agent_session(
        &self,
        session_id: &str,
        _inbox: peri_acp_types::session::InboxHandle,
        _queue: MessageQueue,
        _manager: Arc<dyn TaskManagerPort>,
    ) {
        self.events.lock().push(("bind", session_id.to_owned()));
        self.registered.lock().insert(session_id.to_owned());
    }

    fn park_agent_session(&self, session_id: &str) {
        self.events.lock().push(("park", session_id.to_owned()));
        self.registered.lock().remove(session_id);
    }

    async fn close_agent_session_scope(self: Arc<Self>, session_id: &str) -> Result<(), String> {
        self.registered.lock().remove(session_id);
        Ok(())
    }

    async fn shutdown(&self) -> McpPoolShutdownReport {
        panic!("subagent parking must not shutdown the shared pool")
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}

fn parent_session(
    store: &Arc<MockSessionResources>,
    manager: &Arc<TaskManager>,
    pool: &Arc<RecordingPool>,
) -> Arc<Session> {
    store.register_bound_session("parent-thread", "/tmp/work");
    let parent = Session::new_with_cancel_and_queue(
        Arc::from("/tmp/work"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
        Arc::default(),
        MessageQueue::bind(store.clone(), "parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(manager.clone()),
        session_resources: Some(store.clone()),
        mcp_pool: Some(pool.clone() as Arc<dyn McpPoolPort>),
        ..Default::default()
    });
    parent
}

async fn wait_for_settlement(manager: &TaskManager) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !manager.is_execution_idle() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("执行、投递与重试 worker 均须退出");
}

#[tokio::test]
async fn terminal_retry_releases_only_the_original_child_and_allows_resume_and_close() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let pool = Arc::new(RecordingPool::default());
    let parent = parent_session(&store, &manager, &pool);
    store.fail_next_finalizations(usize::MAX);
    let spawned =
        SessionFactory::spawn_subagent(Some(&parent), spawn_config(&store, &manager, None, None))
            .await
            .expect("start child");
    let child = spawned.child_thread_id.clone();
    let owner = manager.child_owner(&child).expect("child owner");
    let old_session = Arc::downgrade(&spawned.session);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !manager.has_pending_delivery(&spawned.task_id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(spawned);
        while old_session.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("补投只保留轻量资源，不得保留计算会话");
    assert!(owner.check_resume().is_err());
    assert!(manager.requires_live_host());
    assert!(parent.queue().snapshot().await.unwrap().is_empty());

    store.fail_next_finalizations(0);
    wait_for_settlement(&manager).await;
    let messages = parent.queue().snapshot().await.unwrap();
    assert_eq!(messages.len(), 1);
    let attempts = store.finalized_message_ids();
    assert!(attempts.len() >= 3);
    assert!(attempts
        .iter()
        .all(|id| Some(*id) == messages[0].delivery_id));
    assert!(!manager.requires_live_host());
    assert_eq!(pool.count("park", &child), 1);
    owner.check_resume().expect("确认补投后须解除旧执行的阻断");

    let mut resume = crate::session::subagent::tests::resume_config(store.clone(), child.clone());
    resume.task_manager = Some(manager.clone());
    resume.prompt = Some("continue".into());
    let resumed = SessionFactory::resume_subagent(Some(&parent), resume)
        .await
        .expect("same-process resume");
    assert_eq!(resumed.child_thread_id, child);
    wait_for_settlement(&manager).await;
    assert_eq!(pool.count("park", &child), 2);
    manager.close_child_resources().await.expect("close child");
    assert!(manager.child_owner(&child).is_none());
    assert!(!manager.requires_live_host());
}

#[tokio::test]
async fn cancelled_lead_finishes_after_a_worker_retries_beyond_the_abort_grace() {
    use peri_acp_types::thread::AgentStatus;

    let store = MockSessionResources::new();
    let root = Arc::new(TaskManager::new());
    let pool = Arc::new(RecordingPool::default());
    let parent = parent_session(&store, &root, &pool);
    let mut config = spawn_config(&store, &root, None, None);
    let (model, entered) = super::CancelGateLLM::new();
    config.llm = crate::session::test_resources::mock::model::fixture_source(
        Arc::new(model),
        "fixture-scripted",
    );
    let lead = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    let lead_owner = root.child_owner(&lead.child_thread_id).unwrap();
    let mut worker_config = spawn_config(&store, &lead_owner.manager, None, None);
    worker_config.cancel_policy = SubagentCancelPolicy::Cascade;
    store.fail_next_finalizations(usize::MAX);
    let worker = SessionFactory::spawn_subagent(Some(&lead.session), worker_config)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lead_owner.manager.has_pending_delivery(&worker.task_id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("worker must enter delivery retry");
    let result_id = store.finalized_message_ids()[0];
    root.cancel(&lead.task_id).expect("cancel lead");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lead_owner
            .check_resume()
            .is_err_and(|error| error.contains("closing"))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("lead must begin cleanup");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(4)).await;
    tokio::time::resume();
    assert!(root.requires_live_host());
    assert!(parent.queue().snapshot().await.unwrap().is_empty());
    store.fail_next_finalizations(0);
    wait_for_settlement(&root).await;
    assert_eq!(root.snapshot().tasks[0].status, "cancelled");
    assert_eq!(parent.queue().snapshot().await.unwrap().len(), 1);
    assert_eq!(
        store
            .load_session_meta(&lead.child_thread_id)
            .await
            .unwrap()
            .agent_status,
        AgentStatus::Cancelled
    );
    assert_eq!(
        store
            .load_session_meta(&worker.child_thread_id)
            .await
            .unwrap()
            .agent_status,
        AgentStatus::Done
    );
    assert_eq!(
        store
            .payloads_of(&lead.child_thread_id)
            .iter()
            .filter(|payload| payload.id() == result_id)
            .count(),
        1,
        "关闭时 worker 的原结果须恰好写入一次 lead 历史"
    );
    assert!(root.child_owner(&lead.child_thread_id).is_none());
    assert!(!root.requires_live_host());
}

fn spawn_config(
    store: &Arc<MockSessionResources>,
    manager: &Arc<TaskManager>,
    on_bg_complete: Option<OnBgCompleteFn>,
    deregister: Option<crate::session::factory::DeregisterRuntimeFn>,
) -> SubagentSpawnConfig {
    SubagentSpawnConfig {
        agent_name: "parked-agent".to_string(),
        prompt: "finish".to_string(),
        parent_messages: Vec::new(),
        cancel_policy: SubagentCancelPolicy::Independent,
        max_iterations: 50,
        fork_directive_kind: None,
        skill_names: Vec::new(),
        llm: crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(EchoLLM),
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
        session_resources: Some(store.clone()),
        event_handler: None,
        bg_event_sender: None,
        task_manager: Some(manager.clone()),
        on_bg_complete,
        langfuse_bridge: None,
        on_subagent_start: None,
        on_subagent_stop: None,
        register_runtime: None,
        deregister_runtime: deregister,
        parent_agent_id: None,
        parent_tool_call_id: None,
        cancel_token: None,
        cwd: None,
        parent_thread_id: None,
        frozen_claude_md: None,
        frozen_claude_local_md: None,
        frozen_skill_summary: None,
        frozen_date: None,
    }
}

/// 正常结束的 child 停驻：注销广播收件人但保留 owner/binding；resume
/// 重新注册并消费停驻期间积压的 MQ 行（写历史 + 删行）。
#[tokio::test]
async fn terminal_parks_then_resume_consumes_parked_backlog() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let pool = Arc::new(RecordingPool::default());
    let parent = parent_session(&store, &manager, &pool);

    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    let deregister: crate::session::factory::DeregisterRuntimeFn = Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    });
    let spawned = SessionFactory::spawn_subagent(
        Some(&parent),
        spawn_config(&store, &manager, None, Some(deregister)),
    )
    .await
    .expect("spawn must complete");
    let child_id = spawned.child_thread_id;
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("first run must finish")
        .expect("the expect fixture result is required for this assertion");
    assert!(!pool.is_registered(&child_id), "终态停驻后不再接收广播");
    assert_eq!(pool.count("bind", &child_id), 1);
    assert_eq!(pool.count("park", &child_id), 1);

    let owner = manager
        .child_owner(&child_id)
        .expect("parked owner must survive inbox unregistration");
    assert!(owner.check_resume().is_ok(), "parked owner 仍可 resume");

    let backlog = QueuedMessage::info(
        MessageSource::McpNotification,
        BaseMessage::human("parked backlog"),
    );
    let backlog_id = backlog.id();
    owner.queue.push_sync(backlog);
    assert_eq!(owner.queue.len_sync(), 1);

    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    let deregister: crate::session::factory::DeregisterRuntimeFn = Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    });
    let mut resumed_config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        Some(manager.clone()),
        None,
    );
    resumed_config.deregister_runtime = Some(deregister);
    let resumed = SessionFactory::resume_subagent(Some(&parent), resumed_config)
        .await
        .expect("parked owner must resume");
    assert_eq!(resumed.child_thread_id, child_id);
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("resume run must finish")
        .expect("the expect fixture result is required for this assertion");
    assert!(
        owner.check_resume().is_ok(),
        "resume 完成后的新停驻仍保留 owner"
    );
    assert_eq!(owner.queue.len_sync(), 0, "resume 消费停驻积压");
    assert!(
        store
            .mq_history_contains(&ThreadId::from(child_id.as_str()), backlog_id)
            .await
            .expect("the as str fixture result is required for this assertion"),
        "Receive 将积压行写入历史"
    );
    assert!(
        store
            .mq_query(&ThreadId::from(child_id.as_str()), MqFilter::default())
            .await
            .expect("the default fixture result is required for this assertion")
            .is_empty(),
        "Receive 删除 MQ 行"
    );
    assert_eq!(pool.count("bind", &child_id), 2, "resume 重新注册 inbox");
    assert_eq!(pool.count("park", &child_id), 2, "resume 结束再次停驻");
    assert!(!pool.is_registered(&child_id));
}

/// background 正常结束同样停驻：注销 inbox，owner 保留。
#[tokio::test]
async fn background_terminal_parks_inbox_and_keeps_owner() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let pool = Arc::new(RecordingPool::default());
    let parent = parent_session(&store, &manager, &pool);

    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    let deregister: crate::session::factory::DeregisterRuntimeFn = Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    });
    let complete: OnBgCompleteFn = Arc::new(|_, _| Ok(()));
    let spawned = SessionFactory::spawn_subagent(
        Some(&parent),
        spawn_config(&store, &manager, Some(complete), Some(deregister)),
    )
    .await
    .expect("background spawn must start");
    let child_id = spawned.child_thread_id;
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("background child must finish")
        .expect("the expect fixture result is required for this assertion");

    assert!(!pool.is_registered(&child_id), "终态停驻后不再接收广播");
    assert_eq!(pool.count("bind", &child_id), 1);
    assert_eq!(pool.count("park", &child_id), 1);
    assert!(
        manager.child_owner(&child_id).is_some(),
        "parked owner 必须保留"
    );
}

/// HandedOff 仍可能由交接 wrapper 消费，期间必须保持 inbox 注册。
/// 暂停时钟下把外层超时放到交接上界（120s）之后：执行在虚拟时间推进到
/// 上界时完成 HandedOff，测试不会真实等待。
#[tokio::test(start_paused = true)]
async fn handed_off_resume_keeps_inbox_registered() {
    let store = MockSessionResources::new();
    let manager = Arc::new(TaskManager::new());
    let pool = Arc::new(RecordingPool::default());
    let parent = parent_session(&store, &manager, &pool);

    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    let deregister: crate::session::factory::DeregisterRuntimeFn = Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    });
    let spawned = SessionFactory::spawn_subagent(
        Some(&parent),
        spawn_config(&store, &manager, None, Some(deregister)),
    )
    .await
    .expect("first run must start");
    let child_id = spawned.child_thread_id;
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("first run must finish")
        .expect("the expect fixture result is required for this assertion");
    assert_eq!(pool.count("park", &child_id), 1);

    // 永久 shell 任务让本轮无法 Settled，进入 HandedOff；任务目录属于 parked owner。
    let owner = manager
        .child_owner(&child_id)
        .expect("parked owner must exist after terminal");
    owner
        .manager
        .register(BgTaskRegistration {
            task_id: "parked-shell".into(),
            kind: BgTaskKind::Shell,
            summary: "sleep 300".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        })
        .expect("the register fixture result is required for this assertion");
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
    let completed_tx = parking_lot::Mutex::new(Some(completed_tx));
    let mut resumed_config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        Some(manager.clone()),
        None,
    );
    resumed_config.on_bg_complete = Some(Arc::new(move |result, _| {
        if let Some(sender) = completed_tx.lock().take() {
            let _ = sender.send(result.clone());
        }
        Ok(())
    }));
    let resumed = SessionFactory::resume_subagent(Some(&parent), resumed_config)
        .await
        .expect("handoff resume must start");
    assert_eq!(resumed.child_thread_id, child_id);
    let result = tokio::time::timeout(Duration::from_secs(200), completed_rx)
        .await
        .expect("handoff completion must be delivered")
        .expect("the expect fixture result is required for this assertion");
    assert!(!result.success);
    assert!(
        result.output.contains("delegation is incomplete")
            && result.output.contains("pending_tasks: parked-shell"),
        "永久 shell 应产生 HandedOff: {}",
        result.output
    );
    assert!(
        pool.is_registered(&child_id),
        "HandedOff 阶段不得注销 inbox"
    );
    assert_eq!(
        pool.count("park", &child_id),
        1,
        "只有首次正常停驻注销，HandedOff 不注销"
    );
    assert_eq!(pool.count("bind", &child_id), 2, "resume 已重新注册");
}
