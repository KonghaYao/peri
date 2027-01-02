//! 终态投递：内存去重只挡重复投递，不能替存储回答「是否已经落库」。

use peri_acp_types::session::MessageSource;
use peri_acp_types::tasks::BgTaskKind;

use crate::agent::async_tasks::delivery::SessionTerminalDelivery;

use crate::session::test_resources::TestSession;
use crate::session::MessageQueue;

fn result(task_id: &str) -> crate::agent::events::BackgroundTaskResult {
    crate::agent::events::BackgroundTaskResult {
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

fn reminder_with_output(
    task_id: &str,
    output: &str,
) -> peri_acp_types::system_reminder::TrustedSystemReminder {
    let mut result = result(task_id);
    result.output = output.to_owned();
    crate::session::async_router::background_result_reminder(&result, BgTaskKind::Mcp)
}

/// 只读存储拒绝后，以原身份重投并核对持久 MQ 中只有一条结果。
#[tokio::test]
async fn retry_after_failed_enqueue_still_lands_the_result_once() {
    let session = TestSession::open().await;
    let reminder = crate::session::async_router::background_result_reminder(
        &result("task-retry"),
        BgTaskKind::Agent,
    );
    let delivery_id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("task-retry", "terminal");

    let failing = SessionTerminalDelivery::for_queue(MessageQueue::bind(
        session.read_only_resources().await,
        session.thread_id(),
    ));
    let error = failing
        .deliver(delivery_id, &reminder, MessageSource::SubAgentComplete)
        .await
        .expect_err("只读门面必须如实拒绝入队");
    assert!(!error.is_empty());

    let writable = SessionTerminalDelivery::for_queue(session.queue());
    writable
        .deliver(delivery_id, &reminder, MessageSource::SubAgentComplete)
        .await
        .expect("重试必须以存储事实为准完成落库");

    let entries = session
        .queue()
        .snapshot()
        .await
        .expect("the snapshot fixture result is required for this assertion");
    assert_eq!(entries.len(), 1, "结果最终必须落库且只落一条");
    assert_eq!(entries[0].delivery_id, Some(delivery_id));

    // 再次投递仍是幂等的：存储已有同一身份，不新增第二行。
    writable
        .deliver(delivery_id, &reminder, MessageSource::SubAgentComplete)
        .await
        .expect("the deliver fixture result is required for this assertion");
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

/// [回归] 入队失败必须撤销 Queued 接纳：同一 delivery ID 以不同放弃原因
/// 重试时，不能被 fingerprint 校验永久拒绝；已接纳后同源重投按既有忽略，生产来源不一致仍冲突。
#[tokio::test]
async fn retry_after_failed_enqueue_accepts_a_changed_body() {
    let session = TestSession::open().await;
    let delivery_id =
        crate::agent::async_tasks::delivery::terminal_delivery_id("task-retry", "abandoned");

    let first = reminder_with_output("task-retry", "monitor transport closed");
    let failing = SessionTerminalDelivery::for_queue(MessageQueue::bind(
        session.read_only_resources().await,
        session.thread_id(),
    ));
    failing
        .deliver(delivery_id, &first, MessageSource::McpNotification)
        .await
        .expect_err("只读门面必须如实拒绝入队");
    assert!(session.queue().snapshot().await.unwrap().is_empty());

    let second = reminder_with_output(
        "task-retry",
        "monitor task is unknown to its owner: invalid params",
    );
    let writable = SessionTerminalDelivery::for_queue(session.queue());
    writable
        .deliver(delivery_id, &second, MessageSource::McpNotification)
        .await
        .expect("重试的正文变化不得被 fingerprint 校验拒绝");

    let entries = session
        .queue()
        .snapshot()
        .await
        .expect("the snapshot fixture result is required for this assertion");
    assert_eq!(entries.len(), 1, "结果最终必须落库且只落一条");
    assert_eq!(entries[0].delivery_id, Some(delivery_id));

    // 已成功接纳的同一 ID 同源重投按既有忽略正文变化；生产来源不一致仍是身份冲突。
    let third = reminder_with_output("task-retry", "another abandonment reason");
    writable
        .deliver(delivery_id, &third, MessageSource::McpNotification)
        .await
        .expect("非严格来源的已接纳结果重投幂等忽略正文变化");
    assert_eq!(
        session
            .queue()
            .snapshot()
            .await
            .expect("the snapshot fixture result is required for this assertion")
            .len(),
        1,
        "不得追加第二条结果"
    );
    let error = writable
        .deliver(delivery_id, &third, MessageSource::ShellComplete)
        .await
        .expect_err("production source mismatch must conflict");
    assert!(
        error.contains("conflicting terminal result identity"),
        "{error}"
    );
}
