//! 后台 child 终态结算：终态、工作意图与结果接纳在同一次存储提交里。

use crate::agent::events::BackgroundTaskResult;
use crate::session::subagent::terminal_settlement::TerminalMqRoute;
use crate::session::test_resources::TestSession;

use peri_acp_types::thread::{AgentStatus, WorkState};

fn result(task_id: &str) -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: task_id.into(),
        agent_name: "fixture".into(),
        prompt_summary: "task".into(),
        success: true,
        output: "done".into(),
        tool_calls_count: 0,
        duration_ms: 0,
        child_thread_id: Some("child".into()),
        timed_out: false,
        subagent_failure: None,
        shell_output: None,
    }
}

fn route(session: &TestSession, target: peri_acp_types::thread::ThreadId) -> TerminalMqRoute {
    TerminalMqRoute {
        store: session.resources(),
        target,
    }
}

/// 一次提交同时成立：终态、续跑意图与目标 MQ 行。
#[tokio::test]
async fn settle_commits_terminal_work_state_and_result_together() {
    let session = TestSession::open().await;
    let child = session.thread_id();
    session
        .resources()
        .set_work_state(&child, WorkState::Working)
        .await
        .expect("the set work state fixture result is required for this assertion");
    let route = route(&session, child.clone());

    route
        .settle(&child, AgentStatus::Done, &result("task-1"))
        .await
        .expect("the settle fixture result is required for this assertion");

    let meta = session
        .resources()
        .load_session_meta(&child)
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(meta.agent_status, AgentStatus::Done);
    assert_eq!(meta.work_state, WorkState::Idle);
    let entries = session
        .queue()
        .snapshot()
        .await
        .expect("the snapshot fixture result is required for this assertion");
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].delivery_id,
        Some(crate::agent::async_tasks::delivery::terminal_delivery_id(
            "task-1", "terminal"
        ))
    );

    // 重放同一结果身份：存储已有同一条，不新增第二行、不改终态。
    route
        .settle(&child, AgentStatus::Done, &result("task-1"))
        .await
        .expect("the settle fixture result is required for this assertion");
    assert_eq!(
        session
            .queue()
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .len(),
        1
    );
}

/// [回归] 正常终态已写库后执行才 panic：panic 兜底以同一 task_id 再结算一次
/// 更换终态和正文必须明确报告冲突，原有终态仍是唯一事实。
#[tokio::test]
async fn settle_is_final_after_the_first_terminal() {
    let session = TestSession::open().await;
    let child = session.thread_id();
    let route = route(&session, child.clone());

    route
        .settle(&child, AgentStatus::Done, &result("task-panic"))
        .await
        .expect("the settle fixture result is required for this assertion");

    let mut panicked = result("task-panic");
    panicked.success = false;
    panicked.output = "Background sub-agent execution panicked: boom".into();
    let conflict = route
        .settle(&child, AgentStatus::Error, &panicked)
        .await
        .expect_err("changed terminal body must conflict");
    assert!(conflict.contains("conflict"));
    route
        .settle(&child, AgentStatus::Done, &result("task-panic"))
        .await
        .expect("the original delivery must remain replayable");

    let meta = session
        .resources()
        .load_session_meta(&child)
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(
        meta.agent_status,
        AgentStatus::Done,
        "已写下的终态不得被 panic 改写"
    );
    assert_eq!(
        session
            .queue()
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .len(),
        1,
        "不得新增结果行"
    );
}

/// [回归] 结果无处投递时整次结算失败：终态与续跑意图都不得先写。
///
/// 旧实现先写状态、再由下游投递，父 thread 不存在时会留下「child 已结束、结果没投递」。
#[tokio::test]
async fn settle_leaves_terminal_untouched_when_the_target_is_missing() {
    let session = TestSession::open().await;
    let child = session.thread_id();
    session
        .resources()
        .set_work_state(&child, WorkState::Working)
        .await
        .expect("the set work state fixture result is required for this assertion");
    let missing: peri_acp_types::thread::ThreadId =
        "00000000-0000-7000-8000-000000000000".to_owned();
    let route = route(&session, missing);

    let error = route
        .settle(&child, AgentStatus::Done, &result("task-2"))
        .await
        .expect_err("目标 thread 不存在必须如实失败");
    assert!(!error.is_empty());

    let meta = session
        .resources()
        .load_session_meta(&child)
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(
        meta.agent_status,
        AgentStatus::Active,
        "终态不得越过失败的提交"
    );
    assert_eq!(
        meta.work_state,
        WorkState::Working,
        "续跑意图保持最后提交的值"
    );
    assert!(
        session
            .queue()
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .is_empty(),
        "MQ 不得留下半条结果"
    );
}
