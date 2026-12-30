use crate::session::session_activation::SessionActivation;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::MessageQueue;
use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};

async fn enqueue(queue: &MessageQueue, kind: MessageKind) {
    queue
        .push_async(QueuedMessage::new(
            kind,
            MessageSource::ShellComplete,
            BaseMessage::human("task result"),
        ))
        .await;
}

#[tokio::test]
async fn failed_inputs_and_passive_arrivals_do_not_restart_execution() {
    let activation = SessionActivation::default();
    let queue = MessageQueue::new();
    activation.allow();
    enqueue(&queue, MessageKind::Defer).await;
    activation.admit(queue.activation_ids().await.unwrap().into());
    activation.record_failed_attempt();
    assert!(!activation.can_activate(&queue).await.unwrap());
    enqueue(&queue, MessageKind::Info).await;
    assert!(!activation.can_activate(&queue).await.unwrap());
    enqueue(&queue, MessageKind::Defer).await;
    assert!(activation.can_activate(&queue).await.unwrap());
}

#[tokio::test]
async fn required_arrival_during_failed_attempt_remains_eligible() {
    let activation = SessionActivation::default();
    let queue = MessageQueue::new();
    activation.allow();
    enqueue(&queue, MessageKind::Defer).await;
    let watermark = queue.activation_ids().await.unwrap();
    activation.admit(watermark.clone().into());
    enqueue(&queue, MessageKind::Defer).await;
    activation.record_failed_attempt();
    assert!(activation.can_activate(&queue).await.unwrap());
}

#[tokio::test]
async fn explicit_stop_blocks_only_admitted_identities() {
    let activation = SessionActivation::default();
    let queue = MessageQueue::new();
    activation.allow();
    enqueue(&queue, MessageKind::Defer).await;
    let watermark = queue.activation_ids().await.unwrap();
    activation.admit(watermark.clone().into());
    activation.suppress();
    activation.record_failed_attempt();
    let replay = queue.snapshot().await.unwrap();
    queue.push_batch_async(replay).await;
    assert!(!activation.can_activate(&queue).await.unwrap());
    enqueue(&queue, MessageKind::Info).await;
    assert!(!activation.can_activate(&queue).await.unwrap());
    enqueue(&queue, MessageKind::Defer).await;
    assert!(activation.can_activate(&queue).await.unwrap());
    activation.allow();
    assert!(activation.can_activate(&queue).await.unwrap());
}

#[test]
fn recovery_allow_does_not_clear_an_explicit_stop() {
    let activation = SessionActivation::default();
    activation.suppress();

    assert!(!activation.try_allow());
    assert!(activation.user_stopped());
    assert!(!activation.is_allowed());

    // 用户显式继续可以重新授权旧输入。
    activation.allow();
    assert!(activation.is_allowed());
}

#[test]
fn recovery_allow_arms_execution_without_a_stop() {
    let activation = SessionActivation::default();
    activation.suppress();
    activation.allow();

    assert!(activation.try_allow());
    assert!(activation.is_allowed());
    assert!(!activation.user_stopped());
}

#[tokio::test]
async fn requeued_failed_input_preserves_its_admission_boundary() {
    let activation = SessionActivation::default();
    let queue = MessageQueue::new();
    activation.allow();
    enqueue(&queue, MessageKind::Defer).await;
    let watermark = queue.activation_ids().await.unwrap();
    activation.admit(watermark.clone().into());
    // MQ 失败重试不先提交：快照后按稳定 ID 重投是幂等的，接纳边界保持不变。
    let messages = queue.snapshot().await.expect("test MQ snapshot");
    activation.record_failed_attempt();
    queue.push_batch_async(messages).await;
    assert_eq!(
        queue.activation_ids().await.expect("test MQ watermark"),
        watermark
    );
    assert!(!activation.can_activate(&queue).await.unwrap());
}
