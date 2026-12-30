//! MQ 请求只是一条提示。归属、代次和执行状态在真正准入前复核。

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use peri_acp_types::interaction::{
    ApprovalDecision, InteractionContext, InteractionResponse, TrustedInteractionOwner,
    UserInteractionBroker,
};
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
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
fn make_session_state(epoch: u64) -> SessionState {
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
        continuation_epoch: epoch,
        continuation_in_flight: false,
        recovery_settlement_pending: false,
        view_only: false,
    }
}

#[test]
fn continuation_requires_current_session_and_unoccupied_execution_slot() {
    let mut state = make_session_state(7);
    let request = ContinuationRequest {
        session_id: state.session_id.clone(),
        recovery: false,
    };
    let epoch = super::take_continuation_for_request(&state, &request).unwrap();
    assert!(super::continuation_still_valid(&state, epoch));
    state.continuation_epoch += 1;
    assert!(!super::continuation_still_valid(&state, epoch));
    state.continuation_in_flight = true;
    assert_eq!(super::take_continuation_for_request(&state, &request), None);
    state.continuation_in_flight = false;
    state.close_in_flight = 1;
    assert_eq!(super::take_continuation_for_request(&state, &request), None);
    state.close_in_flight = 0;
    state.session_id = "replacement".to_owned();
    assert_eq!(super::take_continuation_for_request(&state, &request), None);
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
    let state = make_session_state(0);
    let other = make_session_state(0);
    assert!(!state.event_health().dirty);
    state.event_health.record_state(EmitOutcome::Lagging, 3);
    let snapshot = state.event_health();
    assert!(snapshot.dirty);
    assert_eq!(snapshot.state_dropped, 3);
    state.event_health.record_state(EmitOutcome::Sent, 1);
    assert_eq!(state.event_health(), snapshot);
    assert!(!other.event_health().dirty);
}
