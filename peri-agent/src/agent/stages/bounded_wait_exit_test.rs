//! [回归测试] 有界等待必须在没有任何外部唤醒时到点退出。
//!
//! 历史故障：`BoundedWait` 只有状态、没有定时器，界只在「恰好发生唤醒」
//! （任务注册/终态/取消、用户输入）时才被重新求值——parked idle 下等待
//! 仍然无界（print `sleep 100000` 200s 被 SIGKILL；`sleep 300` 在 301s
//! 任务完成时才退出）。本测试用 tokio 时间控制证明：界本身会唤醒 loop，
//! 到点即写交接并结束 turn，不依赖任何外部事件。

use crate::agent::async_tasks::handoff::BoundedWait;

use crate::agent::stages::context::StageContext;
use crate::agent::stages::LoopResult;
use crate::session::test_resources::mock::MockSessionResources;

use peri_acp_types::tasks::{BgTaskKind, BgTaskRegistration, TaskManager as TaskManagerPort};
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::session_resources::SessionResources;

/// 构造一个「parked idle 且有一个永不结算任务」的 loop。
fn parked_context(
    bounded: std::sync::Arc<BoundedWait>,
    manager: std::sync::Arc<crate::agent::async_tasks::TaskManager>,
) -> StageContext {
    let session = crate::session::Session::new(
        Arc::from("/tmp/bounded-wait-exit"),
        crate::session::FrozenContext::builder().build(),
        Some("bounded-wait-root".into()),
    );
    let store = crate::session::test_resources::mock::MockSessionResources::new();
    *session.transcript().write() = crate::session::MessageTranscript::new()
        .with_persistence(store, "bounded-wait-root".into());
    parked_context_on(&session, bounded, manager)
}

/// 复用同一会话（同一 store / transcript）的 loop 上下文；每轮各自新建有界等待。
fn parked_context_on(
    session: &std::sync::Arc<crate::session::Session>,
    bounded: std::sync::Arc<BoundedWait>,
    manager: std::sync::Arc<crate::agent::async_tasks::TaskManager>,
) -> StageContext {
    let wait = std::sync::Arc::clone(&bounded);
    let handoff = std::sync::Arc::clone(&bounded);
    let deadline = std::sync::Arc::clone(&bounded);
    let busy = std::sync::Arc::clone(&manager);
    let handoff_manager = std::sync::Arc::clone(&manager);
    StageContext::builder(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_idle_waiting()
    .with_idle_registry(manager.registry().subscribe_activity())
    .with_idle_should_wait(std::sync::Arc::new(move || {
        wait.should_wait(busy.active_count() > 0)
    }))
    .with_handoff_deadline(std::sync::Arc::new(move || deadline.deadline()))
    .with_pending_handoff(std::sync::Arc::new(move || {
        if !handoff.take_due() {
            return None;
        }
        let tasks = handoff_manager.pending_handoff_tasks();
        (!tasks.is_empty()).then(|| {
            crate::agent::async_tasks::handoff::PendingHandoff::bounded_wait(
                tasks,
                handoff.waited(),
            )
        })
    }))
    .build()
}

fn register_never_settling_task(manager: &crate::agent::async_tasks::TaskManager) {
    TaskManagerPort::register(
        manager,
        BgTaskRegistration {
            task_id: "bg-parked".into(),
            kind: BgTaskKind::Shell,
            summary: "sleep 100000".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        },
    )
    .expect("the register fixture result is required for this assertion");
}

#[tokio::test(start_paused = true)]
async fn test_parked_idle_exits_at_the_bound_without_any_wakeup() {
    let manager = std::sync::Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_task(&manager);
    assert!(TaskManagerPort::active_count(manager.as_ref()) > 0);
    let bounded = BoundedWait::new(Duration::from_secs(120));
    let context = parked_context(std::sync::Arc::clone(&bounded), manager);
    let flag = context.async_ctx.idle_suspended_flag.clone();
    assert!(flag.is_none(), "测试不注入 suspended 标志，保持最小接线");

    let mut handle = tokio::spawn(crate::agent::stages::run_react_loop(context, 4));
    // 界内：没有任何外部唤醒时不得退出（parked）。
    assert!(
        tokio::time::timeout(Duration::from_secs(60), &mut handle)
            .await
            .is_err(),
        "界内不得退出：等待必须有界但不必提前"
    );
    // 越过 120s 界：定时器分支必须自己唤醒 loop → 写交接 → 退出。
    tokio::time::advance(Duration::from_secs(121)).await;
    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("到点必须自行退出（无外部唤醒）")
        .expect("loop task 不应 panic");
    assert!(
        matches!(result, LoopResult::Completed),
        "到点退出应为正常完成，实际 {result:?}"
    );
}

// 无未结算任务时不得进入挂起：loop 立即退出，不等待 120s 界。
#[tokio::test(start_paused = true)]
async fn test_idle_without_pending_work_does_not_park() {
    let bounded = BoundedWait::new(Duration::from_secs(120));
    let session = crate::session::Session::new(
        Arc::from("/tmp/bounded-wait-no-work"),
        crate::session::FrozenContext::builder().build(),
        None,
    );
    let wait = std::sync::Arc::clone(&bounded);
    let deadline = std::sync::Arc::clone(&bounded);
    let context = StageContext::builder(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_idle_should_wait(std::sync::Arc::new(move || wait.should_wait(false)))
    .with_handoff_deadline(std::sync::Arc::new(move || deadline.deadline()))
    .build();
    let started = tokio::time::Instant::now();
    let result = crate::agent::stages::run_react_loop(context, 4).await;
    assert!(matches!(result, LoopResult::Completed));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "无未结算任务时不得进入有界等待"
    );
    assert!(bounded.deadline().is_none(), "未进入等待时不存在截止窗口");
}

// T2：同一长任务跨两次用户执行、两轮都到点交接；第二轮不得把交接失败升级成
// AgentExecutionFailed，原任务归属与状态也不得被这次交接伪造改变。
#[tokio::test(start_paused = true)]
async fn test_second_turn_handoff_of_the_same_pending_set_completes() {
    let manager = std::sync::Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_task(&manager);
    let session = crate::session::Session::new(
        Arc::from("/tmp/bounded-wait-exit"),
        crate::session::FrozenContext::builder().build(),
        Some("bounded-wait-root".into()),
    );
    let store = crate::session::test_resources::mock::MockSessionResources::new();
    *session.transcript().write() = crate::session::MessageTranscript::new()
        .with_persistence(store.clone(), "bounded-wait-root".into());

    for turn in 0..2 {
        let bounded = BoundedWait::new(Duration::from_secs(120));
        let context = parked_context_on(&session, bounded, std::sync::Arc::clone(&manager));
        let mut handle = tokio::spawn(crate::agent::stages::run_react_loop(context, 4));
        assert!(
            tokio::time::timeout(Duration::from_secs(60), &mut handle)
                .await
                .is_err(),
            "turn {turn}: 界内不得退出"
        );
        tokio::time::advance(Duration::from_secs(121)).await;
        let result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("到点必须自行退出")
            .expect("loop task 不应 panic");
        assert!(
            matches!(result, LoopResult::Completed),
            "turn {turn}: 同一 pending 集合的第二次交接不得让整轮失败，实际 {result:?}"
        );
        assert_eq!(
            TaskManagerPort::active_count(manager.as_ref()),
            1,
            "交接不得伪造任务的终态或归属"
        );
    }

    let reminders = store
        .payloads_of(&"bounded-wait-root".to_owned())
        .into_iter()
        .filter(|payload| {
            matches!(
                payload,
                peri_acp_types::store::PersistedPayload::SystemReminder { .. }
            )
        })
        .count();
    assert_eq!(reminders, 1, "同一集合跨轮次只保留一条交接记录");
}

// ── Coordinator：Agent 是 detach 的后台单元 ──────────────────────────────────

fn session_with_store(
    thread_id: &str,
) -> (Arc<crate::session::Session>, Arc<MockSessionResources>) {
    let session = crate::session::Session::new(
        Arc::from("/tmp/bounded-wait-coordinator"),
        crate::session::FrozenContext::builder().build(),
        Some(thread_id.into()),
    );
    let store = MockSessionResources::new();
    *session.transcript().write() =
        crate::session::MessageTranscript::new().with_persistence(store.clone(), thread_id.into());
    (session, store)
}

fn register_never_settling_kind(
    manager: &crate::agent::async_tasks::TaskManager,
    task_id: &str,
    kind: BgTaskKind,
) {
    TaskManagerPort::register(
        manager,
        BgTaskRegistration {
            task_id: task_id.into(),
            kind,
            summary: "coordinator fixture".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        },
    )
    .expect("the register fixture result is required for this assertion");
}

/// 与 `stage_assembly` 的 coordinator 分支同构：turn 退出忽略 Agent，但
/// 完成提醒可见的活动探针仍包含 Agent；退出时写 canonical 交接。
fn coordinator_context_on(
    session: &Arc<crate::session::Session>,
    bounded: Arc<BoundedWait>,
    manager: Arc<crate::agent::async_tasks::TaskManager>,
) -> StageContext {
    use crate::agent::async_tasks::handoff::{turn_waits_for_background, PendingHandoff};
    let wait = Arc::clone(&bounded);
    let deadline = Arc::clone(&bounded);
    let handoff = Arc::clone(&bounded);
    let wait_manager = Arc::clone(&manager);
    let handoff_manager = Arc::clone(&manager);
    let activity_manager = Arc::clone(&manager);
    StageContext::builder(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_idle_waiting()
    .with_idle_registry(manager.registry().subscribe_activity())
    .with_async_result_mailbox(session.async_result_mailbox())
    .with_idle_should_wait(Arc::new(move || {
        let busy = turn_waits_for_background(&wait_manager, true, false);
        wait.should_wait(busy)
    }))
    .with_background_activity(Arc::new(move || activity_manager.active_count() > 0))
    .with_handoff_deadline(Arc::new(move || deadline.deadline()))
    .with_pending_handoff(Arc::new(move || {
        let due = handoff.take_due();
        let detached_agent = handoff_manager.count_by_kind(BgTaskKind::Agent) > 0;
        if !due && !detached_agent {
            return None;
        }
        let tasks = handoff_manager.pending_handoff_tasks();
        (!tasks.is_empty()).then(|| {
            if due {
                PendingHandoff::bounded_wait(tasks, handoff.waited())
            } else {
                PendingHandoff::detached_agent(tasks)
            }
        })
    }))
    .build()
}

/// [回归] coordinator 派发后台 Agent 后 turn 必须立即结束，同时子代理仍在运行，
/// 且退出留下可供关闭/恢复对账的 canonical 交接。
#[tokio::test(start_paused = true)]
async fn test_coordinator_turn_exits_while_detached_agent_runs() {
    use crate::agent::agent_context::AgentContext;
    use crate::middleware::MiddlewareState;

    let manager = Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_kind(&manager, "bg-agent", BgTaskKind::Agent);
    let (session, store) = session_with_store("bounded-wait-coordinator");
    let bounded = BoundedWait::new(Duration::from_secs(120));
    let context = coordinator_context_on(&session, Arc::clone(&bounded), Arc::clone(&manager));

    let state = AgentContext::from_stage(&context);
    assert!(
        MiddlewareState::has_active_background_tasks(&state),
        "Todo/Goal 仍须看到 detach 的 Agent 活动"
    );
    drop(state);

    let result = tokio::time::timeout(
        Duration::from_secs(1),
        crate::agent::stages::run_react_loop(context, 4),
    )
    .await
    .expect("coordinator turn must not wait for a detached agent");
    assert!(matches!(result, LoopResult::Completed));
    assert!(
        bounded.deadline().is_none(),
        "忽略 Agent 时不得进入有界等待窗口"
    );
    assert_eq!(
        TaskManagerPort::active_count(manager.as_ref()),
        1,
        "turn 结束时子代理必须仍在运行"
    );

    let reminders: Vec<_> = store
        .payloads_of(&"bounded-wait-coordinator".to_owned())
        .into_iter()
        .filter_map(|payload| match payload {
            peri_acp_types::store::PersistedPayload::SystemReminder { reminder, .. } => {
                Some(reminder)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        reminders.len(),
        1,
        "detach 的 Agent 退出后仍须留下 canonical 交接记录"
    );
    let reminder = reminders[0].as_reminder();
    assert_eq!(
        reminder.kind,
        crate::agent::async_tasks::handoff::DETACHED_AGENT_REMINDER_KIND
    );
    assert_eq!(
        reminder.severity,
        peri_acp_types::system_reminder::ReminderSeverity::Info,
        "正常 detach 不是失败，不得使用 Error 级提醒"
    );
    assert_eq!(
        reminder.delivery,
        peri_acp_types::system_reminder::ReminderDelivery::Required
    );
    assert!(reminder.body.contains("still running"), "{}", reminder.body);
    assert!(
        !reminder.body.contains("bounded wait"),
        "detach 路径不得复用 bounded wait 文案: {}",
        reminder.body
    );
    assert_eq!(
        reminder.summary.as_deref(),
        Some("detached agents still running: pending 1")
    );
    assert_eq!(reminder.metadata["reason"], "coordinator_detached");
    assert_eq!(
        reminders[0].as_reminder().metadata["tasks"][0]["task_id"],
        "bg-agent",
        "交接必须记录未结 Agent 身份，供 resume 对账"
    );

    // 从 store 重新装载（resume 的可见面）必须仍能读到同一 detach 记录。
    let snapshot = store
        .load_session_snapshot(&"bounded-wait-coordinator".to_owned())
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    let restored: Vec<_> = snapshot
        .payloads
        .iter()
        .filter_map(|payload| match payload {
            peri_acp_types::store::PersistedPayload::SystemReminder { reminder, .. } => {
                Some(reminder)
            }
            _ => None,
        })
        .collect();
    assert_eq!(restored.len(), 1, "resume 必须看到 detach 交接记录");
    assert_eq!(
        restored[0].as_reminder().kind,
        crate::agent::async_tasks::handoff::DETACHED_AGENT_REMINDER_KIND
    );
}

/// [回归] 上一轮仍在运行的 Agent 不得把下一轮用户 turn 拖入等待。
#[tokio::test(start_paused = true)]
async fn test_new_coordinator_turn_does_not_wait_for_previous_agent() {
    let manager = Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_kind(&manager, "bg-previous", BgTaskKind::Agent);
    let (session, store) = session_with_store("bounded-wait-coordinator-turns");

    for turn in 0..2 {
        let bounded = BoundedWait::new(Duration::from_secs(120));
        let context = coordinator_context_on(&session, bounded, Arc::clone(&manager));
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            crate::agent::stages::run_react_loop(context, 4),
        )
        .await
        .unwrap_or_else(|_| panic!("turn {turn}: 不得等待上一轮的 Agent"));
        assert!(matches!(result, LoopResult::Completed), "turn {turn}");
    }
    assert_eq!(TaskManagerPort::active_count(manager.as_ref()), 1);
    let reminders = store
        .payloads_of(&"bounded-wait-coordinator-turns".to_owned())
        .into_iter()
        .filter(|payload| {
            matches!(
                payload,
                peri_acp_types::store::PersistedPayload::SystemReminder { .. }
            )
        })
        .count();
    assert_eq!(reminders, 1, "同一 pending 集合跨轮次只保留一条交接记录");
}

/// coordinator 只忽略 Agent：非 Agent 任务仍进入原有多任务等待，到点写交接。
#[tokio::test(start_paused = true)]
async fn test_coordinator_turn_still_waits_for_non_agent_work() {
    let manager = Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_kind(&manager, "bg-shell", BgTaskKind::Shell);
    let (session, store) = session_with_store("bounded-wait-coordinator-shell");
    let bounded = BoundedWait::new(Duration::from_secs(120));
    let context = coordinator_context_on(&session, bounded, manager);
    let mut handle = tokio::spawn(crate::agent::stages::run_react_loop(context, 4));
    assert!(
        tokio::time::timeout(Duration::from_secs(60), &mut handle)
            .await
            .is_err(),
        "非 Agent 任务仍须在界内等待"
    );
    tokio::time::advance(Duration::from_secs(121)).await;
    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("到点必须自行退出")
        .expect("loop task must not panic");
    assert!(matches!(result, LoopResult::Completed));

    let reminders: Vec<_> = store
        .payloads_of(&"bounded-wait-coordinator-shell".to_owned())
        .into_iter()
        .filter_map(|payload| match payload {
            peri_acp_types::store::PersistedPayload::SystemReminder { reminder, .. } => {
                Some(reminder)
            }
            _ => None,
        })
        .collect();
    assert_eq!(reminders.len(), 1, "到点仍须留下 bounded-wait 交接");
    let reminder = reminders[0].as_reminder();
    assert_eq!(reminder.kind, "pending_handoff");
    assert_eq!(
        reminder.severity,
        peri_acp_types::system_reminder::ReminderSeverity::Error,
        "真正到点的有界等待保持 Error 级"
    );
    assert!(reminder.body.contains("after the bounded wait"));
}

/// [回归] turn 已结束后，Agent 完成结果仍以 MQ Defer（ensure_processing）进入
/// 同一会话队列，并在下一轮被消费；交付通道不依赖 turn 保持挂起。
#[tokio::test(start_paused = true)]
async fn test_detached_agent_completion_is_delivered_after_turn_done() {
    use crate::agent::async_tasks::delivery::{terminal_delivery_id, SessionTerminalDelivery};
    use crate::agent::events::BackgroundTaskResult;
    use crate::agent::react::{ReactLLM, Reasoning, StreamingContext};
    use crate::messages::BaseMessage;
    use peri_acp_types::session::{MessageKind, MessagePolicy, MessageSource};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingLlm(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl ReactLLM for CountingLlm {
        async fn generate_reasoning(
            &self,
            _messages: &[BaseMessage],
            _tools: &[&dyn crate::tools::BaseTool],
            _streaming: Option<StreamingContext>,
        ) -> crate::error::AgentResult<Reasoning> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Reasoning::with_answer("", "done"))
        }
        fn model_name(&self) -> String {
            "bounded-wait-delivery".into()
        }
    }

    let manager = Arc::new(crate::agent::async_tasks::TaskManager::new());
    register_never_settling_kind(&manager, "bg-agent", BgTaskKind::Agent);
    let (session, _store) = session_with_store("bounded-wait-delivery");
    let bounded = BoundedWait::new(Duration::from_secs(120));
    let context = coordinator_context_on(&session, bounded, Arc::clone(&manager));
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        crate::agent::stages::run_react_loop(context, 4),
    )
    .await
    .expect("turn must end before the agent completes");
    assert!(matches!(result, LoopResult::Completed));

    let completion = BackgroundTaskResult {
        task_id: "bg-agent".into(),
        agent_name: "explorer".into(),
        prompt_summary: "coordinator task".into(),
        success: true,
        output: "result".into(),
        tool_calls_count: 1,
        duration_ms: 5,
        child_thread_id: Some("child-thread".into()),
        timed_out: false,
        subagent_failure: None,
        shell_output: None,
    };
    let reminder =
        crate::session::async_router::background_result_reminder(&completion, BgTaskKind::Agent);
    let delivery_id = terminal_delivery_id("bg-agent", "terminal");
    let delivery = SessionTerminalDelivery::for_queue_with_mailbox(
        session.queue().clone(),
        session.async_result_mailbox(),
    );
    delivery
        .deliver(delivery_id, &reminder, MessageSource::SubAgentComplete)
        .await
        .expect("completion delivery must be accepted after TurnDone");
    // 同一终态重放不得产生第二条队列项。
    delivery
        .deliver(delivery_id, &reminder, MessageSource::SubAgentComplete)
        .await
        .expect("duplicate completion delivery must stay idempotent");

    let queued = session
        .queue()
        .snapshot()
        .await
        .expect("the snapshot fixture result is required for this assertion");
    assert_eq!(queued.len(), 1, "完成结果不得重复入队");
    assert_eq!(queued[0].kind, MessageKind::Defer);
    assert_eq!(queued[0].policy, MessagePolicy::ensure_processing());
    assert_eq!(queued[0].delivery_id, Some(delivery_id));

    let calls = Arc::new(AtomicUsize::new(0));
    let second_turn = StageContext::builder(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_async_result_mailbox(session.async_result_mailbox())
    .with_llm(Arc::new(CountingLlm(Arc::clone(&calls))))
    .build();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        crate::agent::stages::run_react_loop(second_turn, 4),
    )
    .await
    .expect("continuation turn must consume the delivered result");
    assert!(matches!(result, LoopResult::Completed));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "完成结果必须驱动下一轮推理"
    );
    assert!(
        session
            .queue()
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .is_empty(),
        "Defer 必须被下一轮消费"
    );
}
