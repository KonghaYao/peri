use crate::agent::async_tasks::TaskManager;
use crate::agent::events::BackgroundTaskResult;
use crate::messages::BaseMessage;
use crate::middleware::chain::MiddlewareChain;

use crate::session::subagent::tests::resume_owner_reuse::FailWithoutResidual;
use crate::session::subagent::tests::EchoLLM;
use crate::session::subagent::types::SubagentChainAssembler;
use crate::session::subagent::types::SubagentChainContext;

use crate::session::subagent::types::SubagentHost;
use crate::session::subagent::ParkedChildOwner;
use crate::session::subagent::SessionFactory;
use crate::session::test_resources::mock::MockSessionResources;
use crate::session::{FrozenContext, MessageQueue, Session};
use crate::thread::ThreadMeta;
use peri_acp_types::tasks::{BgTaskKind, BgTaskRegistration, TaskManager as _};
use peri_acp_types::thread::AgentStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const RESULT_A: &str = "RESULT_A_UNCOVERED_FACT";
const RESULT_B: &str = "RESULT_B_LATE_FACT";

fn shell_result(id: &str, output: &str) -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: id.into(),
        agent_name: "shell".into(),
        prompt_summary: "shell".into(),
        success: true,
        output: output.into(),
        tool_calls_count: 0,
        duration_ms: 0,
        child_thread_id: None,
        timed_out: false,
        subagent_failure: None,
        shell_output: None,
    }
}

fn register_shell(
    manager: &TaskManager,
    id: &str,
) -> peri_acp_types::tasks::TaskRegistrationTicket {
    let ticket = manager
        .register(BgTaskRegistration {
            task_id: id.into(),
            kind: BgTaskKind::Shell,
            summary: "测试后台任务".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        })
        .expect("the register fixture result is required for this assertion");
    // The synthetic task has no process; mailbox/result responsibility remains.
    manager.confirm_external_execution_stopped(&ticket);
    ticket
}

#[derive(Clone)]
struct ResumeModel {
    messages: Arc<parking_lot::Mutex<Vec<Vec<BaseMessage>>>>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    first: Arc<AtomicBool>,
}

impl ResumeModel {
    async fn respond(
        &self,
        request: peri_model::ModelRequest,
        _cancellation: CancellationToken,
    ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
        self.messages
            .lock()
            .push(crate::session::test_resources::mock::model::base_messages(
                &request,
            ));
        if self.first.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        crate::session::test_resources::mock::model::text_events("已处理结果")
    }
}
crate::fixture_model_impl!(ResumeModel);

type CapturedSession = (
    std::sync::Weak<Session>,
    peri_acp_types::tasks::OnBgCompleteFn,
);

struct CaptureSessionAssembler(Arc<parking_lot::Mutex<Option<CapturedSession>>>);

impl SubagentChainAssembler for CaptureSessionAssembler {
    fn assemble(&self, _ctx: &SubagentChainContext) -> MiddlewareChain {
        MiddlewareChain::new()
    }

    fn bind_tools(
        &self,
        session: &Arc<Session>,
        tools: Vec<Arc<dyn crate::tools::BaseTool>>,
        _filter: crate::session::tool_catalog::ToolFilter,
    ) -> Vec<Arc<dyn crate::tools::BaseTool>> {
        *self.0.lock() = Some((
            Arc::downgrade(session),
            session
                .subagent_host()
                .expect("the subagent host fixture result is required for this assertion")
                .on_bg_complete
                .clone()
                .expect("the clone fixture result is required for this assertion"),
        ));
        tools
    }
}

async fn failed_child_resume_preserves_result_in_history() {
    let store = MockSessionResources::new();
    let child_id = uuid::Uuid::now_v7().to_string();
    let mut meta = ThreadMeta::new_at("/tmp", peri_time::now_wall());
    meta.id = child_id.clone();
    meta.parent_thread_id = Some("parent-thread".into());
    store
        .create_resumable_thread(meta)
        .await
        .expect("the create resumable thread fixture result is required for this assertion");
    store
        .update_thread_status(&child_id, "error")
        .await
        .expect("the update thread status fixture result is required for this assertion");
    let parent_manager = Arc::new(TaskManager::new());
    let child_manager = Arc::new(TaskManager::new());
    let ticket_a = register_shell(&child_manager, "task-A");
    let ticket_b = register_shell(&child_manager, "task-B");
    let owner = ParkedChildOwner::new(
        child_id.clone(),
        "parent-thread".into(),
        child_manager.clone(),
        MessageQueue::bind(store.clone(), child_id.clone()),
        Some(store.clone()),
        None,
    );
    parent_manager
        .register_child_owner(owner.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let parent = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(parent_manager.clone()),
        ..Default::default()
    });
    let initial_delivery = crate::session::bg_complete::task_bg_complete_callback(
        crate::session::bg_complete::queue_terminal_delivery(owner.queue.clone()),
    );
    child_manager
        .settle_completed(
            &ticket_a,
            shell_result("task-A", RESULT_A),
            initial_delivery,
        )
        .expect("the settle completed fixture result is required for this assertion");
    let result_a_id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("task-A", "terminal");
    let mut failed_config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            Arc::new(FailWithoutResidual),
            "fixture-scripted",
        ),
        Some(parent_manager.clone()),
        None,
    );
    let captured = Arc::new(parking_lot::Mutex::new(None));
    failed_config.chain_assembler = Arc::new(CaptureSessionAssembler(captured.clone()));
    let (failed_tx, failed_rx) = tokio::sync::oneshot::channel();
    let failed_tx = parking_lot::Mutex::new(Some(failed_tx));
    failed_config.on_bg_complete = Some(Arc::new(move |result, _| {
        if let Some(sender) = failed_tx.lock().take() {
            let _ = sender.send(result.clone());
        }
        Ok(())
    }));
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    failed_config.deregister_runtime = Some(Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    }));
    let spawned = SessionFactory::resume_subagent(Some(&parent), failed_config)
        .await
        .expect("首次后台执行必须启动");
    let result = tokio::time::timeout(Duration::from_secs(10), failed_rx)
        .await
        .expect("首次失败必须交付")
        .expect("the expect fixture result is required for this assertion");
    assert!(!result.success);
    drop(spawned);
    let (old_session, old_delivery) = captured.lock().take().expect("必须捕获原会话的资源路由");
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("首次执行必须排空并结算")
        .expect("the expect fixture result is required for this assertion");
    assert!(store
        .payloads_of(&child_id)
        .iter()
        .any(|payload| payload.id() == result_a_id));
    assert_eq!(child_manager.active_count(), 1, "任务 B 必须仍在运行");
    assert!(owner.receipt().is_some(), "任务 B 必须可靠交接");
    tokio::time::timeout(Duration::from_secs(10), async {
        while old_session.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("资源 owner 不得保留旧计算 session");

    let messages = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let model = ResumeModel {
        messages: messages.clone(),
        entered: entered.clone(),
        release: release.clone(),
        first: Arc::new(AtomicBool::new(true)),
    };
    let mut resumed_config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            Arc::new(model),
            "fixture-scripted",
        ),
        Some(parent_manager),
        None,
    );
    let (resumed_tx, resumed_rx) = tokio::sync::oneshot::channel();
    let resumed_tx = parking_lot::Mutex::new(Some(resumed_tx));
    resumed_config.on_bg_complete = Some(Arc::new(move |result, _| {
        if let Some(sender) = resumed_tx.lock().take() {
            let _ = sender.send(result.clone());
        }
        Ok(())
    }));
    let resumed_call = tokio::spawn(async move {
        SessionFactory::resume_subagent(Some(&parent), resumed_config).await
    });
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("新执行必须进入主模型");
    let excluded = store.flags(&result_a_id).excluded;
    let reason_contains_result = messages.lock()[0]
        .iter()
        .any(|message| message.content().contains(RESULT_A));
    assert!(
        !excluded && reason_contains_result,
        "未确认结果必须进入实际请求，excluded={excluded}, reason_contains={reason_contains_result}"
    );
    assert_eq!(
        child_manager
            .registry()
            .list_tasks_full()
            .iter()
            .filter(|task| task.task_id == "task-B")
            .count(),
        1,
        "resume 不得重复注册任务"
    );
    let result_b = shell_result("task-B", RESULT_B);
    child_manager
        .settle_completed(&ticket_b, result_b.clone(), old_delivery.clone())
        .expect("the settle completed fixture result is required for this assertion");
    old_delivery(&result_b, BgTaskKind::Shell)
        .expect("the old delivery fixture result is required for this assertion");
    let result_b_id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("task-B", "terminal");
    assert_eq!(
        owner
            .queue
            .snapshot_sync()
            .iter()
            .filter(|message| message.delivery_id == Some(result_b_id))
            .count(),
        1,
        "重复交付不得再次入队"
    );
    assert_eq!(child_manager.active_count(), 0);
    release.notify_one();
    let resumed = tokio::time::timeout(Duration::from_secs(10), resumed_call)
        .await
        .expect("恢复调用必须结束")
        .expect("the expect fixture result is required for this assertion")
        .expect("可靠交接后必须允许 resume");
    assert_eq!(resumed.child_thread_id, child_id);
    let resumed_result = tokio::time::timeout(Duration::from_secs(10), resumed_rx)
        .await
        .expect("恢复执行必须处理 B 后完成")
        .expect("the expect fixture result is required for this assertion");
    assert!(resumed_result.success);
    let protected = resumed.session.transcript().read().compact_protected_ids();
    assert!(!protected.contains(&result_a_id) && !protected.contains(&result_b_id));
    let seen = messages.lock();
    assert!(seen
        .iter()
        .flatten()
        .any(|message| message.content().contains(RESULT_B)));
}

/// [回归测试] 模型失败交接后，后台 resume 保留未确认结果。
#[tokio::test(start_paused = true)]
async fn test_failed_child_background_resume_preserves_result_in_history() {
    failed_child_resume_preserves_result_in_history().await;
}

/// [回归测试] 没有进程内 owner 的冷恢复只加载历史，不重建任务或结果责任。
#[tokio::test]
async fn test_cold_resume_rebuilds_protection_without_recreating_tasks() {
    use peri_acp_types::session_resources::SessionResources as _;

    let store = MockSessionResources::new();
    let child_id = uuid::Uuid::now_v7().to_string();
    let mut meta = ThreadMeta::new_at("/tmp", peri_time::now_wall());
    meta.id = child_id.clone();
    meta.parent_thread_id = Some("parent-thread".into());
    store
        .create_resumable_thread(meta)
        .await
        .expect("the create resumable thread fixture result is required for this assertion");
    store
        .update_thread_status(&child_id, "error")
        .await
        .expect("the update thread status fixture result is required for this assertion");
    let id = crate::agent::async_tasks::delivery::terminal_delivery_id("old-task", "terminal");
    let reminder = crate::session::async_router::background_result_reminder(
        &shell_result("old-task", RESULT_A),
        BgTaskKind::Shell,
    );
    store
        .append_reminder_if_absent(&child_id, id, &reminder)
        .await
        .expect("the append reminder if absent fixture result is required for this assertion");
    let parent_manager = Arc::new(TaskManager::new());
    let parent = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(parent_manager),
        ..Default::default()
    });
    let resumed = SessionFactory::resume_subagent(
        Some(&parent),
        crate::session::subagent::tests::resume_config(store, child_id.clone()),
    )
    .await
    .expect("冷恢复必须允许从历史开始新执行");
    assert_eq!(resumed.child_thread_id, child_id);
    assert!(resumed.session.transcript().read().get(id).is_some());
    assert!(resumed
        .session
        .transcript()
        .read()
        .compact_protected_ids()
        .contains(&id));
    assert!(resumed
        .session
        .subagent_host()
        .expect("the subagent host fixture result is required for this assertion")
        .task_manager
        .as_ref()
        .expect("the as ref fixture result is required for this assertion")
        .registry()
        .list_tasks_full()
        .is_empty());
}

async fn confirmed_handoff_terminal_write_failure() {
    let store = MockSessionResources::new();
    let child_id = uuid::Uuid::now_v7().to_string();
    let mut meta = ThreadMeta::new_at("/tmp", peri_time::now_wall());
    meta.id = child_id.clone();
    meta.parent_thread_id = Some("parent-thread".into());
    store
        .create_resumable_thread(meta)
        .await
        .expect("the create resumable thread fixture result is required for this assertion");
    store
        .update_thread_status(&child_id, "error")
        .await
        .expect("the update thread status fixture result is required for this assertion");
    let parent_manager = Arc::new(TaskManager::new());
    let child_manager = Arc::new(TaskManager::new());
    register_shell(&child_manager, "status-shell");
    let owner = ParkedChildOwner::new(
        child_id.clone(),
        "parent-thread".into(),
        child_manager,
        MessageQueue::new(),
        Some(store.clone()),
        None,
    );
    parent_manager
        .register_child_owner(owner.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let parent = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(parent_manager.clone()),
        ..Default::default()
    });
    let mut config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            Arc::new(FailWithoutResidual),
            "fixture-scripted",
        ),
        Some(parent_manager),
        None,
    );
    let stopped_store = store.clone();
    config.on_subagent_stop = Some(Arc::new(move |_, _, _, _, _| {
        stopped_store.restrict_to_history_read_only();
    }));
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let result_tx = parking_lot::Mutex::new(Some(result_tx));
    config.on_bg_complete = Some(Arc::new(move |result, _| {
        if let Some(sender) = result_tx.lock().take() {
            let _ = sender.send(result.clone());
        }
        Ok(())
    }));
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let finished_tx = parking_lot::Mutex::new(Some(finished_tx));
    config.deregister_runtime = Some(Arc::new(move |_| {
        if let Some(sender) = finished_tx.lock().take() {
            let _ = sender.send(());
        }
    }));
    SessionFactory::resume_subagent(Some(&parent), config)
        .await
        .expect("后台执行必须启动");
    let result = tokio::time::timeout(Duration::from_secs(10), result_rx)
        .await
        .expect("终态写失败必须交付")
        .expect("the expect fixture result is required for this assertion");
    assert!(!result.success);
    assert!(result.output.contains("terminal status write failed"));
    tokio::time::timeout(Duration::from_secs(10), finished_rx)
        .await
        .expect("旧执行必须完成")
        .expect("the expect fixture result is required for this assertion");
    assert!(owner.receipt().is_some(), "交接必须先成功提交");
    assert!(owner.pending_receipt().is_none());
    assert!(owner
        .failure()
        .expect("the failure fixture result is required for this assertion")
        .contains("terminal_status_persist_failed"));
    let error = SessionFactory::resume_subagent(
        Some(&parent),
        crate::session::subagent::tests::resume_config(store, child_id),
    )
    .await
    .expect_err("终态写入失败必须拒绝 resume")
    .to_string();
    assert!(error.contains("settlement is unconfirmed"), "{error}");
}

/// [回归测试] 装配后后台注册失败不能把已有 Blocked 责任提前改成 Ready。
#[tokio::test]
async fn test_failed_resume_registration_retains_queued_result() {
    use crate::session::MessageSource;

    let store = MockSessionResources::new();
    let child_id = uuid::Uuid::now_v7().to_string();
    let mut meta = ThreadMeta::new_at("/tmp", peri_time::now_wall());
    meta.id = child_id.clone();
    meta.parent_thread_id = Some("parent-thread".into());
    store
        .create_resumable_thread(meta)
        .await
        .expect("the create resumable thread fixture result is required for this assertion");
    store
        .update_thread_status(&child_id, "error")
        .await
        .expect("the update thread status fixture result is required for this assertion");
    let parent_manager = Arc::new(TaskManager::new());
    let owner = ParkedChildOwner::new(
        child_id.clone(),
        "parent-thread".into(),
        Arc::new(TaskManager::new()),
        MessageQueue::new(),
        Some(store.clone()),
        None,
    );
    let id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("preflight-task", "terminal");
    let reminder = crate::session::async_router::background_result_reminder(
        &shell_result("preflight-task", RESULT_A),
        BgTaskKind::Shell,
    );
    crate::session::bg_complete::queue_terminal_delivery(owner.queue.clone())
        .deliver(id, &reminder, MessageSource::ShellComplete)
        .await
        .unwrap();
    parent_manager
        .register_child_owner(owner.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let parent = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(parent_manager),
        ..Default::default()
    });
    let config = crate::session::subagent::tests::resume_config_with(
        store.clone(),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        None,
        None,
    );
    let error = SessionFactory::resume_subagent(Some(&parent), config)
        .await
        .expect_err("缺少后台任务 manager 必须拒绝注册")
        .to_string();
    assert!(error.contains("no task manager configured"), "{error}");
    assert!(owner
        .queue
        .snapshot_sync()
        .iter()
        .any(|m| m.delivery_id == Some(id)));
    assert_eq!(
        store
            .load_meta(&child_id)
            .await
            .expect("the load meta fixture result is required for this assertion")
            .agent_status,
        AgentStatus::Error
    );
}

/// [回归测试] 已确认交接后，后台终态状态写入失败仍拒绝 resume。
#[tokio::test(start_paused = true)]
async fn test_background_confirmed_handoff_terminal_write_failure_blocks_resume() {
    confirmed_handoff_terminal_write_failure().await;
}

/// [回归测试] 后台 resume 已开始但未结算即被强制取消时，必须保留未移交的结果。
#[tokio::test(start_paused = true)]
async fn test_background_forced_abort_retains_uncommitted_results() {
    use crate::session::MessageSource;

    let store = MockSessionResources::new();
    let child_id = uuid::Uuid::now_v7().to_string();
    let mut meta = ThreadMeta::new_at("/tmp", peri_time::now_wall());
    meta.id = child_id.clone();
    meta.parent_thread_id = Some("parent-thread".into());
    store
        .create_resumable_thread(meta)
        .await
        .expect("the create resumable thread fixture result is required for this assertion");
    store
        .update_thread_status(&child_id, "error")
        .await
        .expect("the update thread status fixture result is required for this assertion");
    let parent_manager = Arc::new(TaskManager::new());
    let owner = ParkedChildOwner::new(
        child_id.clone(),
        "parent-thread".into(),
        Arc::new(TaskManager::new()),
        MessageQueue::new(),
        Some(store.clone()),
        None,
    );
    let blocked_id = crate::agent::async_tasks::delivery::terminal_delivery_id(
        "blocked-before-resume",
        "terminal",
    );
    let reminder = crate::session::async_router::background_result_reminder(
        &shell_result("blocked-before-resume", RESULT_A),
        BgTaskKind::Shell,
    );
    crate::session::bg_complete::queue_terminal_delivery(owner.queue.clone())
        .deliver(blocked_id, &reminder, MessageSource::ShellComplete)
        .await
        .unwrap();
    let delivery = crate::session::bg_complete::task_bg_complete_callback(
        crate::session::bg_complete::queue_terminal_delivery(owner.queue.clone()),
    );
    delivery(&shell_result("receive-gate", RESULT_B), BgTaskKind::Shell)
        .expect("the delivery fixture result is required for this assertion");
    let queued_id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("receive-gate", "terminal");
    parent_manager
        .register_child_owner(owner.clone())
        .expect("the register child owner fixture result is required for this assertion");
    let parent = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some("parent-thread".into()),
    );
    parent.set_subagent_host(SubagentHost {
        task_manager: Some(parent_manager.clone()),
        ..Default::default()
    });
    let (entered, release) = owner.queue.gate_next_receive();
    let config = crate::session::subagent::tests::resume_config_with(
        store,
        child_id,
        crate::session::test_resources::mock::model::fixture_source(
            Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        Some(parent_manager.clone()),
        None,
    );
    let spawned = SessionFactory::resume_subagent(Some(&parent), config)
        .await
        .expect("后台恢复必须启动");
    tokio::time::timeout(Duration::from_secs(10), entered)
        .await
        .expect("Receive 必须卡在规范提交")
        .expect("the expect fixture result is required for this assertion");
    parent_manager
        .cancel(&spawned.task_id)
        .expect("the cancel fixture result is required for this assertion");
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(4)).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while owner.failure().is_none() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("强制 abort 必须留下未确认结算");
    assert!(release.send(()).is_err(), "持久化 future 必须已被强制中止");
    assert!(owner.check_resume().unwrap_err().contains("unconfirmed"));
    let remaining = owner.queue.snapshot_sync();
    for id in [blocked_id, queued_id] {
        assert_eq!(
            remaining
                .iter()
                .filter(|row| row.delivery_id == Some(id))
                .count(),
            1
        );
    }
}
