//! continuation scheduler 的定向测试：eligibility（kind/armed 过滤）、
//! 原子 take、epoch 代际失效（用户新 prompt 清除未运行的续跑）、
//! cancel race 兜底 eligibility、取消续跑不 arm、dispatch 前 Defer 确认。

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use peri_acp_types::interaction::{
    ApprovalDecision, InteractionContext, InteractionResponse, TrustedInteractionOwner,
    UserInteractionBroker,
};
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
use peri_acp_types::tasks::BgTaskKind;
use tokio_util::sync::CancellationToken;

use super::SessionState;
use crate::session::executor::ContinuationRequest;

/// Host 程序化审批归属（与生产 `SCHEDULED_TRIGGER_NAMESPACE` 同形）。
fn scheduled_owner(seq: u64) -> TrustedInteractionOwner {
    TrustedInteractionOwner::host(super::super::SCHEDULED_TRIGGER_NAMESPACE, seq)
}

struct FixedBroker(InteractionResponse);

#[async_trait::async_trait]
impl UserInteractionBroker for FixedBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        _ctx: InteractionContext,
    ) -> InteractionResponse {
        self.0.clone()
    }
}

#[tokio::test]
async fn test_scheduled_trigger_permission_contract() {
    let bypass = SharedPermissionMode::new(PermissionMode::Bypass);
    assert!(
        super::super::prompt::approve_scheduled_trigger(
            bypass.as_ref(),
            None,
            scheduled_owner(1),
            "task-1",
            "status",
        )
        .await
    );

    let default = SharedPermissionMode::new(PermissionMode::Default);
    assert!(
        !super::super::prompt::approve_scheduled_trigger(
            default.as_ref(),
            None,
            scheduled_owner(2),
            "task-1",
            "status"
        )
        .await
    );

    let broker: Arc<dyn UserInteractionBroker> =
        Arc::new(FixedBroker(InteractionResponse::Decisions(vec![
            ApprovalDecision::Approve { source: None },
        ])));
    assert!(
        super::super::prompt::approve_scheduled_trigger(
            default.as_ref(),
            Some(&broker),
            scheduled_owner(3),
            "task-1",
            "status"
        )
        .await
    );
}

/// 构造最小 SessionState（仅续跑相关字段有值）。
fn make_session_state(armed: bool, epoch: u64) -> SessionState {
    SessionState {
        session_id: "session-1".to_string(),
        thread_id: "thread-1".to_string(),
        cwd: "/tmp".to_string(),
        environment: None,
        closing: false,
        close_in_flight: 0,
        context_ownership: crate::host::ContextOwnership::Resident,
        history_payloads: vec![],
        structure_version: 0,
        session_generation: crate::host::next_session_generation(),
        history_window: Default::default(),
        live_delivery: None,
        event_health: Default::default(),
        cancel_token: None,
        interaction_gate: Arc::new(tokio::sync::Mutex::new(())),
        host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        frozen: None,
        frozen_bytes: None,
        recall_items: vec![],
        agent_pool: crate::session::agent_pool::AgentPool::new(),
        title: None,
        tags: vec![],
        continuation_armed: armed,
        continuation_epoch: epoch,
        continuation_in_flight: false,
        continuation_mq_steering_pending: false,
        recovery_settlement_pending: false,
        view_only: false,
    }
}

/// MQ steering 在 continuation 执行中到达：须置 pending，不得静默丢弃。
#[test]
fn test_mq_steering_during_in_flight_sets_pending() {
    let mut state = make_session_state(false, 2);
    state.continuation_in_flight = true;
    let req = ContinuationRequest {
        session_id: "session-1".to_string(),
        kind: BgTaskKind::Agent,
        mq_steering: true,
        pending_result: false,
        recovery: false,
    };
    assert!(
        super::take_continuation_for_request(&mut state, &req).is_none(),
        "in_flight 时不应立即调度"
    );
    assert!(
        state.continuation_mq_steering_pending,
        "须保留 pending 供 in_flight 结束后补发"
    );
}

/// 只有 bg agent（kind=Agent）完成才触发：Shell 完成不得消费标记。
#[test]
fn test_take_only_agent_kind_runs_continuation() {
    let mut state = make_session_state(true, 0);

    // shell 完成：即使标记已置位也不触发，标记保持
    assert!(
        super::take_continuation_if_armed(&mut state, BgTaskKind::Shell).is_none(),
        "bg shell 完成不得触发续跑"
    );
    assert!(state.continuation_armed, "shell 完成不应消费取消标记");

    // agent 完成：原子 take，返回 epoch
    assert_eq!(
        super::take_continuation_if_armed(&mut state, BgTaskKind::Agent),
        Some(0)
    );
    assert!(!state.continuation_armed, "take 后标记必须清除");

    // 同轮次后续 agent 完成：标记已清除，不再重复续跑（每 session coalesce）
    assert!(
        super::take_continuation_if_armed(&mut state, BgTaskKind::Agent).is_none(),
        "同一取消轮次只运行一次续跑"
    );
}

/// 未置位（prompt 未被取消 / 新 prompt 已清除）→ 不触发。
#[test]
fn test_take_skips_when_not_armed() {
    let mut state = make_session_state(false, 3);
    assert!(super::take_continuation_if_armed(&mut state, BgTaskKind::Agent).is_none());
    assert!(!state.continuation_armed);
}

/// epoch 代际：用户显式新 prompt 递增 epoch 后，已排队未运行的续跑失效。
///
/// 场景：cancel → armed；bg 完成 → scheduler take（epoch=0）；用户新 prompt
/// 已执行（epoch=1）；续跑拿到 prompt lock 后校验代际 → 放弃。
#[test]
fn test_epoch_invalidation_clears_queued_continuation() {
    let mut state = make_session_state(true, 0);

    // scheduler 原子 take（记录 epoch=0）
    let epoch =
        super::take_continuation_if_armed(&mut state, BgTaskKind::Agent).expect("armed 应可 take");

    // 用户显式新 prompt：清除标记 + 递增代际（dispatch_prompt_turn 的行为）
    state.continuation_armed = false;
    state.continuation_epoch += 1;

    // 续跑执行前校验：代际已变 → 放弃
    assert!(
        !super::continuation_still_valid(&state, epoch),
        "新 prompt 后已排队的续跑必须失效"
    );

    // 未变化（无新 prompt）：仍有效
    let mut state2 = make_session_state(true, 5);
    let epoch2 = super::take_continuation_if_armed(&mut state2, BgTaskKind::Agent).unwrap();
    assert!(super::continuation_still_valid(&state2, epoch2));
}

/// epoch 校验只认当前代际：旧代际请求一律失效。
#[test]
fn test_stale_epoch_never_valid() {
    let state = make_session_state(false, 7);
    assert!(!super::continuation_still_valid(&state, 6));
    assert!(super::continuation_still_valid(&state, 7));
}

/// 查询失败恢复资格：同代际、未关闭、无续跑在飞时置回 armed。
#[test]
fn test_restore_armed_only_within_same_generation() {
    let mut state = make_session_state(false, 7);
    assert!(super::restore_continuation_armed(&mut state, 7));
    assert!(state.continuation_armed, "同代际必须恢复一次性资格");

    let mut stale = make_session_state(false, 7);
    assert!(!super::restore_continuation_armed(&mut stale, 6));
    assert!(!stale.continuation_armed, "旧代际不得恢复资格");
}

/// 关闭中或已有续跑在飞时，失败查询不能重新制造一次并发续跑资格。
#[test]
fn test_restore_armed_skips_closing_and_in_flight() {
    let mut closing = make_session_state(false, 7);
    closing.closing = true;
    assert!(!super::restore_continuation_armed(&mut closing, 7));
    assert!(!closing.continuation_armed);

    let mut closing_in_flight = make_session_state(false, 7);
    closing_in_flight.close_in_flight = 1;
    assert!(!super::restore_continuation_armed(
        &mut closing_in_flight,
        7
    ));

    let mut running = make_session_state(false, 7);
    running.continuation_in_flight = true;
    assert!(!super::restore_continuation_armed(&mut running, 7));
    assert!(!running.continuation_armed);
}

/// 恢复后的资格属于当前代际：新 prompt / 再次 Stop 递增 epoch 后不得复活旧请求。
#[test]
fn test_restored_armed_does_not_survive_new_generation() {
    let mut state = make_session_state(false, 3);
    assert!(super::restore_continuation_armed(&mut state, 3));

    // 用户新 prompt：清除 armed 并递增代际（dispatch_prompt_turn 的既有行为）。
    state.continuation_armed = false;
    state.continuation_epoch += 1;
    assert!(!super::continuation_still_valid(&state, 3));
    assert!(!super::continuation_dispatchable(
        &state, 3, true, false, false, false, false
    ));
    assert_eq!(
        super::take_continuation_if_armed(&mut state, BgTaskKind::Agent),
        None,
        "新 prompt 后旧代际不得再 take 出资格"
    );

    // 再次 Stop：同样递增代际；即使重新 arm，也只能属于新代际。
    let mut stopped = make_session_state(false, 3);
    assert!(super::restore_continuation_armed(&mut stopped, 3));
    stopped.continuation_epoch += 1;
    stopped.continuation_armed = true;
    assert!(!super::continuation_still_valid(&stopped, 3));
    assert_eq!(
        super::take_continuation_if_armed(&mut stopped, BgTaskKind::Agent),
        Some(4),
        "再次 Stop 的资格只属于新代际"
    );
}

/// 取消正在执行的 continuation 不置位 armed（防自动链式续跑）。
#[test]
fn test_cancel_does_not_arm_in_flight_continuation() {
    // 续跑执行中（in_flight）：cancel 不 arm
    let mut state = make_session_state(false, 1);
    state.continuation_in_flight = true;
    assert!(
        !super::cancel_arms_continuation(&state),
        "取消续跑本身不得 arm 自动链式续跑"
    );
    // 模拟 notify cancel 分支：in_flight 时不写 armed
    if super::cancel_arms_continuation(&state) {
        state.continuation_armed = true;
    }
    assert!(
        !state.continuation_armed,
        "in_flight 时 cancel 不得置位 armed"
    );

    // 普通 prompt 运行中（非续跑）：cancel 正常 arm
    let state2 = make_session_state(false, 1);
    assert!(
        super::cancel_arms_continuation(&state2),
        "普通 prompt 取消应 arm"
    );
}

/// cancel ↔ bg callback race 兜底的 eligibility（纯逻辑）：
/// 仅当"会置位 armed（非 in_flight）且队列有 pending SubAgentComplete Defer"
/// 时，cancel 才补发一次 continuation 请求。
#[test]
fn test_cancel_schedule_race_eligibility() {
    // 典型 race：bg 结果已 route（Defer 在队列），cancel 需补发
    let state = make_session_state(false, 1);
    assert!(
        super::cancel_should_schedule_continuation(&state, true),
        "cancel 置位前 bg 已完成且 Defer 已入队 → 必须补发"
    );

    // 无 pending Defer：bg 尚未完成，等其完成通知即可，不补发
    assert!(
        !super::cancel_should_schedule_continuation(&state, false),
        "队列无 Defer 时补发会导致空跑续跑"
    );

    // 取消的是续跑本身（in_flight）：即使有 Defer 也不补发（不链式）
    let mut in_flight = make_session_state(false, 1);
    in_flight.continuation_in_flight = true;
    assert!(
        !super::cancel_should_schedule_continuation(&in_flight, true),
        "取消续跑不得触发补发"
    );
    assert!(!super::cancel_should_schedule_continuation(
        &in_flight, false
    ));
}

/// dispatch 前确认：代际有效 **且** 队列仍有 SubAgentComplete Defer 才续跑；
/// Defer 已被消费（如用户 prompt drain_all）则跳过空跑。
#[test]
fn test_continuation_dispatchable_requires_pending_defer() {
    let state = make_session_state(false, 3);
    // 代际有效 + Defer 在队 → 可 dispatch
    assert!(super::continuation_dispatchable(
        &state, 3, true, false, false, false, false
    ));
    // 代际有效但 Defer 已被消费 → 跳过（空跑无意义）
    assert!(!super::continuation_dispatchable(
        &state, 3, false, false, false, false, false
    ));
    // 代际失效（用户新 prompt）→ 跳过
    assert!(!super::continuation_dispatchable(
        &state,
        3 + 1,
        true,
        false,
        false,
        false,
        false
    ));
    assert!(!super::continuation_dispatchable(
        &state,
        3 + 1,
        false,
        false,
        false,
        false,
        false
    ));
}

/// [T01] 后台结果续跑不依赖 SubAgentComplete Defer：只在 mailbox 仍有
/// Ready 结果时 dispatch，Covered 或 Stop 后不得空转唤醒主模型。
#[test]
fn async_result_continuation_requires_ready_result() {
    let state = make_session_state(false, 3);
    // 无 Defer，但 mailbox 有 Ready 结果 → 可续跑一次。
    assert!(super::continuation_dispatchable(
        &state, 3, false, false, false, true, true
    ));
    // 结果已被覆盖 / 从未 Ready → 跳过。
    assert!(!super::continuation_dispatchable(
        &state, 3, false, false, false, true, false
    ));
    // 用户新 prompt 使代际失效 → 即使有 Ready 结果也不续跑。
    assert!(!super::continuation_dispatchable(
        &state,
        3 + 1,
        false,
        false,
        false,
        true,
        true
    ));
    // mq_steering 分支优先，结果续跑不能绕过 steering 队列。
    assert!(!super::continuation_dispatchable(
        &state, 3, false, false, true, true, true
    ));
}

#[tokio::test]
async fn test_scheduler_exits_on_host_shutdown_even_if_continuation_ingress_still_exists() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ContinuationRequest>();
    let root = Arc::new(tx);
    let _bounded_callback_clone = root.clone();
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    assert!(super::recv_until_shutdown(&mut rx, &shutdown)
        .await
        .is_none());
    assert!(
        !root.is_closed(),
        "kept-alive ingress must not be the exit signal"
    );
}

#[tokio::test]
async fn test_scheduler_does_not_own_its_ingress_sender() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ContinuationRequest>();
    let root = Arc::new(tx);
    let scheduler_ingress = Arc::downgrade(&root);
    drop(root);

    assert!(scheduler_ingress.upgrade().is_none());
    assert!(
        super::recv_until_shutdown(&mut rx, &CancellationToken::new())
            .await
            .is_none()
    );
}

#[tokio::test]
async fn test_continuation_child_is_rejected_after_admission_closes() {
    let (owner, spawner) = crate::host::task_scope::HostTaskOwner::new();
    owner.begin_shutdown();
    let started = Arc::new(AtomicBool::new(false));
    let started_task = started.clone();
    assert!(spawner
        .spawn(
            crate::host::task_scope::HostTaskOwnerKind::Session,
            crate::host::task_scope::HostTaskKind::ContinuationTurn,
            async move {
                started_task.store(true, Ordering::SeqCst);
            },
        )
        .is_err());
    tokio::task::yield_now().await;
    assert!(!started.load(Ordering::SeqCst));
}
// ── M13：cron 触发承载预算与稳定身份 ──────────────────────────────────────────

fn cron_queue() -> peri_acp_types::session::MessageQueue {
    peri_acp_types::session::MessageQueue::default()
}

async fn drain_reminders(
    queue: &peri_acp_types::session::MessageQueue,
) -> Vec<peri_acp_types::system_reminder::SystemReminder> {
    queue
        .drain_all_async()
        .await
        .into_iter()
        .filter_map(|message| match message.payload {
            peri_acp_types::session::QueuedPayload::SystemReminder(reminder) => {
                Some(reminder.into_inner())
            }
            peri_acp_types::session::QueuedPayload::Message(_) => None,
        })
        .collect()
}

/// 可承载预算内的触发按 task + firing 身份投递，且 metadata 不重复保存完整 prompt。
#[tokio::test]
async fn cron_trigger_is_delivered_with_stable_identity_and_identity_only_metadata() {
    let queue = cron_queue();
    let trigger = peri_acp_types::cron::CronTrigger {
        task_id: "task-1".into(),
        firing_id: "2026-10-07T00:00:00+00:00".into(),
        prompt: "检查构建状态".into(),
    };

    let first = super::enqueue_cron_trigger(&queue, &trigger).await;
    assert_eq!(first, super::CronTriggerAdmission::Delivered);
    let delivered_again = super::enqueue_cron_trigger(&queue, &trigger).await;
    assert_eq!(delivered_again, super::CronTriggerAdmission::Delivered);

    let reminders = drain_reminders(&queue).await;
    // MQ 以稳定 ID 去重：同一 firing 的重复投递复用同一行，不产生两条提醒。
    assert_eq!(reminders.len(), 1, "同一 firing 只进入队列一次");
    for reminder in &reminders {
        assert_eq!(reminder.kind, "triggered");
        assert!(reminder.metadata.get("prompt").is_none());
        assert_eq!(reminder.metadata["task_id"], "task-1");
        assert_eq!(reminder.metadata["firing_id"], "2026-10-07T00:00:00+00:00");
        assert_eq!(reminder.metadata["prompt_bytes"], "检查构建状态".len());
        assert_eq!(
            peri_acp_types::cron::cron_trigger_prompt(reminder).as_deref(),
            Some("检查构建状态")
        );
    }
    assert_eq!(
        peri_acp_types::cron::cron_firing_delivery_id("task-1", "2026-10-07T00:00:00+00:00"),
        peri_acp_types::cron::cron_firing_delivery_id("task-1", "2026-10-07T00:00:00+00:00"),
        "同一 firing 的重试必须复用同一 delivery_id"
    );
}

/// 历史超长任务不得 panic、不得截断后照常执行；必须留下可观察的投递失败。
#[tokio::test]
async fn oversized_historical_cron_trigger_fails_observably_without_truncated_execution() {
    let queue = cron_queue();
    let prompt = "汉".repeat(peri_acp_types::cron::MAX_CRON_PROMPT_BYTES / 3 + 1);
    let trigger = peri_acp_types::cron::CronTrigger {
        task_id: "legacy-task".into(),
        firing_id: "2026-10-07T00:00:00+00:00".into(),
        prompt: prompt.clone(),
    };

    match super::enqueue_cron_trigger(&queue, &trigger).await {
        super::CronTriggerAdmission::Rejected { reason } => {
            assert!(
                reason.contains(&peri_acp_types::cron::MAX_CRON_PROMPT_BYTES.to_string()),
                "拒绝必须给出承载限制: {reason}"
            );
        }
        super::CronTriggerAdmission::Delivered => panic!("超长任务不得被静默接纳"),
    }

    let reminders = drain_reminders(&queue).await;
    assert_eq!(reminders.len(), 1, "必须留下恰好一条失败证据");
    let notice = &reminders[0];
    assert_eq!(notice.kind, "trigger_undeliverable");
    assert!(!notice.body.contains(&prompt), "失败证据不得回放超长原文");
    assert!(!notice
        .audiences
        .contains(peri_acp_types::system_reminder::ReminderAudience::Model));
    assert!(peri_acp_types::system_reminder::reminder_egress_allowed(
        notice,
        peri_acp_types::system_reminder::ReminderAudience::Tui
    ));
    assert_eq!(notice.metadata["prompt_bytes"], prompt.len());
}

#[test]
fn session_event_health_is_sticky_and_instance_scoped() {
    use peri_acp_types::event_v2::EmitOutcome;
    let state = make_session_state(false, 0);
    let other = make_session_state(false, 0);
    assert!(!state.event_health().dirty);
    state.event_health.record_state(EmitOutcome::Lagging, 3);
    let snapshot = state.event_health();
    assert!(snapshot.dirty);
    assert_eq!(snapshot.state_dropped, 3);
    state.event_health.record_state(EmitOutcome::Sent, 1);
    assert_eq!(state.event_health(), snapshot);
    assert!(!other.event_health().dirty);
}
