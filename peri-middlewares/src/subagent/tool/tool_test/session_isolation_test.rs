use super::Arc;
use super::BaseMessage;
use super::BaseTool;
use super::EchoLLM;
use super::RwLock;
use super::SessionFixture;
use super::SubAgentTool;
use super::ThreadMeta;
use peri_acp_types::mcp::McpSubscriptionPort;
use peri_acp_types::tasks::TaskManager as _;
use peri_agent::agent::async_tasks::TaskManager;
use peri_agent::session::subagent::{SubagentCancelPolicy, SubagentChainAssembler, SubagentHost};
use peri_agent::session::{FrozenContext, Session};
use peri_agent::tools::ToolContext;

/// 记录子链收到的工具目录的假模型（H1 起子链消费 `peri_model::Model`，
/// 生产装配点自建 bridge）。
#[derive(Clone)]
struct ObservedToolsLlm(Arc<RwLock<Vec<String>>>);

impl ObservedToolsLlm {
    async fn respond(
        &self,
        request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
        use crate::subagent::test_support;
        let _ = &cancellation;
        let defined = test_support::defined_tools(&request);
        let tools: Vec<&dyn BaseTool> = defined.iter().map(|t| t as &dyn BaseTool).collect();

        *self.0.write() = tools.iter().map(|tool| tool.name().to_owned()).collect();
        test_support::text_events("nested-complete")
    }
}
crate::subagent::test_support::fixture_model_impl!(ObservedToolsLlm);

/// 在子任务仍持有工作区和任务目录时记录断言所需的事实。
#[derive(Clone)]
struct ProbeLlm(Arc<dyn Fn() + Send + Sync>);

impl ProbeLlm {
    async fn respond(
        &self,
        _request: peri_model::ModelRequest,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
        (self.0)();
        crate::subagent::test_support::text_events("done")
    }
}
crate::subagent::test_support::fixture_model_impl!(ProbeLlm);

#[tokio::test]
async fn nested_delegation_uses_direct_parent_catalog_and_inbox() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionFixture::open_in(dir.path()).await;
    let cwd = store.workspace_cwd();
    let root_id = store
        .create_thread(ThreadMeta::new_at(cwd.clone(), peri_time::now_wall()))
        .await
        .unwrap();
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(root_id.clone()),
    );
    let parent_manager = Arc::new(TaskManager::new());
    let pool = Arc::new(crate::mcp::McpClientPool::new_pending());
    parent.set_subagent_host(SubagentHost {
        session_resources: Some(store.facade()),
        task_manager: Some(parent_manager.clone()),
        mcp_pool: Some(pool.clone()),
        ..Default::default()
    });
    let observed_tools = Arc::new(RwLock::new(Vec::new()));
    let captured_tools = observed_tools.clone();
    let tool = SubAgentTool::new(
        Arc::new(Vec::new()),
        None,
        Arc::new(move |_| {
            crate::subagent::test_support::fixture_source(
                std::sync::Arc::new(ObservedToolsLlm(captured_tools.clone())),
                "fixture-scripted",
            )
        }),
        cwd.clone(),
    )
    .with_parent_session(parent.clone());
    let config = tool.spawn_config_base(
        "fork".into(),
        "outer".into(),
        Vec::new(),
        SubagentCancelPolicy::Cascade,
        20,
        None,
        crate::subagent::test_support::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        vec![Arc::new(tool.clone())],
        Arc::new(|_| true),
        None,
        Vec::new(),
        cwd.clone(),
        None,
    );
    let child = tool.spawn(config).await.unwrap();
    let child_manager = child
        .session
        .subagent_host()
        .unwrap()
        .task_manager
        .clone()
        .unwrap();
    wait_for_child_settled(&child).await;
    // 后台子 Agent 的完成结果会投递给直接父会话；这条投递不属于嵌套路由断言。
    let parent_deliveries = parent.queue().drain_all_async().await;
    assert_eq!(
        parent_deliveries.len(),
        1,
        "子 Agent 完成必须投递给直接父会话"
    );
    assert!(!Arc::ptr_eq(&parent_manager, &child_manager));
    // B′：后台子 Agent 结束后停驻 inbox（binding/owner/queue 保留供 resume 复用）。
    {
        let bindings = pool.session_bindings.read();
        assert!(
            bindings.inbox(&child.child_thread_id).is_none(),
            "终态停驻后 inbox 不应再处于注册态"
        );
        assert!(
            bindings.binding(&child.child_thread_id).is_some(),
            "停驻只翻注册位，owner/queue 必须保留"
        );
    }
    let bound = super::super::session_binding::SessionBoundAssembler::new(&tool).bind_tools(
        &child.session,
        vec![Arc::new(tool.clone()), super::make_tool("Probe")],
        Arc::new(|tool| tool.name() != "Probe"),
    );
    let mut nested_ctx = ToolContext::new(&[], &cwd);
    let nested_tool_call = format!("fixture-nested-tool-call:{}", uuid::Uuid::now_v7());
    nested_ctx.invocation_id = Some(nested_tool_call.clone().into());
    nested_ctx.tool_call_id = Some(nested_tool_call.into());
    let output = bound[0]
        .invoke(
            serde_json::json!({"prompt": "nested", "fork": true, "run_in_background": true}),
            nested_ctx,
        )
        .await
        .unwrap();
    let nested_id = output
        .split("child_thread_id: ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    assert_eq!(
        store.load_meta(&nested_id).await.unwrap().parent_thread_id,
        Some(child.child_thread_id.clone())
    );
    assert!(parent_manager.list_tasks_full().is_empty());
    assert_eq!(child_manager.list_tasks_full().len(), 1);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !child
            .session
            .queue()
            .has_wake_up()
            .await
            .expect("test MQ wake")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(parent.queue().is_empty().await.expect("test MQ len"));
    assert!(child.session.queue().drain_all_async().await[0]
        .delivery_id
        .is_some());
    // 单一继承策略（与工具描述同一契约）：fork 子链不继承 `Agent`（防递归）
    // 与其它子链无持有者能力；工作区/元工具以外的父工具仍按策略过滤。
    assert!(
        !observed_tools.read().iter().any(|name| name == "Agent"),
        "fork 子链不得继承 Agent 工具: {:?}",
        observed_tools.read()
    );
    assert!(!observed_tools.read().iter().any(|name| name == "Probe"));

    drop(bound);
    drop(tool);
    drop(parent);
    let replacement_parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(root_id.clone()),
    );
    replacement_parent.set_subagent_host(SubagentHost {
        session_resources: Some(store.facade()),
        task_manager: Some(Arc::new(TaskManager::new())),
        mcp_pool: Some(pool.clone()),
        ..Default::default()
    });
    let tool = super::make_subagent_tool(Vec::new()).with_parent_session(replacement_parent);
    // resume 携带本次工具调用身份（父侧 provenance 来源）。
    let resume_invocation = "fixture-isolation-nested-resume";

    let mut config = tool.resume_config_base(
        child.child_thread_id.clone(),
        Some("resume".into()),
        20,
        crate::subagent::test_support::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        // 恢复必须重建保存的工具上限（spawn 时 ceiling = [Agent]）。
        vec![Arc::new(tool.clone())],
        Arc::new(|_| true),
        store.facade(),
        cwd,
        Some(resume_invocation.to_string()),
    );
    // resume 装配会经 bind_agent_session 重新注册直接父级 inbox；sync 结束会再次
    // 停驻，因此在模型执行时观测注册态。
    let resumed_inbox_registered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_registered = resumed_inbox_registered.clone();
    let probe_pool = pool.clone();
    let probe_child = child.child_thread_id.clone();
    config.llm = crate::subagent::test_support::fixture_source(
        Arc::new(ProbeLlm(Arc::new(move || {
            observed_registered.store(
                probe_pool
                    .session_bindings
                    .read()
                    .inbox(&probe_child)
                    .is_some(),
                std::sync::atomic::Ordering::SeqCst,
            );
        }))),
        "fixture-scripted",
    );
    let resumed = tool.resume(config).await.unwrap();
    wait_for_child_settled(&resumed).await;
    assert!(Arc::ptr_eq(
        &child_manager,
        resumed
            .session
            .subagent_host()
            .unwrap()
            .task_manager
            .as_ref()
            .unwrap()
    ));
    assert!(
        resumed_inbox_registered.load(std::sync::atomic::Ordering::SeqCst),
        "resume 装配必须重新注册直接父级 inbox"
    );
    child
        .session
        .queue()
        .push_async(peri_agent::session::QueuedMessage::defer(
            peri_agent::session::MessageSource::SystemInjected,
            BaseMessage::human("after-rebind"),
        ))
        .await;
    assert_eq!(
        resumed.session.queue().drain_all_async().await[0]
            .message()
            .unwrap()
            .content(),
        "after-rebind"
    );
    pool.unregister_inbox(&nested_id);
    pool.unregister_inbox(&child.child_thread_id);
}

#[tokio::test]
async fn agent_binding_retains_task_directory_and_routes_only_to_child() {
    use peri_acp_types::ports::McpPoolPort;
    use peri_acp_types::session::{MessageSource, SessionInbox};
    use peri_acp_types::tasks::TaskManager as TaskManagerPort;

    let pool = crate::mcp::McpClientPool::new_pending();
    let parent_queue = Arc::new(peri_agent::session::MessageQueue::new());
    let child_queue = Arc::new(peri_agent::session::MessageQueue::new());
    pool.register_inbox("parent", SessionInbox::new(parent_queue.clone()).handle());
    let manager: Arc<dyn TaskManagerPort> = Arc::new(TaskManager::new());
    let manager_weak = Arc::downgrade(&manager);
    pool.bind_agent_session(
        "child",
        SessionInbox::new(child_queue.clone()).handle(),
        child_queue.as_ref().clone(),
        manager,
    );
    assert!(manager_weak.upgrade().is_some());
    let inbox = pool.session_bindings.read().inbox("child").unwrap();
    inbox
        .push_info(MessageSource::SystemInjected, BaseMessage::human("passive"))
        .await
        .expect("test MQ enqueue");
    assert!(!child_queue.has_wake_up().await.expect("test MQ wake"));
    inbox
        .push_defer(MessageSource::SystemInjected, BaseMessage::human("result"))
        .await
        .expect("test MQ enqueue");
    tokio::time::timeout(std::time::Duration::from_secs(1), child_queue.await_wake())
        .await
        .unwrap();
    assert!(parent_queue.is_empty().await.expect("test MQ len"));
    assert_eq!(child_queue.len().await.expect("test MQ len"), 2);
    assert!(pool
        .begin_external_task_execution("child", "remote")
        .is_ok());
    assert!(pool
        .begin_external_task_execution("parent", "remote")
        .is_err());
    pool.unregister_inbox("child");
    assert!(manager_weak.upgrade().is_some());
    assert!(pool.session_bindings.read().inbox("child").is_none());
    assert_eq!(child_queue.len().await.expect("test MQ len"), 2);
}

#[tokio::test]
async fn completed_child_shell_blocks_shared_close_and_reopen_rebuilds_binding() {
    use peri_acp_types::ports::McpPoolPort;
    use peri_acp_types::session::{MessageSource, SessionInbox};
    let dir = tempfile::tempdir().unwrap();
    let store = SessionFixture::open_in(dir.path()).await;
    let cwd = store.workspace_cwd();
    let root_id = store
        .create_thread(ThreadMeta::new_at(cwd.clone(), peri_time::now_wall()))
        .await
        .unwrap();
    let mut meta = ThreadMeta::new_at(cwd.clone(), peri_time::now_wall());
    meta.parent_thread_id = Some(root_id.clone());
    let child_id = store.create_thread(meta).await.unwrap();
    store.update_thread_status(&child_id, "done").await.unwrap();
    let pool = Arc::new(crate::mcp::McpClientPool::new_empty());
    pool.initialized
        .store(true, std::sync::atomic::Ordering::Release);
    let old_manager = Arc::new(peri_mcp_common::create_local_task_manager());
    let old_queue = Arc::new(peri_agent::session::MessageQueue::new());
    pool.bind_agent_session(
        &child_id,
        SessionInbox::new(old_queue.clone()).handle(),
        old_queue.as_ref().clone(),
        old_manager.clone(),
    );
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(root_id.clone()),
    );
    parent.set_subagent_host(SubagentHost {
        session_resources: Some(store.facade()),
        task_manager: Some(Arc::new(TaskManager::new())),
        mcp_pool: Some(pool.clone()),
        ..Default::default()
    });
    let tool = super::make_subagent_tool(Vec::new()).with_parent_session(parent);
    let config = tool.resume_config_base(
        child_id.clone(),
        Some("complete naturally".into()),
        20,
        crate::subagent::test_support::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        Vec::new(),
        Arc::new(|_| true),
        store.facade(),
        cwd.clone(),
        None,
    );
    let child = tool.resume(config).await.unwrap();
    wait_for_child_settled(&child).await;
    wait_for_agent_status(&store, &child_id, peri_agent::thread::AgentStatus::Done).await;
    assert_eq!(
        store.load_meta(&child_id).await.unwrap().agent_status,
        peri_agent::thread::AgentStatus::Done
    );
    // This independent shell belongs to the parked owner after the child's
    // terminal handoff. It must block shared close without another inference.
    let shell_id = old_manager
        .spawn_shell("sleep 30".into(), cwd.clone(), None, None)
        .unwrap()
        .task_id;
    assert!(pool
        .verify_shared_environment_close(&root_id)
        .await
        .unwrap_err()
        .contains("Incomplete"));
    assert!(!child.session.config().cancel_token.is_cancelled());
    assert!(old_manager
        .list_tasks_full()
        .iter()
        .any(|task| task.task_id == shell_id
            && matches!(
                task.status,
                peri_agent::agent::async_tasks::BackgroundTaskStatus::Running
            )));
    peri_agent::session::subagent::close_subagent_session_scope(child.session.clone())
        .await
        .unwrap();
    assert!(old_manager.session_close_settled());
    // E：close 结算开始后入队闸门关闭，迟到写入必须被明确拒绝且不落存储。
    let late_error = old_queue
        .enqueue(peri_agent::session::QueuedMessage::defer(
            MessageSource::SystemInjected,
            BaseMessage::human("closed runtime pending"),
        ))
        .await
        .unwrap_err();
    assert!(
        late_error
            .downcast_ref::<peri_acp_types::session::QueueClosed>()
            .is_some(),
        "close 后迟到入队必须返回 QueueClosed: {late_error}"
    );
    assert_eq!(old_queue.len().await.expect("test MQ len"), 0);
    let config = tool.resume_config_base(
        child_id.clone(),
        Some("new conversation turn".into()),
        20,
        crate::subagent::test_support::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        Vec::new(),
        Arc::new(|_| true),
        store.facade(),
        cwd,
        None,
    );
    let reopened = tool.resume(config).await.unwrap();
    let new_manager = reopened
        .session
        .subagent_host()
        .unwrap()
        .task_manager
        .clone()
        .unwrap();
    wait_for_child_settled(&reopened).await;
    assert!(!Arc::ptr_eq(&old_manager, &new_manager));
    assert_eq!(old_queue.len().await.expect("test MQ len"), 0);
    assert!(reopened
        .session
        .queue()
        .is_empty()
        .await
        .expect("test MQ len"));
    // 新 bind 重新开放入队：reopened 队列可接纳并消费合法消息。
    let reopened_queue = reopened.session.queue();
    assert!(!reopened_queue.is_admission_closed());
    reopened_queue
        .push_async(peri_agent::session::QueuedMessage::defer(
            MessageSource::SystemInjected,
            BaseMessage::human("reopened runtime pending"),
        ))
        .await;
    assert_eq!(reopened_queue.len().await.expect("test MQ len"), 1);
    assert_eq!(reopened_queue.drain_all_async().await.len(), 1);
    assert!(pool.verify_shared_environment_close(&root_id).await.is_ok());
    assert!(old_manager.spawn_owned(Box::pin(async {})).is_err());
}

async fn spawn_completed_child(
    tool: &SubAgentTool,
    cwd: &str,
    prompt: &str,
) -> peri_agent::session::subagent::SubagentSpawned {
    let config = tool.spawn_config_base(
        "fork".into(),
        prompt.into(),
        Vec::new(),
        SubagentCancelPolicy::Cascade,
        20,
        None,
        crate::subagent::test_support::fixture_source(Arc::new(EchoLLM), "fixture-scripted"),
        Vec::new(),
        Arc::new(|_| true),
        None,
        Vec::new(),
        cwd.into(),
        None,
    );
    let spawned = tool.spawn(config).await.unwrap();
    wait_for_child_settled(&spawned).await;
    spawned
}

/// 等待后台子执行完成并释放资源准入。
///
/// TaskManager 先变 idle，之后才停驻 inbox 与释放执行许可；只看 idle 会与
/// 紧接着的 resume/关闭断言竞争。
async fn wait_for_child_settled(spawned: &peri_agent::session::subagent::SubagentSpawned) {
    let owner = spawned
        .session
        .subagent_host()
        .and_then(|host| host.child_owner.clone())
        .expect("后台子 Agent 必须持有资源 owner");
    let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while owner.check_resume().is_err() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "后台子执行必须完成结算: {:?}",
        owner.check_resume().err()
    );
}

async fn wait_for_background_idle(manager: &TaskManager) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !manager.is_execution_idle() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn wait_for_agent_status(
    store: &SessionFixture,
    thread_id: &str,
    status: peri_agent::thread::AgentStatus,
) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while store
            .load_meta(&thread_id.to_string())
            .await
            .unwrap()
            .agent_status
            != status
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn background_grandchild_resumes_route_to_direct_parent_with_unique_delivery() {
    use peri_agent::agent::events::ExecutorEvent;
    let dir = tempfile::tempdir().unwrap();
    let store = SessionFixture::open_in(dir.path()).await;
    let cwd = store.workspace_cwd();
    let root_id = store
        .create_thread(ThreadMeta::new_at(cwd.clone(), peri_time::now_wall()))
        .await
        .unwrap();
    let root = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(root_id.clone()),
    );
    root.set_subagent_host(SubagentHost {
        session_resources: Some(store.facade()),
        task_manager: Some(Arc::new(TaskManager::new())),
        ..Default::default()
    });
    let root_tool = super::make_subagent_tool(Vec::new()).with_parent_session(root.clone());
    let child = spawn_completed_child(&root_tool, &cwd, "child").await;
    // 先取走直接子 Agent 的完成投递，后续断言只关心孙任务的路由。
    assert_eq!(root.queue().drain_all_async().await.len(), 1);
    let child_tool =
        super::make_subagent_tool(Vec::new()).with_parent_session(child.session.clone());
    let grandchild = spawn_completed_child(&child_tool, &cwd, "grandchild").await;
    assert_eq!(child.session.queue().drain_all_async().await.len(), 1);
    assert_eq!(
        store
            .load_meta(&grandchild.child_thread_id)
            .await
            .unwrap()
            .parent_thread_id,
        Some(child.child_thread_id.clone())
    );
    let mut task_ids = std::collections::HashSet::new();
    let mut delivery_ids = std::collections::HashSet::new();
    for index in 0..2 {
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut config = child_tool.resume_config_base(
            grandchild.child_thread_id.clone(),
            Some(format!("explicit resume {index}")),
            20,
            crate::subagent::test_support::fixture_source(Arc::new(EchoLLM), "fixture-scripted"),
            Vec::new(),
            Arc::new(|_| true),
            store.facade(),
            cwd.clone(),
            Some(format!("resume-call-{index}")),
        );
        config.bg_event_sender = Some(event_tx);
        let resumed = child_tool.resume(config).await.unwrap();
        wait_for_child_settled(&resumed).await;
        assert!(task_ids.insert(resumed.task_id.clone()));
        assert_eq!(resumed.child_thread_id, grandchild.child_thread_id);
        assert!(root.queue().is_empty().await.expect("test MQ len"));
        assert!(resumed
            .session
            .queue()
            .is_empty()
            .await
            .expect("test MQ len"));
        let delivered = child.session.queue().drain_all_async().await;
        assert_eq!(delivered.len(), 1);
        assert!(delivery_ids.insert(delivered[0].delivery_id.unwrap()));
        let mut terminal = None;
        while let Ok(event) = event_rx.try_recv() {
            if let ExecutorEvent::BackgroundTaskCompleted(result) = event {
                terminal = Some(result);
            }
        }
        let result = terminal.unwrap();
        assert_eq!(result.task_id, resumed.task_id);
        // 事件只有可读任务身份，不能重新取得 producer 的结算资格。
        // 原票据的重复回调/淘汰后幂等由 registry projection_retention_tests 覆盖。
        assert!(child.session.queue().is_empty().await.expect("test MQ len"));
        assert!(root.queue().is_empty().await.expect("test MQ len"));
        assert_eq!(
            store
                .load_meta(&grandchild.child_thread_id)
                .await
                .unwrap()
                .agent_status,
            peri_agent::thread::AgentStatus::Done
        );
    }
}

#[tokio::test]
async fn configured_background_callback_overrides_live_parent_and_retries_original_target() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let store = SessionFixture::open_in(dir.path()).await;
    let cwd = store.workspace_cwd();
    let root_id = store
        .create_thread(ThreadMeta::new_at(cwd.clone(), peri_time::now_wall()))
        .await
        .unwrap();
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(root_id),
    );
    let manager = Arc::new(TaskManager::new());
    parent.set_subagent_host(SubagentHost {
        session_resources: Some(store.facade()),
        task_manager: Some(manager.clone()),
        ..Default::default()
    });
    let tool = super::make_subagent_tool(Vec::new()).with_parent_session(parent.clone());
    let child = spawn_completed_child(&tool, &cwd, "child").await;
    // 直接子 Agent 的完成投递先取走；本用例只验证自定义回调的目标。
    assert_eq!(parent.queue().drain_all_async().await.len(), 1);
    let target = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        None,
    );
    let allowed = Arc::new(AtomicBool::new(false));
    let attempted = Arc::new(tokio::sync::Notify::new());
    let result = Arc::new(std::sync::Mutex::new(None));
    let configured = peri_agent::session::bg_complete::task_bg_complete_callback(
        peri_agent::session::bg_complete::queue_terminal_delivery(target.queue().clone()),
    );
    let delivery: peri_acp_types::tasks::OnBgCompleteFn = {
        let allowed = allowed.clone();
        let attempted = attempted.clone();
        let result = result.clone();
        Arc::new(move |terminal, kind| {
            *result.lock().unwrap() = Some(terminal.clone());
            attempted.notify_one();
            if !allowed.load(Ordering::SeqCst) {
                return Err("configured target unavailable".into());
            }
            configured(terminal, kind)
        })
    };
    let mut config = tool.resume_config_base(
        child.child_thread_id.clone(),
        Some("background resume".into()),
        20,
        crate::subagent::test_support::fixture_source(Arc::new(EchoLLM), "fixture-scripted"),
        Vec::new(),
        Arc::new(|_| true),
        store.facade(),
        cwd,
        None,
    );
    config.on_bg_complete = Some(delivery.clone());
    tool.resume(config).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), attempted.notified())
        .await
        .unwrap();
    assert!(parent.queue().is_empty().await.expect("test MQ len"));
    assert!(target.queue().is_empty().await.expect("test MQ len"));
    assert_eq!(manager.active_count(), 1);
    allowed.store(true, Ordering::SeqCst);
    manager.retry_pending_deliveries();
    wait_for_background_idle(&manager).await;
    assert!(parent.queue().is_empty().await.expect("test MQ len"));
    let delivered = target.queue().drain_all_async().await;
    assert_eq!(delivered.len(), 1);
    assert!(delivered[0].delivery_id.is_some());
    let result = result.lock().unwrap().clone().unwrap();
    delivery(&result, peri_acp_types::tasks::BgTaskKind::Agent).unwrap();
    assert!(target.queue().is_empty().await.expect("test MQ len"));
    assert!(parent.queue().is_empty().await.expect("test MQ len"));
}

fn lead_definition() -> peri_mcp_core::agent_definition::ClaudeAgent {
    peri_mcp_core::agent_definition::parse_agent_file(
        "---\nname: lead\ndescription: Manage workers\n---\nDelegate.",
    )
    .unwrap()
}

#[tokio::test]
async fn lead_dispatch_needs_no_other_tools_and_stops_after_one_level() {
    use peri_agent::tools::EffectiveToolErrorCode;
    use peri_mcp_core::agent_definition::ToolsValue::{Empty, List, NoTools};
    let host = super::HostFixture::open("root").await;
    let root = host.bind(super::make_subagent_tool(Vec::new()));
    let mut def = lead_definition();
    let mut child = root
        .build_agent_from_def(&def, "lead", &host.cwd, None)
        .await
        .unwrap();
    assert!(child.tools.is_empty());
    assert!(!(child.tool_filter)(&root));
    for (allowed, denied) in [
        (NoTools, Empty),
        (List(vec!["Read".into()]), Empty),
        (List(vec!["*".into()]), List(vec!["aGeNt".into()])),
    ] {
        def.frontmatter.tools = allowed;
        def.frontmatter.disallowed_tools = denied;
        let error = root.bind_new_child("lead", &def, &mut child).unwrap_err();
        assert_eq!(error.code, EffectiveToolErrorCode::PermissionDenied);
    }
    let def = lead_definition();
    for name in ["general-purpose", "mcp__remote__lead", "verification"] {
        root.bind_new_child(name, &def, &mut child).unwrap();
        assert!(child.tools.is_empty());
    }
    let mut restricted = root.clone();
    restricted.inherited_tool_filter = Arc::new(|tool| tool.name() != "Agent");
    assert!(restricted.bind_new_child("lead", &def, &mut child).is_err());
    root.bind_new_child("lead", &def, &mut child).unwrap();
    assert_eq!(child.tools.len(), 1);
    assert_eq!(child.tools[0].name(), "Agent");
    assert_eq!(child.tools[0].parameters(), root.parameters());
    assert!((child.tool_filter)(&root));
    assert!(!(child.tool_filter)(super::make_tool("Agent").as_ref()));

    let lead = spawn_completed_child(&root, &host.cwd, "outer").await;
    let dispatcher = super::make_subagent_tool(Vec::new()).with_parent_session(lead.session);
    let mut worker = dispatcher
        .build_agent_from_def(&def, "lead", &host.cwd, None)
        .await
        .unwrap();
    assert!(dispatcher
        .bind_new_child("lead", &def, &mut worker)
        .is_err());
    assert!(worker.tools.is_empty());
    assert!(!(worker.tool_filter)(&dispatcher));
}

#[tokio::test]
async fn lead_can_only_resume_workers_in_its_own_branch() {
    use super::super::session_binding::SessionBoundAssembler;
    use peri_agent::tools::{EffectiveToolError, EffectiveToolErrorCode};

    let host = super::HostFixture::open("coordinator").await;
    let tool = host.bind(super::make_subagent_tool(Vec::new()));
    let first = spawn_completed_child(&tool, &host.cwd, "first").await;
    let second = spawn_completed_child(&tool, &host.cwd, "second").await;
    let own_tool = super::make_subagent_tool(Vec::new()).with_parent_session(first.session.clone());
    let other_tool =
        super::make_subagent_tool(Vec::new()).with_parent_session(second.session.clone());
    let own = spawn_completed_child(&own_tool, &host.cwd, "own").await;
    let other = spawn_completed_child(&other_tool, &host.cwd, "other").await;
    assert_eq!(first.session.queue().drain_all_async().await.len(), 1);

    let def = lead_definition();
    let mut lead = tool
        .build_agent_from_def(&def, "lead", &host.cwd, None)
        .await
        .unwrap();
    tool.bind_new_child("lead", &def, &mut lead).unwrap();
    let tools = SessionBoundAssembler::new(&tool).bind_tools(
        &first.session,
        lead.tools.into_iter().map(Arc::from).collect(),
        lead.tool_filter,
    );
    let dispatcher = tools.iter().find(|tool| tool.name() == "Agent").unwrap();
    for target in [&other.child_thread_id, &second.child_thread_id] {
        let error = dispatcher
            .invoke(
                serde_json::json!({"resume_thread_id": target}),
                host.context(&[]),
            )
            .await
            .unwrap_err();
        let refusal = error.downcast_ref::<EffectiveToolError>().unwrap();
        assert_eq!(refusal.code, EffectiveToolErrorCode::PermissionDenied);
        assert!(refusal.message.contains("direct worker"));
    }
    let receipt = dispatcher
        .invoke(
            serde_json::json!({"resume_thread_id": own.child_thread_id}),
            host.context(&[]),
        )
        .await
        .unwrap();
    assert!(receipt.contains("action: resume"));
    wait_for_background_idle(own_tool.host().task_manager.as_ref().unwrap()).await;
    assert_eq!(first.session.queue().drain_all_async().await.len(), 1);
    assert_eq!(second.session.queue().drain_all_async().await.len(), 1);
}

#[tokio::test]
async fn worker_token_follows_its_lead_and_policy_is_persisted() {
    use peri_acp_types::thread::CancelPolicy;
    let dir = tempfile::tempdir().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let host = super::HostFixture::open_in_with_host(dir.path(), "lead", move |host| {
        host.register_runtime = Some(Arc::new(move |thread_id, token, _| {
            tx.send((thread_id, token)).unwrap();
        }));
    })
    .await;
    let root = host.bind(super::make_subagent_tool(Vec::new()));
    let lead = spawn_completed_child(&root, &host.cwd, "lead").await;
    assert_eq!(rx.try_recv().unwrap().0, lead.child_thread_id);
    let tool = super::make_subagent_tool(Vec::new()).with_parent_session(lead.session.clone());
    let definition = peri_mcp_core::agent_definition::parse_agent_file(
        "---\nname: worker\ndescription: Worker\n---\nExecute.",
    )
    .unwrap();
    tool.invoke_background_agent(
        "worker".into(),
        definition,
        "check".into(),
        host.cwd.clone(),
        None,
        Some(host.fresh_tool_call_id("worker")),
    )
    .await
    .unwrap();
    let (id, token) = rx.try_recv().unwrap();
    assert!(!token.is_cancelled());
    lead.session.config().cancel_token.cancel();
    assert!(token.is_cancelled());
    wait_for_background_idle(tool.host().task_manager.as_ref().unwrap()).await;
    let meta = host.fixture.load_meta(&id).await.unwrap();
    assert_eq!(meta.parent_thread_id.as_ref(), Some(&lead.child_thread_id));
    assert_eq!(meta.cancel_policy, CancelPolicy::Cascade);
}
