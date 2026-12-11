//! `runtime/tasks.rs` 的行为测试：发布幂等、状态机、单次终态提交（CAS）、
//! 取消句柄与任务事件（design §5.1 / §5.3）。

use crate::protocol::AgentRunParams;
use crate::protocol::AgentRunResult;
use crate::protocol::Usage;
use crate::runtime::close_gate::CloseGate;
use crate::runtime::tasks::ClaimOutcome;
use crate::runtime::tasks::PublishOutcome;
use crate::runtime::tasks::SettleAdmission;
use crate::runtime::tasks::SettleOutcome;
use crate::runtime::tasks::WorkflowTaskEventKind;
use crate::runtime::tasks::WorkflowTaskState;
use crate::runtime::tasks::WorkflowTaskTable;
use crate::runtime::tasks::MAX_TASK_RECORDS;
use crate::runtime::tasks::TASK_RETENTION_MS;
use crate::runtime::WorkflowResourceUpdate;

use std::sync::Arc;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

fn make_params(run_id: &str, agent_id: u64) -> AgentRunParams {
    AgentRunParams {
        run_id: run_id.to_string(),
        agent_id,
        prompt: "do work".into(),
        schema: None,
        model: None,
        max_tokens: None,
        agent_type: None,
        isolation: None,
        allowed_tools: None,
        label: None,
        phase: None,
    }
}

fn ok_result() -> AgentRunResult {
    AgentRunResult::Ok {
        output: "done".into(),
        usage: Usage { output_tokens: 3 },
        model: None,
        tool_count: None,
        token_count: None,
        phase: None,
        duration_ms: None,
    }
}

fn make_table() -> (
    WorkflowTaskTable,
    broadcast::Receiver<WorkflowResourceUpdate>,
) {
    let (tx, rx) = broadcast::channel(32);
    (WorkflowTaskTable::new(tx, Arc::new(CloseGate::new())), rx)
}

#[test]
fn publish_is_idempotent_and_keeps_first_params() {
    let (table, _rx) = make_table();
    match table.publish("t-1".into(), make_params("run-1", 1)) {
        PublishOutcome::Published(record) => {
            assert_eq!(record.state, WorkflowTaskState::Published);
            assert!(record.published_at_ms > 0, "发布时刻为 wall clock 毫秒");
        }
        other => panic!("首个发布必须提交：{other:?}"),
    }

    let mut changed = make_params("run-1", 1);
    changed.prompt = "changed".into();
    match table.publish("t-1".into(), changed) {
        PublishOutcome::AlreadyKnown(record) => {
            assert_eq!(
                record
                    .params
                    .agent_params()
                    .expect("agent 任务必须携带 agent 载荷")
                    .prompt,
                "do work",
                "重复发布不得覆盖首个参数"
            );
        }
        other => panic!("重复发布必须幂等：{other:?}"),
    }
    assert_eq!(table.snapshot().len(), 1, "重复发布不产生第二条记录");
}

#[test]
fn same_task_id_in_different_runs_is_distinct() {
    let (table, _rx) = make_table();
    assert!(matches!(
        table.publish("t-1".into(), make_params("run-1", 1)),
        PublishOutcome::Published(_)
    ));
    assert!(
        matches!(
            table.publish("t-1".into(), make_params("run-2", 1)),
            PublishOutcome::Published(_)
        ),
        "taskId 作用域是单次 run：跨 run 同名是不同任务"
    );
    assert_eq!(table.snapshot().len(), 2);
}

#[test]
fn lifecycle_transitions_and_single_terminal_settle() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 7));

    let token = CancellationToken::new();
    let executing = match table.mark_executing("run-1", "t-1", token) {
        ClaimOutcome::Claimed(record) => record,
        other => panic!("已发布任务首次 claim 必须成功：{other:?}"),
    };
    assert_eq!(executing.state, WorkflowTaskState::Executing);

    match table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(ok_result()),
        None,
    ) {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed);
            assert!(record.result.is_some());
        }
        other => panic!("首次终态提交必须成功：{other:?}"),
    }

    match table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Failed,
        None,
        Some("late".into()),
    ) {
        SettleOutcome::AlreadyTerminal(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed, "首次终态保留");
            assert!(record.result.is_some(), "重复提交不得覆盖首次结果");
        }
        other => panic!("重复终态提交必须幂等：{other:?}"),
    }
}

#[test]
fn settle_rejects_non_terminal_state_without_mutating_record() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let token = CancellationToken::new();
    assert!(matches!(
        table.mark_executing("run-1", "t-1", token.clone()),
        ClaimOutcome::Claimed(_)
    ));

    match table.settle(
        "run-1",
        "t-1",
        SettleAdmission::AnyActive,
        WorkflowTaskState::Executing,
        None,
        None,
    ) {
        SettleOutcome::InvalidState(record) => {
            assert_eq!(
                record.state,
                WorkflowTaskState::Executing,
                "非终态 state 不得写入记录"
            );
        }
        other => panic!("非终态 state 必须被显式拒绝：{other:?}"),
    }
    assert_eq!(
        table
            .get("run-1", "t-1")
            .expect("the fixture must contain t-1")
            .state,
        WorkflowTaskState::Executing,
        "拒绝提交后记录保持原状"
    );
    assert!(!token.is_cancelled(), "拒绝提交不触发取消句柄");
}

#[test]
fn settle_executing_only_rejects_unclaimed_task() {
    // 回填授权面：published（消费者尚未 claim）不得被直接结算为终态。
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));

    match table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(ok_result()),
        None,
    ) {
        SettleOutcome::NotAdmitted(record) => {
            assert_eq!(record.state, WorkflowTaskState::Published);
        }
        other => panic!("未 claim 的任务不得被回填结算：{other:?}"),
    }
    assert_eq!(
        table
            .get("run-1", "t-1")
            .expect("the fixture must contain t-1")
            .state,
        WorkflowTaskState::Published,
        "拒绝提交后记录保持原状"
    );
}

#[test]
fn mark_executing_is_exclusive_claim() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let first = CancellationToken::new();
    let second = CancellationToken::new();
    assert!(matches!(
        table.mark_executing("run-1", "t-1", first.clone()),
        ClaimOutcome::Claimed(_)
    ));

    match table.mark_executing("run-1", "t-1", second.clone()) {
        ClaimOutcome::AlreadyExecuting(record) => {
            assert_eq!(record.state, WorkflowTaskState::Executing);
        }
        other => panic!("第二次 claim 必须被识别为已被 claim：{other:?}"),
    }

    // 第二个 claim 的句柄不得生效：取消只触发唯一 claim 的句柄。
    assert!(matches!(
        table.cancel("run-1", "t-1", Some("killed".into())),
        SettleOutcome::Settled(_)
    ));
    assert!(first.is_cancelled(), "唯一 claim 的句柄必须被触发");
    assert!(!second.is_cancelled(), "落败 claim 的句柄不得被触发");
}

#[test]
fn settle_unknown_task_is_not_found() {
    let (table, _rx) = make_table();
    assert!(matches!(
        table.settle(
            "run-1",
            "nope",
            SettleAdmission::AnyActive,
            WorkflowTaskState::Cancelled,
            None,
            None
        ),
        SettleOutcome::NotFound
    ));
}

#[test]
fn cancel_triggers_registered_token_exactly_once() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let token = CancellationToken::new();
    table.mark_executing("run-1", "t-1", token.clone());
    assert!(!token.is_cancelled());

    match table.cancel("run-1", "t-1", Some("killed".into())) {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Cancelled);
            assert_eq!(record.reason.as_deref(), Some("killed"));
        }
        other => panic!("取消必须提交终态：{other:?}"),
    }
    assert!(token.is_cancelled(), "cancel 必须触发已登记的取消句柄");

    // 第二次取消幂等：不覆盖终态、不重复触发（token 已被终态提交清空）。
    assert!(matches!(
        table.cancel("run-1", "t-1", None),
        SettleOutcome::AlreadyTerminal(_)
    ));
}

#[test]
fn settle_wins_over_later_cancel_first_terminal_state_kept() {
    // 「结果与 kill 同时到达」：以先进入终态者为准。
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let token = CancellationToken::new();
    table.mark_executing("run-1", "t-1", token.clone());

    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(ok_result()),
        None,
    );
    assert!(matches!(
        table.cancel("run-1", "t-1", Some("too late".into())),
        SettleOutcome::AlreadyTerminal(_)
    ));
    assert_eq!(
        table
            .get("run-1", "t-1")
            .expect("the fixture must contain t-1")
            .state,
        WorkflowTaskState::Completed,
        "迟到 kill 不得覆盖已完成"
    );
    assert!(!token.is_cancelled(), "终态已提交：不再触发取消句柄");
}

#[test]
fn cancel_run_only_touches_unsettled_tasks_of_that_run() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    let _ = table.publish("t-3".into(), make_params("run-2", 1));
    let token = CancellationToken::new();
    assert!(matches!(
        table.mark_executing("run-1", "t-1", token),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(ok_result()),
        None,
    );

    let cancelled = table.cancel_run("run-1", Some("run killed".into()));
    assert_eq!(cancelled, vec!["t-2".to_string()], "只取消未终态任务");
    assert_eq!(
        table
            .get("run-1", "t-1")
            .expect("the fixture must contain t-1")
            .state,
        WorkflowTaskState::Completed
    );
    assert_eq!(
        table
            .get("run-2", "t-3")
            .expect("the fixture must contain t-3")
            .state,
        WorkflowTaskState::Published,
        "其他 run 的任务不受影响"
    );
}

#[test]
fn mark_executing_after_terminal_keeps_terminal_state() {
    // kill 先于消费：任务已 cancelled，mark_executing 不得把它改回 executing。
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    table.cancel("run-1", "t-1", Some("kill first".into()));

    let claim = table.mark_executing("run-1", "t-1", CancellationToken::new());
    match claim {
        ClaimOutcome::AlreadyTerminal(record) => {
            assert_eq!(
                record.state,
                WorkflowTaskState::Cancelled,
                "终态不被 mark_executing 覆盖"
            );
        }
        other => panic!("终态任务的 claim 必须被识别：{other:?}"),
    }
}

#[test]
fn active_excludes_terminal_tasks() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    assert!(matches!(
        table.mark_executing("run-1", "t-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    assert!(matches!(
        table.mark_executing("run-1", "t-2", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Failed,
        None,
        None,
    );

    let active: Vec<_> = table.active().into_iter().map(|r| r.task_id).collect();
    assert_eq!(active, vec!["t-2".to_string()]);
}

#[test]
fn events_carry_sequence_kind_and_stable_event_id() {
    let (table, mut rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 5));
    let token = CancellationToken::new();
    assert!(matches!(
        table.mark_executing("run-1", "t-1", token),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(ok_result()),
        None,
    );

    let page = table.events().page(None, 10);
    let kinds: Vec<_> = page.entries.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        vec![
            WorkflowTaskEventKind::Published,
            WorkflowTaskEventKind::Executing,
            WorkflowTaskEventKind::Completed
        ]
    );
    let sequences: Vec<_> = page.entries.iter().map(|event| event.sequence).collect();
    assert_eq!(sequences, vec![1, 2, 3], "session 级任务流单调 sequence");
    assert_eq!(page.entries[0].event_id, "run-1:t-1:task.published");
    assert_eq!(
        page.entries[2].task.state,
        WorkflowTaskState::Completed,
        "终态事件携带结果快照"
    );
    assert_eq!(page.entries[0].agent_id, Some(5));

    // eventId 内的 kind 字面量与 serde 序列化一致（不用 Debug 输出）。
    for event in &page.entries {
        assert_eq!(
            event.event_id,
            format!(
                "{}:{}:task.{}",
                event.run_id,
                event.task_id,
                event.kind.as_str()
            )
        );
        assert_eq!(
            serde_json::to_value(event.kind)
                .expect("to_value must accept this test fixture representation"),
            serde_json::Value::String(event.kind.as_str().to_string()),
            "eventId 与 wire 序列化共用同一份 kind 字面量"
        );
    }

    // 订阅唤醒：任务表变化发 Tasks 与 RunTasks（正文经 read 补读）。
    let mut updates = Vec::new();
    while let Ok(update) = rx.try_recv() {
        updates.push(update);
    }
    assert!(updates.contains(&WorkflowResourceUpdate::Tasks));
    assert!(updates.contains(&WorkflowResourceUpdate::RunTasks {
        run_id: "run-1".into()
    }));
}

#[test]
fn for_agent_filters_within_run() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    let _ = table.publish("t-3".into(), make_params("run-2", 1));

    let records = table.for_agent("run-1", 2);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].task_id, "t-2");
    assert_eq!(table.for_run("run-1").len(), 2);
    assert!(table.for_agent("run-1", 9).is_empty());
}

#[test]
fn count_for_run_separates_active_states_and_runs() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    let _ = table.publish("t-3".into(), make_params("run-1", 3));
    let _ = table.publish("t-4".into(), make_params("run-2", 1));
    assert!(matches!(
        table.mark_executing("run-1", "t-2", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    assert!(matches!(
        table.settle(
            "run-1",
            "t-3",
            SettleAdmission::AnyActive,
            WorkflowTaskState::Completed,
            Some(ok_result()),
            None
        ),
        SettleOutcome::Settled(_)
    ));

    assert_eq!(
        table.active_count_for_run("run-1"),
        2,
        "未终态计数含 published 与 executing"
    );
    assert_eq!(
        table.executing_count_for_run("run-1"),
        1,
        "执行中计数只含 executing"
    );
    assert_eq!(table.active_count_for_run("run-2"), 1, "计数按 run 隔离");
    assert_eq!(table.executing_count_for_run("run-2"), 0);
    assert_eq!(table.active_count_for_run("missing"), 0, "未知 run 计 0");
    assert_eq!(table.executing_count_for_run("missing"), 0);
}

#[test]
fn counts_survive_retention_eviction_of_terminal_tasks() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::AnyActive,
        WorkflowTaskState::Cancelled,
        None,
        Some("killed".into()),
    );
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    assert!(matches!(
        table.mark_executing("run-1", "t-2", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    assert_eq!(table.active_count_for_run("run-1"), 1);
    assert_eq!(table.executing_count_for_run("run-1"), 1);

    // 保留窗口之后：终态任务被淘汰，活跃任务永不淘汰（计数口径不变）。
    table.trim_at(crate::runtime::tasks::now_ms() + TASK_RETENTION_MS);
    assert_eq!(
        table.active_count_for_run("run-1"),
        1,
        "终态任务淘汰不改变未终态计数"
    );
    assert_eq!(
        table.executing_count_for_run("run-1"),
        1,
        "活跃任务不被淘汰，执行中计数保留"
    );

    // 最后一个任务结算并过期后计数归零（order 与 tasks 同步淘汰）。
    assert!(matches!(
        table.settle(
            "run-1",
            "t-2",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(ok_result()),
            None
        ),
        SettleOutcome::Settled(_)
    ));
    table.trim_at(crate::runtime::tasks::now_ms() + TASK_RETENTION_MS * 2);
    assert_eq!(table.active_count_for_run("run-1"), 0);
    assert_eq!(table.executing_count_for_run("run-1"), 0);
}

#[test]
fn terminal_state_helpers() {
    assert!(!WorkflowTaskState::Published.is_terminal());
    assert!(!WorkflowTaskState::Executing.is_terminal());
    assert!(WorkflowTaskState::Completed.is_terminal());
    assert!(WorkflowTaskState::Failed.is_terminal());
    assert!(WorkflowTaskState::Cancelled.is_terminal());
}

#[test]
fn cancel_run_fences_tasks_published_after_the_sweep() {
    // kill 是栅栏不是快照：sweep 之后（Node 迟到 / 并发）发布的任务直接落 cancelled。
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let cancelled = table.cancel_run("run-1", Some("run killed".into()));
    assert_eq!(cancelled, vec!["t-1".to_string()]);

    match table.publish("t-late".into(), make_params("run-1", 2)) {
        PublishOutcome::Published(record) => {
            assert_eq!(
                record.state,
                WorkflowTaskState::Cancelled,
                "kill 栅栏命中：迟到发布不进入可执行状态"
            );
            assert_eq!(record.reason.as_deref(), Some("run killed"));
        }
        other => panic!("迟到发布仍需提交（事实源完整）：{other:?}"),
    }
    assert!(
        table.active().is_empty(),
        "栅栏命中后不存在可被消费者 claim 的任务"
    );

    let kinds: Vec<_> = table
        .events()
        .page(None, 10)
        .entries
        .iter()
        .map(|event| event.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            WorkflowTaskEventKind::Published,
            WorkflowTaskEventKind::Cancelled,
            WorkflowTaskEventKind::Published,
            WorkflowTaskEventKind::Cancelled,
        ],
        "迟到发布的事件顺序仍是 published → cancelled"
    );

    // 其他 run 不受 run 级栅栏影响。
    match table.publish("t-other".into(), make_params("run-2", 1)) {
        PublishOutcome::Published(record) => {
            assert_eq!(record.state, WorkflowTaskState::Published);
        }
        other => panic!("其他 run 不应被栅栏命中：{other:?}"),
    }
}

#[test]
fn cancel_agent_fences_tasks_of_that_agent_only() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 7));
    let _ = table.publish("t-2".into(), make_params("run-1", 8));
    let cancelled = table.cancel_agent("run-1", 7, Some("agent 7 killed".into()));
    assert_eq!(cancelled, vec!["t-1".to_string()]);

    match table.publish("t-late".into(), make_params("run-1", 7)) {
        PublishOutcome::Published(record) => {
            assert_eq!(record.state, WorkflowTaskState::Cancelled);
        }
        other => panic!("同 agent 的迟到发布必须被栅栏命中：{other:?}"),
    }
    match table.publish("t-3".into(), make_params("run-1", 8)) {
        PublishOutcome::Published(record) => {
            assert_eq!(
                record.state,
                WorkflowTaskState::Published,
                "其他 agent 不受影响"
            );
        }
        other => panic!("其他 agent 不应被栅栏命中：{other:?}"),
    }
}

#[test]
fn terminal_tasks_are_evicted_after_retention_window() {
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    let _ = table.settle(
        "run-1",
        "t-1",
        SettleAdmission::AnyActive,
        WorkflowTaskState::Cancelled,
        None,
        Some("killed".into()),
    );
    let _ = table.publish("t-2".into(), make_params("run-1", 2));

    // 保留窗口内：终态任务仍在快照表（资源可读）。
    let now = crate::runtime::tasks::now_ms();
    table.trim_at(now);
    assert_eq!(table.snapshot().len(), 2);

    // 窗口之后：终态任务被淘汰，活跃任务保留。
    table.trim_at(now + TASK_RETENTION_MS);
    let remaining: Vec<_> = table.snapshot().into_iter().map(|r| r.task_id).collect();
    assert_eq!(remaining, vec!["t-2".to_string()], "只淘汰终态任务");
    assert!(table.get("run-1", "t-1").is_none(), "过期终态任务不可再读");
}

/// 测试 seam：以指定时刻执行保留窗口淘汰（生产路径用 `now_ms()`）。
impl WorkflowTaskTable {
    fn trim_at(&self, now: i64) {
        let mut inner = self.inner.lock();
        Self::trim_locked(&mut inner, now);
    }
}

#[test]
fn snapshot_table_has_a_hard_upper_bound() {
    let (table, _rx) = make_table();
    for index in 0..(MAX_TASK_RECORDS + 8) {
        let task_id = format!("t-{index}");
        let _ = table.publish(task_id.clone(), make_params("run-1", index as u64));
        let _ = table.settle(
            "run-1",
            &task_id,
            SettleAdmission::AnyActive,
            WorkflowTaskState::Completed,
            None,
            None,
        );
    }
    let snapshot = table.snapshot();
    assert!(
        snapshot.len() <= MAX_TASK_RECORDS,
        "快照表必须有硬上界：{} > {MAX_TASK_RECORDS}",
        snapshot.len()
    );
    assert_eq!(
        snapshot.last().map(|record| record.task_id.clone()),
        Some(format!("t-{}", MAX_TASK_RECORDS + 7)),
        "淘汰从最旧的终态任务开始，最新任务保留"
    );
    assert!(
        table.get("run-1", "t-0").is_none(),
        "最旧的终态任务已被淘汰"
    );
}

#[test]
fn conflicting_late_settle_keeps_first_result() {
    // 冲突回填：保留首次结果并返回既有终态（告警经 tracing，不在断言面）。
    let (table, _rx) = make_table();
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    assert!(matches!(
        table.mark_executing("run-1", "t-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    assert!(matches!(
        table.settle(
            "run-1",
            "t-1",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(ok_result()),
            None
        ),
        SettleOutcome::Settled(_)
    ));
    match table.settle(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Failed,
        Some(AgentRunResult::Dead {
            scope_close_incomplete: false,
            reason: Some("conflict".into()),
            detail: None,
            duration_ms: None,
            token_count: None,
        }),
        Some("conflict".into()),
    ) {
        SettleOutcome::AlreadyTerminal(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed, "首次终态保留");
            assert!(
                matches!(record.result, Some(AgentRunResult::Ok { .. })),
                "首次结果保留"
            );
        }
        other => panic!("冲突回填必须幂等返回既有终态：{other:?}"),
    }
}

/// 同一任务两次终态回填（投递重试）：结果必须再投，工具调用只计一次。
///
/// sink 侧接线与 `WorkflowRuntime::new` 一致：按 taskId 观察结果中的 `tool_count`，
/// 限额判定归 `RunLimitState`。
#[test]
fn duplicate_settle_redelivers_result_and_counts_tool_calls_once() {
    let (table, _rx) = make_table();
    let limit = Arc::new(crate::runner::RunLimitState::new(Some(5), None));
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_deliveries = Arc::clone(&delivered);
    let sink_limit = Arc::clone(&limit);
    table.set_terminal_sink(Arc::new(move |record| {
        if let Some(count) = record
            .result
            .as_ref()
            .and_then(|result| result.tool_count())
        {
            sink_limit.observe_tool_calls(
                &record.run_id,
                &record.task_id,
                record.agent_id.unwrap_or_default(),
                count,
            );
        }
        sink_deliveries
            .lock()
            .expect("sink deliveries lock mutex must remain unpoisoned throughout the test")
            .push(record.clone());
    }));

    let result = AgentRunResult::Ok {
        output: "done".into(),
        usage: Usage { output_tokens: 3 },
        model: None,
        tool_count: Some(3),
        token_count: None,
        phase: None,
        duration_ms: None,
    };
    let _ = table.publish("t-1".into(), make_params("run-1", 1));
    assert!(matches!(
        table.mark_executing("run-1", "t-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    for _ in 0..2 {
        let _ = table.settle(
            "run-1",
            "t-1",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(result.clone()),
            None,
        );
    }

    let delivered = delivered
        .lock()
        .expect("delivered lock mutex must remain unpoisoned throughout the test");
    assert_eq!(delivered.len(), 2, "重复回填必须再次投递终态结果");
    assert_eq!(delivered[0].task_id, delivered[1].task_id);
    assert_eq!(delivered[0].result, delivered[1].result, "重投同一份结果");
    drop(delivered);
    assert_eq!(
        limit.breach(),
        None,
        "同一任务只计首次：3+3 若重复累计会误报 maxToolCalls(5)"
    );

    // 另一任务继续累计并超限，证明首次的 3 确实计入、去重只按 task 生效。
    let _ = table.publish("t-2".into(), make_params("run-1", 2));
    assert!(matches!(
        table.mark_executing("run-1", "t-2", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.settle(
        "run-1",
        "t-2",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(result),
        None,
    );
    assert_eq!(
        limit.breach().as_deref(),
        Some("workflow exceeded maxToolCalls (5)"),
        "另一任务的 3 次调用应正常累计到 6"
    );
}

fn scope_close_failure() -> AgentRunResult {
    AgentRunResult::Dead {
        scope_close_incomplete: false,
        reason: Some("event-forwarder-failed".into()),
        detail: Some("Original failure with outstanding writers".into()),
        duration_ms: None,
        token_count: None,
    }
    .after_scope_close(false)
}

#[test]
fn committed_scope_failure_fences_only_its_run_and_cancels_peers() {
    let (table, _rx) = make_table();
    for (task, agent) in [("failed", 1), ("queued", 2), ("running", 3)] {
        let _ = table.publish(task.into(), make_params("run-1", agent));
    }
    let failed_token = CancellationToken::new();
    let peer_token = CancellationToken::new();
    assert!(matches!(
        table.mark_executing("run-1", "failed", failed_token),
        ClaimOutcome::Claimed(_)
    ));
    assert!(matches!(
        table.mark_executing("run-1", "running", peer_token.clone()),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.publish("other".into(), make_params("run-2", 1));

    let failure = scope_close_failure();
    match table.settle(
        "run-1",
        "failed",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Failed,
        Some(failure.clone()),
        None,
    ) {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Failed);
            assert_eq!(record.result, Some(failure));
        }
        other => panic!("scope failure must commit: {other:?}"),
    }
    assert!(peer_token.is_cancelled(), "active same-run peer must stop");
    for task in ["queued", "running"] {
        assert_eq!(
            table.get("run-1", task).unwrap().state,
            WorkflowTaskState::Cancelled
        );
        assert!(matches!(
            table.mark_executing("run-1", task, CancellationToken::new()),
            ClaimOutcome::AlreadyTerminal(_)
        ));
        assert!(table
            .claim_for_consumer("run-1", task, "peer-claim", None)
            .is_none());
    }

    match table.publish("retry".into(), make_params("run-1", 4)) {
        PublishOutcome::Published(record) => assert_eq!(record.state, WorkflowTaskState::Cancelled),
        other => panic!("retry should have a terminal receipt: {other:?}"),
    }
    assert!(matches!(
        table.mark_executing("run-1", "retry", CancellationToken::new()),
        ClaimOutcome::AlreadyTerminal(_)
    ));
    assert!(table
        .claim_for_consumer("run-1", "retry", "retry-claim", None)
        .is_none());
    assert!(table
        .claim_for_consumer("run-2", "other", "other-claim", None)
        .is_some());
    let _ = table.publish("other-late".into(), make_params("run-2", 2));
    assert!(matches!(
        table.mark_executing("run-2", "other-late", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
}

#[test]
fn conflicting_late_scope_failure_does_not_fence_a_successful_run() {
    let (table, _rx) = make_table();
    let _ = table.publish("completed".into(), make_params("run-1", 1));
    assert!(matches!(
        table.mark_executing("run-1", "completed", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let success = ok_result();
    assert!(matches!(
        table.settle(
            "run-1",
            "completed",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(success.clone()),
            None
        ),
        SettleOutcome::Settled(_)
    ));
    for _ in 0..2 {
        match table.settle(
            "run-1",
            "completed",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Failed,
            Some(scope_close_failure()),
            None,
        ) {
            SettleOutcome::AlreadyTerminal(record) => {
                assert_eq!(record.state, WorkflowTaskState::Completed);
                assert_eq!(record.result, Some(success.clone()));
            }
            other => panic!("first terminal result must win: {other:?}"),
        }
    }
    let _ = table.publish("next".into(), make_params("run-1", 2));
    assert!(table
        .claim_for_consumer("run-1", "next", "next-claim", None)
        .is_some());
}

#[test]
fn nonadmitted_scope_failure_does_not_fence_pending_work() {
    let (table, _rx) = make_table();
    let _ = table.publish("unclaimed".into(), make_params("run-1", 1));
    assert!(matches!(
        table.settle(
            "run-1",
            "unclaimed",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Failed,
            Some(scope_close_failure()),
            None
        ),
        SettleOutcome::NotAdmitted(_)
    ));
    assert_eq!(
        table.get("run-1", "unclaimed").unwrap().state,
        WorkflowTaskState::Published
    );
    assert!(matches!(
        table.mark_executing("run-1", "unclaimed", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let _ = table.publish("next".into(), make_params("run-1", 2));
    assert!(table
        .claim_for_consumer("run-1", "next", "next-claim", None)
        .is_some());
}

// ─── tool 任务（issue #407）：同表、kind 投影、容量与 kill 栅栏 ───────────────

fn publish_tool_task(table: &WorkflowTaskTable, task_id: &str, run_id: &str, tool: &str) {
    let outcome = table.publish_tool(
        task_id.to_string(),
        run_id,
        tool.to_string(),
        serde_json::Map::new(),
        0,
        0,
    );
    assert!(
        matches!(outcome, PublishOutcome::Published(_)),
        "tool 任务首个发布必须提交：{outcome:?}"
    );
}

#[test]
fn slow_tool_journal_commit_does_not_block_other_runs() {
    use crate::protocol::WorkflowToolOutcome;
    use std::sync::mpsc;
    use std::time::Duration;

    let (table, _rx) = make_table();
    let table = Arc::new(table);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    table.set_tool_commit(Arc::new(move |record| {
        if record.task_id == "slow" {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
        Ok(())
    }));

    publish_tool_task(&table, "slow", "run-slow", "Read");
    assert!(matches!(
        table.mark_executing("run-slow", "slow", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));

    let settle_table = Arc::clone(&table);
    let settle = std::thread::spawn(move || {
        settle_table.settle_tool(
            "run-slow",
            "slow",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(WorkflowToolOutcome::Ok {
                structured_content: None,
                content: "done".into(),
            }),
            None,
        )
    });
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow journal commit must start");

    // journal 提交被卡住时，另一 run 的领取与取消必须能立即完成（不能等表锁）。
    let (done_tx, done_rx) = mpsc::channel();
    let probe_table = Arc::clone(&table);
    std::thread::spawn(move || {
        publish_tool_task(&probe_table, "fast", "run-fast", "Read");
        let claimed = matches!(
            probe_table.mark_executing("run-fast", "fast", CancellationToken::new()),
            ClaimOutcome::Claimed(_)
        );
        let cancelled = probe_table.cancel_run("run-fast", Some("killed".into()));
        done_tx.send((claimed, cancelled)).unwrap();
    });
    let (claimed, cancelled) = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("cancel/claim of another run must not wait for the slow journal");
    assert!(claimed, "other run must be claimable during a slow commit");
    assert_eq!(cancelled, vec!["fast".to_string()]);

    release_tx.send(()).unwrap();
    match settle.join().expect("settle thread must finish") {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed);
        }
        other => panic!("slow commit must publish its terminal once: {other:?}"),
    }

    let completed = table
        .events()
        .page(None, 32)
        .entries
        .into_iter()
        .filter(|event| event.task_id == "slow" && event.kind == WorkflowTaskEventKind::Completed)
        .count();
    assert_eq!(
        completed, 1,
        "slow task must publish exactly one Completed event"
    );
}

/// A backfill retry that overlaps the journal reservation must still trigger a
/// terminal delivery after the commit publishes the record.
#[test]
fn an_overlapping_settle_retry_redelivers_the_reserved_terminal() {
    use crate::protocol::WorkflowToolOutcome;
    use std::sync::mpsc;
    use std::time::Duration;

    let (table, _rx) = make_table();
    let table = Arc::new(table);
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_delivered = Arc::clone(&delivered);
    table.set_terminal_sink(Arc::new(move |record| {
        sink_delivered
            .lock()
            .expect("deliveries lock must remain unpoisoned")
            .push(record.clone());
    }));

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    table.set_tool_commit(Arc::new(move |_record| {
        started_tx.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Ok(())
    }));

    publish_tool_task(&table, "tool-1", "run-1", "Read");
    assert!(matches!(
        table.mark_executing("run-1", "tool-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let outcome = WorkflowToolOutcome::Ok {
        structured_content: None,
        content: "done".into(),
    };

    let first_table = Arc::clone(&table);
    let first_outcome = outcome.clone();
    let first = std::thread::spawn(move || {
        first_table.settle_tool(
            "run-1",
            "tool-1",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(first_outcome),
            None,
        )
    });
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the reservation must start committing");

    // The retry arrives while the first commit holds the reservation.
    assert!(matches!(
        table.settle_tool(
            "run-1",
            "tool-1",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(outcome),
            None,
        ),
        SettleOutcome::AlreadyTerminal(_)
    ));
    assert!(
        delivered.lock().unwrap().is_empty(),
        "nothing is delivered before the reservation commits"
    );

    release_tx.send(()).unwrap();
    assert!(matches!(
        first.join().expect("settle thread must finish"),
        SettleOutcome::Settled(record) if record.state == WorkflowTaskState::Completed
    ));
    let delivered = delivered.lock().unwrap();
    assert_eq!(
        delivered.len(),
        2,
        "the commit delivers once and the absorbed retry asks for one redelivery"
    );
    assert!(delivered
        .iter()
        .all(|record| record.state == WorkflowTaskState::Completed));
}

/// The run fence is set under the same lock that publishes a journal failure;
/// a consumer claim in the following window must not start a sibling.
#[test]
fn a_run_fence_blocks_consumer_claims_of_published_siblings() {
    let (table, _rx) = make_table();
    publish_tool_task(&table, "sibling", "run-1", "Read");
    table.fence_run_for_test("run-1");

    assert!(
        table
            .claim_for_consumer("run-1", "sibling", "claim-1", None)
            .is_none(),
        "a published sibling is not claimable once the run is fenced"
    );

    publish_tool_task(&table, "other", "run-2", "Read");
    assert!(
        table
            .claim_for_consumer("run-2", "other", "claim-2", None)
            .is_some(),
        "an unrelated run remains claimable"
    );
}

/// A late journal failure after retirement must publish the task terminal but
/// leave no run-scoped fences behind for the progress store to miss.
#[test]
fn a_late_journal_failure_does_not_recreate_fences_after_retirement() {
    use crate::protocol::WorkflowToolOutcome;
    use std::sync::mpsc;
    use std::time::Duration;

    let (table, _rx) = make_table();
    let table = Arc::new(table);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    table.set_tool_commit(Arc::new(move |_record| {
        started_tx.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Err("journal unavailable".into())
    }));

    publish_tool_task(&table, "tool-1", "run-1", "Read");
    assert!(matches!(
        table.mark_executing("run-1", "tool-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    let settle_table = Arc::clone(&table);
    let settle = std::thread::spawn(move || {
        settle_table.settle_tool(
            "run-1",
            "tool-1",
            SettleAdmission::ExecutingOnly,
            WorkflowTaskState::Completed,
            Some(WorkflowToolOutcome::Ok {
                structured_content: None,
                content: "done".into(),
            }),
            None,
        )
    });
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the journal commit must start");

    table.forget_run_fences("run-1");
    release_tx.send(()).unwrap();
    match settle.join().expect("settle thread must finish") {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Failed);
        }
        other => panic!("a failed journal must publish a failed terminal: {other:?}"),
    }
    assert!(
        !table.run_unknown_side_effects("run-1"),
        "a retired run must not regain unknown-side-effect bookkeeping"
    );

    // No run fence was recreated: a late publish stays claimable.
    publish_tool_task(&table, "late", "run-1", "Read");
    assert!(matches!(
        table.claim_for_consumer("run-1", "late", "claim-late", None),
        Some(record) if record.state == WorkflowTaskState::Executing
    ));
}

/// A second kill must join the first kill's pending cancellation commit before
/// reporting the run's unknown-side-effect flag.
#[test]
fn a_second_kill_waits_for_the_pending_cancellation_commit() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (table, _rx) = make_table();
    let table = Arc::new(table);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    table.set_tool_commit(Arc::new(move |_record| {
        started_tx.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Err("journal unavailable".into())
    }));

    // Unclaimed tool task: cancellation itself is not an unknown side effect,
    // but a failed journal commit turns it into one.
    publish_tool_task(&table, "tool-1", "run-1", "Read");

    let first_table = Arc::clone(&table);
    let first = std::thread::spawn(move || first_table.cancel_run("run-1", Some("kill".into())));
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the first kill must reserve the cancellation");

    let second_table = Arc::clone(&table);
    let (done_tx, done_rx) = mpsc::channel();
    let second = std::thread::spawn(move || {
        let cancelled = second_table.cancel_run("run-1", Some("kill".into()));
        done_tx.send(cancelled).unwrap();
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "the second kill must wait for the pending terminal commit"
    );

    release_tx.send(()).unwrap();
    let second_cancelled = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the second kill finishes after the commit");
    assert_eq!(
        second_cancelled,
        vec!["tool-1".to_string()],
        "the pending cancellation is part of the second kill's settlement"
    );
    assert!(first
        .join()
        .expect("first kill thread")
        .contains(&"tool-1".to_string()));
    second.join().expect("second kill thread");
    assert!(
        table.run_unknown_side_effects("run-1"),
        "the failed cancellation commit is visible before the kill settles"
    );
}

#[test]
fn tool_tasks_share_the_table_without_consuming_agent_capacity() {
    let (table, _rx) = make_table();
    let _ = table.publish("a-1".into(), make_params("run-1", 1));
    publish_tool_task(&table, "t-1", "run-1", "Read");

    let tool = table
        .get("run-1", "t-1")
        .expect("tool 任务必须可在同一张表寻址");
    assert_eq!(tool.kind(), crate::runtime::WorkflowTaskKind::Tool);
    assert!(tool.agent_id.is_none(), "tool 任务没有 agent 槽位");
    assert_eq!(
        tool.params
            .tool_call()
            .map(|(name, arguments)| (name, arguments.len())),
        Some(("Read", 0))
    );

    // 发布顺序、活跃计数与容量口径：maxAgents / maxConcurrency 只计 agent 槽位。
    assert_eq!(table.active_count_for_run("run-1"), 1);
    assert!(matches!(
        table.mark_executing("run-1", "a-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));
    assert_eq!(table.executing_count_for_run("run-1"), 1);
    assert_eq!(table.executing_tool_count_for_run("run-1"), 0);

    // agent 容量已满（maxConcurrency = 1）：tool 仍可 claim（不受并发闸约束）。
    let claimed = table
        .claim_for_consumer("run-1", "t-1", "claim-tool", Some(1))
        .expect("tool 任务不得被 agent 并发上限拒绝");
    assert_eq!(claimed.kind(), crate::runtime::WorkflowTaskKind::Tool);
    assert_eq!(table.executing_tool_count_for_run("run-1"), 1);

    // 对照：第二个 agent 任务在容量已满时留在 published。
    let _ = table.publish("a-2".into(), make_params("run-1", 2));
    assert!(
        table
            .claim_for_consumer("run-1", "a-2", "claim-agent-2", Some(1))
            .is_none(),
        "maxConcurrency 仍必须约束 agent 槽位"
    );

    // 序列化投影：kind 在 payload tag 上，tool 任务不带 agentId。
    let value = serde_json::to_value(&tool).expect("任务记录可序列化");
    assert_eq!(value["params"]["kind"], "tool");
    assert_eq!(value["params"]["toolSeq"], 0);
    assert_eq!(value["params"]["agentSeq"], 0);
    assert!(value.get("agentId").is_none());
    assert_eq!(
        table
            .events()
            .page(None, 10)
            .entries
            .iter()
            .find(|event| event.task_id == "t-1")
            .and_then(|event| event.agent_id),
        None,
        "tool 任务事件不携带 agent 身份"
    );
}

#[test]
fn tool_task_terminal_outcome_is_single_and_idempotent() {
    let (table, _rx) = make_table();
    publish_tool_task(&table, "t-1", "run-1", "Read");
    assert!(matches!(
        table.mark_executing("run-1", "t-1", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));

    let first = crate::protocol::WorkflowToolOutcome::Ok {
        structured_content: Some(serde_json::json!({"answer": 42})),
        content: "42".into(),
    };
    match table.settle_tool(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Completed,
        Some(first.clone()),
        None,
    ) {
        SettleOutcome::Settled(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed);
            assert_eq!(record.tool_outcome, Some(first.clone()));
            assert!(record.result.is_none(), "tool 任务不写 agent 结果字段");
        }
        other => panic!("首次 tool 终态必须提交：{other:?}"),
    }

    // 不同结果的迟到回填：保留首次（幂等）；不会改写 agent 字段。
    match table.settle_tool(
        "run-1",
        "t-1",
        SettleAdmission::ExecutingOnly,
        WorkflowTaskState::Failed,
        Some(crate::protocol::WorkflowToolOutcome::error(
            crate::protocol::WorkflowToolErrorCode::OutcomeUnknown,
            "Read",
            "late",
        )),
        Some("late".into()),
    ) {
        SettleOutcome::AlreadyTerminal(record) => {
            assert_eq!(record.state, WorkflowTaskState::Completed);
            assert_eq!(record.tool_outcome, Some(first));
        }
        other => panic!("重复回填必须幂等：{other:?}"),
    }
    assert_eq!(
        table.get("run-1", "t-1").unwrap().state,
        WorkflowTaskState::Completed
    );
}

#[test]
fn agent_kill_does_not_cancel_tool_tasks_but_run_kill_does() {
    let (table, _rx) = make_table();
    let _ = table.publish("a-1".into(), make_params("run-1", 3));
    publish_tool_task(&table, "t-1", "run-1", "Read");

    let cancelled = table.cancel_agent("run-1", 3, Some("agent killed".into()));
    assert_eq!(cancelled, vec!["a-1".to_string()]);
    assert_eq!(
        table.get("run-1", "t-1").unwrap().state,
        WorkflowTaskState::Published,
        "agent 级 kill 不命中 tool 任务（它们不是该 agent 的槽位）"
    );

    let cancelled = table.cancel_run("run-1", Some("run killed".into()));
    assert_eq!(cancelled, vec!["t-1".to_string()]);
    assert_eq!(
        table.get("run-1", "t-1").unwrap().state,
        WorkflowTaskState::Cancelled
    );
    // 栅栏覆盖迟到发布：run kill 之后的 tool 发布直接终态。
    match table.publish_tool(
        "t-2".to_string(),
        "run-1",
        "Bash".to_string(),
        serde_json::Map::new(),
        1,
        0,
    ) {
        PublishOutcome::Published(record) => {
            assert_eq!(record.state, WorkflowTaskState::Cancelled);
        }
        other => panic!("kill 栅栏必须作用于 tool 发布：{other:?}"),
    }
}

#[test]
fn cancelling_an_executing_tool_task_marks_unknown_side_effects() {
    let (table, _rx) = make_table();
    publish_tool_task(&table, "t-queued", "run-1", "Read");
    publish_tool_task(&table, "t-live", "run-2", "Bash");
    assert!(matches!(
        table.mark_executing("run-2", "t-live", CancellationToken::new()),
        ClaimOutcome::Claimed(_)
    ));

    // 排队中的 tool（未 claim）被取消：没有已 dispatch 的调用，不产生未知副作用。
    let _ = table.cancel_run("run-1", Some("workflow run killed".into()));
    assert!(!table.run_unknown_side_effects("run-1"));

    // 执行中的 tool 被取消（kill / run 终止）：调用可能已 dispatch ⇒ 未知副作用。
    let _ = table.cancel_run("run-2", Some("workflow run killed".into()));
    assert!(
        table.run_unknown_side_effects("run-2"),
        "执行中的 tool 任务被取消必须标记未知副作用"
    );
    assert_eq!(
        table.get("run-2", "t-live").unwrap().state,
        WorkflowTaskState::Cancelled
    );

    // 退役清理：未知副作用标记随 run 回收（不跨 run 泄漏）。
    table.forget_run_fences("run-2");
    assert!(!table.run_unknown_side_effects("run-2"));
}
