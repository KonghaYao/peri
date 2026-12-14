use crate::agent::async_tasks::TaskManager;
use crate::agent::react::ReactLLM;
use crate::agent::react::Reasoning;
use crate::agent::react::StreamingContext;
use crate::agent::stages::ReceiveInput;
use crate::middleware::chain::MiddlewareChain;
use crate::session::queue::MessageSource;
use crate::session::queue::QueuedMessage;
use crate::session::subagent::ChildRunOutcome;
use crate::session::subagent::SubagentHost;
use crate::session::FrozenContext;
use crate::session::Session;
use crate::tools::BaseTool;

use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::BgTaskRegistration;
use peri_acp_types::tasks::{TaskManager as TaskManagerPort, TaskRegistrationTicket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn old_bound_control_message_is_suppressed_on_new_run() {
    let manager = Arc::new(TaskManager::new());
    let child = crate::session::subagent::child_runner::tests::make_child(manager.clone(), true);
    let built = crate::session::subagent::child_runner::tests::nested_context(
        &child,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let old_execution = peri_acp_types::session::ExecutionBinding {
        turn_id: Default::default(),
        attempt_id: Default::default(),
    };
    let reminder = crate::session::producer_reminders::trusted_reminder(
        peri_acp_types::system_reminder::ReminderCategory::Task,
        "subagent_task_lifecycle",
        "old_run_control",
        peri_acp_types::system_reminder::ReminderSeverity::Info,
        peri_acp_types::system_reminder::ReminderDelivery::Required,
        "old run control".into(),
        None,
        serde_json::json!({}),
    );
    child.queue().push_sync(
        QueuedMessage::system_reminder(
            crate::session::MessageKind::Defer,
            MessageSource::SystemInjected,
            reminder,
        )
        .with_policy(peri_acp_types::session::MessagePolicy::continue_current_run(old_execution)),
    );
    let received = crate::agent::stages::receive::run_receive(ReceiveInput {
        context: built.context,
    })
    .await
    .expect("the run receive fixture result is required for this assertion");
    assert_eq!(received.consumed_count, 1);
    assert_eq!(received.wake_up_count, 0, "旧执行绑定必须被抑制");
}

struct FailingLlm;

#[async_trait::async_trait]
impl ReactLLM for FailingLlm {
    async fn generate_reasoning(
        &self,
        _messages: &[crate::messages::BaseMessage],
        _tools: &[&dyn BaseTool],
        _streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        Err(anyhow::anyhow!("model failed").into())
    }
}

/// 执行错误 + 交接写入失败：原错误与结构化 handoff_persistence_failed 同时保留。
#[tokio::test(start_paused = true)]
async fn execution_error_with_handoff_write_failure_keeps_both_causes() {
    let manager = Arc::new(TaskManager::new());
    let child_id = uuid::Uuid::now_v7().to_string();
    let child = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some(child_id.clone()),
    );
    let (owner, store) =
        crate::session::subagent::child_runner::tests::bind_owner_store(&child, &manager);
    child.set_subagent_host(SubagentHost {
        task_manager: Some(manager.clone()),
        child_owner: Some(owner),
        ..Default::default()
    });
    TaskManagerPort::register(
        manager.as_ref(),
        BgTaskRegistration {
            task_id: "shell-permanent".into(),
            kind: BgTaskKind::Shell,
            summary: "permanent".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        },
    )
    .expect("the register fixture result is required for this assertion");
    child.queue().push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        crate::messages::BaseMessage::human("run shell"),
    ));
    let built = crate::session::subagent::build_v2_subagent_context(
        Some(child.clone()),
        Box::new(FailingLlm),
        Arc::new(MiddlewareChain::new()),
        Vec::new(),
        Arc::new(|_| true),
        None,
        "/tmp",
        child.config().cancel_token.as_ref().clone(),
        None,
        None,
        None,
        None,
        Some(crate::session::subagent::agent_id_from_child_thread(
            &child_id,
        )),
    );
    let permit = crate::session::subagent::child_runner::tests::permit_for(&child, &built.context);
    store.restrict_to_history_read_only();
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        crate::session::subagent::child_runner::run_child_until_terminal(built.context, 10, &child),
    )
    .await
    .expect("model failure must not wait for D");
    if let Some(permit) = permit {
        permit.finish(Err("handoff persistence failed".into()));
    }
    let ChildRunOutcome::HandoffFailed { cause, failure } = outcome else {
        panic!("expected structured handoff failure: {outcome:?}");
    };
    let cause = cause.expect("原执行错误必须保留");
    assert!(
        cause.user_facing_message().contains("model failed"),
        "{cause:?}"
    );
    assert!(
        failure.error.to_string().contains("persistence")
            || failure.error.to_string().contains("append_history"),
        "{:?}",
        failure.error
    );
    let receipt = failure.receipt.expect("冻结交接身份必须保留");
    assert_eq!(receipt.child_thread_id, child_id);
    assert!(receipt
        .tasks
        .iter()
        .any(|task| task.task_id == "shell-permanent"));
}

/// Receive 的 canonical 提交跨过 D：提交完成后才判定到期，必须交接该未推理消息，
/// 不能因 active/pending/MQ 已清空而误报 Settled。
#[tokio::test(start_paused = true)]
async fn receive_commit_crossing_deadline_hands_off_unprocessed_result() {
    let manager = Arc::new(TaskManager::new());
    let child_id = uuid::Uuid::now_v7().to_string();
    let child = Session::new(
        Arc::from("/tmp"),
        FrozenContext::builder().build(),
        Some(child_id.clone()),
    );
    let (owner, _store) =
        crate::session::subagent::child_runner::tests::bind_owner_store(&child, &manager);
    child.set_subagent_host(SubagentHost {
        task_manager: Some(manager.clone()),
        child_owner: Some(owner),
        ..Default::default()
    });
    let ticket = TaskManagerPort::register(
        manager.as_ref(),
        BgTaskRegistration {
            task_id: "shell-task".into(),
            kind: BgTaskKind::Shell,
            summary: "permanent until result arrives".into(),
            pid: None,
            kill: Some(Box::new(|| {})),
        },
    )
    .expect("the register fixture result is required for this assertion");
    child.queue().push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        crate::messages::BaseMessage::human("run shell"),
    ));
    let built =
        crate::session::subagent::child_runner::tests::fixed_context(&child, "child answer");
    let permit = crate::session::subagent::child_runner::tests::permit_for(&child, &built.context);
    let run_child = child.clone();
    let mut runner = tokio::spawn(async move {
        let outcome = crate::session::subagent::child_runner::run_child_until_terminal(
            built.context,
            10,
            &run_child,
        )
        .await;
        if let Some(permit) = permit {
            permit.finish(Ok(()));
        }
        outcome
    });
    while !child.transcript().read().entries().iter().any(|entry| {
        matches!(entry, crate::session::TranscriptEntry::Reminder { reminder, .. }
            if reminder.as_reminder().kind == "active_background_shell_before_submit")
    }) {
        tokio::task::yield_now().await;
    }
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    // No process exists in this fixture; the delayed obligation is the message.
    manager.confirm_external_execution_stopped(&ticket);
    assert!(manager.complete(
        &ticket,
        crate::session::subagent::child_runner::tests::nested_result()
    ));
    let (entered, release) = child.queue().gate_next_receive();
    let delivery_id = peri_acp_types::messages::MessageId::new();
    let reminder = crate::session::producer_reminders::trusted_reminder(
        peri_acp_types::system_reminder::ReminderCategory::Task,
        "subagent_task_lifecycle",
        "late_terminal_result",
        peri_acp_types::system_reminder::ReminderSeverity::Info,
        peri_acp_types::system_reminder::ReminderDelivery::Required,
        "late terminal result".into(),
        None,
        serde_json::json!({}),
    );
    child.queue().push_sync(
        QueuedMessage::system_reminder_with_delivery_id(
            crate::session::MessageKind::Defer,
            MessageSource::SystemInjected,
            reminder,
            delivery_id,
        )
        .with_policy(peri_acp_types::session::MessagePolicy::ensure_processing()),
    );
    entered.await.expect("Receive must enter canonical append");
    // D 在 append 等待期间届满，提交完成后再判定。
    tokio::time::advance(Duration::from_secs(121)).await;
    let _ = release.send(());
    let outcome = tokio::time::timeout(Duration::from_secs(5), &mut runner)
        .await
        .expect("runner must finish after commit")
        .expect("the expect fixture result is required for this assertion");
    let ChildRunOutcome::HandedOff { receipt } = outcome else {
        panic!("committed-but-unreasoned result must hand off: {outcome:?}");
    };
    assert!(receipt.tasks.is_empty(), "task 已终态");
    assert!(
        receipt.message_ids.contains(&delivery_id),
        "receipt 必须携带未推理消息身份: {:?}",
        receipt.message_ids
    );
    assert_eq!(manager.active_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn lead_consumes_live_worker_result_after_normal_settlement_deadline() {
    run_waiting_lead(None).await;
}

#[tokio::test(start_paused = true)]
async fn short_shell_does_not_cap_long_worker() {
    run_waiting_lead(Some(5)).await;
}

#[tokio::test(start_paused = true)]
async fn stalled_shell_keeps_its_deadline_alongside_live_worker() {
    run_waiting_lead(Some(300)).await;
}

fn register_worker(manager: &TaskManager, id: &str) -> TaskRegistrationTicket {
    TaskManagerPort::register_live_agent(
        manager,
        peri_acp_types::tasks::LiveAgentRegistration {
            task_id: id.into(),
            child_thread_id: format!("worker-{id}"),
            summary: "nested work".into(),
            queue: crate::session::MessageQueue::new(),
            cancel: tokio_util::sync::CancellationToken::new(),
        },
    )
    .expect("register live worker")
}

async fn run_waiting_lead(shell_seconds: Option<u64>) {
    use super::{
        make_child, nested_context, nested_result, permit_for, settle_nested_task,
        ChildSettlementWindow,
    };

    let manager = Arc::new(TaskManager::new());
    let child = make_child(manager.clone(), true);
    let ticket = register_worker(&manager, "nested-task");
    let shell = shell_seconds.map(|seconds| {
        let ticket = TaskManagerPort::register(
            manager.as_ref(),
            BgTaskRegistration {
                task_id: "shell-task".into(),
                kind: BgTaskKind::Shell,
                summary: "check".into(),
                pid: None,
                kill: Some(Box::new(|| {})),
            },
        )
        .unwrap();
        manager.confirm_external_execution_stopped(&ticket);
        (seconds, ticket)
    });
    child.queue().push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        crate::messages::BaseMessage::human("initial child work"),
    ));
    let initial_calls = Arc::new(AtomicUsize::new(0));
    let result_calls = Arc::new(AtomicUsize::new(0));
    let mut built = nested_context(&child, initial_calls.clone(), result_calls.clone());
    let window = Arc::new(ChildSettlementWindow::default());
    built.context.async_ctx.child_settlement = Some(window.clone());
    let permit = permit_for(&child, &built.context);
    let worker = async {
        if let Some((seconds, shell_ticket)) = shell {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            let mut result = nested_result();
            result.task_id = "shell-task".into();
            assert!(manager.complete(&shell_ticket, result));
        }
        tokio::time::sleep(Duration::from_secs(180)).await;
        manager.confirm_external_execution_stopped(&ticket);
        settle_nested_task(&child, &manager, &ticket);
        std::future::pending::<()>().await;
    };
    let started = tokio::time::Instant::now();
    let outcome = tokio::select! {
        () = worker => unreachable!(),
        outcome = crate::session::subagent::child_runner::run_child_until_terminal(built.context, 10, &child) => outcome,
        _ = tokio::time::sleep(Duration::from_secs(if shell_seconds == Some(300) {125} else {200})) => panic!("lead missed its deadline"),
    };
    if let Some(permit) = permit {
        permit.finish(Ok(()));
    }
    if shell_seconds == Some(300) {
        let ChildRunOutcome::HandedOff { receipt } = outcome else {
            panic!("a stalled shell must hand off at its deadline: {outcome:?}");
        };
        assert!(started.elapsed() >= Duration::from_secs(120));
        assert_eq!(
            receipt.reason,
            super::ChildHandoffReason::SettlementDeadline
        );
        return;
    }
    assert!(matches!(outcome, ChildRunOutcome::Settled), "{outcome:?}");
    assert!(!window.is_started(), "a second wave must still be possible");
    assert!(initial_calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(result_calls.load(Ordering::SeqCst), 1);
}

/// 在认领终态后、MQ 准入前暂停投递，确保 lead 首次检查时看到 Completing。
async fn completing_worker(child: &Session, manager: Arc<TaskManager>) -> impl FnOnce() {
    use crate::session::bg_complete::{queue_terminal_delivery, task_bg_complete_callback};

    let ticket = register_worker(&manager, "nested-task");
    manager.confirm_external_execution_stopped(&ticket);
    let delivery = task_bg_complete_callback(queue_terminal_delivery(child.queue().clone()));
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gate = parking_lot::Mutex::new(Some((entered_tx, release_rx)));
    let worker = std::thread::spawn(move || {
        let gated = Arc::new(
            move |result: &crate::agent::events::BackgroundTaskResult, kind| {
                let (signal, wait) = gate.lock().take().expect("one terminal delivery");
                signal.send(()).expect("runner awaits delivery");
                wait.recv().expect("release terminal delivery");
                delivery(result, kind)
            },
        );
        assert!(manager
            .settle_completed(&ticket, super::nested_result(), gated)
            .unwrap());
    });
    entered.await.expect("worker entered completion callback");
    move || {
        release.send(()).expect("worker is still delivering");
        worker.join().expect("worker completion committed");
    }
}

struct TwoWaveLead {
    manager: Arc<TaskManager>,
    next_worker: tokio::sync::mpsc::UnboundedSender<TaskRegistrationTicket>,
    consumed: AtomicUsize,
}

#[async_trait::async_trait]
impl ReactLLM for TwoWaveLead {
    async fn generate_reasoning(
        &self,
        messages: &[crate::messages::BaseMessage],
        _tools: &[&dyn BaseTool],
        _streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        if messages
            .iter()
            .any(|m| m.content().contains("second-result"))
        {
            assert_eq!(self.consumed.fetch_add(1, Ordering::SeqCst), 1);
        } else if messages
            .iter()
            .any(|m| m.content().contains("nested-result"))
        {
            assert_eq!(self.consumed.fetch_add(1, Ordering::SeqCst), 0);
            self.next_worker
                .send(register_worker(&self.manager, "second"))
                .unwrap();
        }
        Ok(Reasoning::with_answer("", "lead response"))
    }
}

#[tokio::test(start_paused = true)]
async fn completing_worker_result_can_launch_another_long_wave() {
    use crate::session::bg_complete::{queue_terminal_delivery, task_bg_complete_callback};

    let manager = Arc::new(TaskManager::new());
    let child = super::make_child(manager.clone(), true);
    let release = completing_worker(&child, manager.clone()).await;
    let (next_worker, mut started) = tokio::sync::mpsc::unbounded_channel();
    let lead = Arc::new(TwoWaveLead {
        manager: manager.clone(),
        next_worker,
        consumed: AtomicUsize::new(0),
    });
    let mut built = super::fixed_context(&child, "lead");
    built.context.runtime.llm = lead.clone();
    let permit = super::permit_for(&child, &built.context).unwrap();
    let workers = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        release();
        let ticket = started
            .recv()
            .await
            .expect("lead launched the second worker");
        tokio::time::sleep(Duration::from_secs(180)).await;
        manager.confirm_external_execution_stopped(&ticket);
        let mut result = super::nested_result();
        result.task_id = "second".into();
        result.output = "second-result".into();
        let delivery = task_bg_complete_callback(queue_terminal_delivery(child.queue().clone()));
        assert!(manager.settle_completed(&ticket, result, delivery).unwrap());
        std::future::pending::<()>().await;
    };
    let outcome = tokio::select! {
        () = workers => unreachable!(),
        outcome = super::super::run_child_until_terminal(built.context, 10, &child) => outcome,
        _ = tokio::time::sleep(Duration::from_secs(190)) => panic!("lead did not settle"),
    };
    permit.finish(Ok(()));
    assert!(matches!(outcome, ChildRunOutcome::Settled), "{outcome:?}");
    assert_eq!(lead.consumed.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn stalled_worker_delivery_hands_off_at_deadline() {
    let manager = Arc::new(TaskManager::new());
    let child = super::make_child(manager.clone(), true);
    let release = completing_worker(&child, manager.clone()).await;
    let built = super::fixed_context(&child, "lead");
    let permit = super::permit_for(&child, &built.context).unwrap();
    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(125),
        super::super::run_child_until_terminal(built.context, 10, &child),
    )
    .await
    .expect("a stalled completion must not keep the lead alive");
    permit.finish(Ok(()));
    release();
    let ChildRunOutcome::HandedOff { receipt } = outcome else {
        panic!("undelivered worker result must hand off: {outcome:?}");
    };
    assert!(started.elapsed() >= Duration::from_secs(120));
    assert_eq!(
        receipt.reason,
        crate::session::subagent::ChildHandoffReason::SettlementDeadline
    );
    assert!(receipt
        .tasks
        .iter()
        .any(|task| task.task_id == "nested-task"));
    assert_eq!(
        child.queue().len_sync(),
        1,
        "late result stays with this lead"
    );
}

/// A quick sibling can wake the lead without completing its assignment.
#[tokio::test(start_paused = true)]
async fn out_of_order_workers_wake_lead_before_final_return() {
    let manager = Arc::new(TaskManager::new());
    let child = super::make_child(manager.clone(), true);
    let slow = register_worker(&manager, "first");
    let fast = register_worker(&manager, "second");
    child.queue().push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        crate::messages::BaseMessage::human("start both workers"),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let built = super::nested_context(&child, Arc::default(), calls.clone());
    let permit = super::permit_for(&child, &built.context).unwrap();
    let workers = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        manager.confirm_external_execution_stopped(&fast);
        super::settle_nested_task(&child, &manager, &fast);
        tokio::time::sleep(Duration::from_secs(180)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "first result must wake lead"
        );
        manager.confirm_external_execution_stopped(&slow);
        super::settle_nested_task(&child, &manager, &slow);
        std::future::pending::<()>().await;
    };
    let outcome = tokio::select! {
        () = workers => unreachable!(),
        outcome = super::super::run_child_until_terminal(built.context, 10, &child) => outcome,
        _ = tokio::time::sleep(Duration::from_secs(190)) => panic!("lead did not settle"),
    };
    permit.finish(Ok(()));
    assert!(matches!(outcome, ChildRunOutcome::Settled), "{outcome:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(child.queue().len_sync(), 0);
}
