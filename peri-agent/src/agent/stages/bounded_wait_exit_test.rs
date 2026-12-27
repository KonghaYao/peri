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

use peri_acp_types::tasks::{BgTaskKind, BgTaskRegistration, TaskManager as TaskManagerPort};
use std::sync::Arc;
use std::time::Duration;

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
        session.start_attempt(),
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
        session.start_attempt(),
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
