//! 后台 child 的终态兜底：没有投递路由时也必须一次写定终态与工作意图。

use crate::agent::events::BackgroundTaskResult;
use crate::session::test_resources::mock::MockSessionResources;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::thread::AgentStatus;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::thread::WorkState;
use std::sync::Arc;

fn result() -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: "task-1".into(),
        agent_name: "worker".into(),
        prompt_summary: "task".into(),
        success: true,
        output: "done".into(),
        tool_calls_count: 0,
        duration_ms: 0,
        timed_out: false,
        child_thread_id: Some("child".into()),
        subagent_failure: None,
        shell_output: None,
    }
}

fn resources() -> Arc<MockSessionResources> {
    let store = MockSessionResources::new();
    store.register_bound_session("child", "/tmp");
    store
}

async fn persisted(store: &MockSessionResources, status: AgentStatus) -> BackgroundTaskResult {
    store
        .set_work_state(&ThreadId::from("child"), WorkState::Working)
        .await
        .expect("the set work state fixture result is required for this assertion");
    let mut outcome = result();
    let store_ref: &dyn SessionResources = store;
    assert!(
        crate::session::subagent::background::persist_background_terminal(
            Some(store_ref),
            "child",
            status,
            &mut outcome,
            None,
            &mut None,
        )
        .await,
        "有存储时终态兜底必须成功"
    );
    outcome
}

/// 无 route 的完成兜底一次写定 Done + Idle，不残留 Done + working。
#[tokio::test]
async fn background_without_route_settles_done_idle() {
    let store = resources();
    persisted(&store, AgentStatus::Done).await;

    let meta = store
        .load_session_meta(&ThreadId::from("child"))
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(meta.agent_status, AgentStatus::Done);
    assert_eq!(meta.work_state, WorkState::Idle);
    assert_eq!(store.status_writes(), 1, "终态只能由一个写入点提交");
}

/// 无 route 的失败兜底一次写定 Error + Idle，不残留 Error + working。
#[tokio::test]
async fn background_without_route_settles_error_idle() {
    let store = resources();
    persisted(&store, AgentStatus::Error).await;

    let meta = store
        .load_session_meta(&ThreadId::from("child"))
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(meta.agent_status, AgentStatus::Error);
    assert_eq!(meta.work_state, WorkState::Idle);
    assert_eq!(store.status_writes(), 1, "终态只能由一个写入点提交");
}

/// 没有 SessionResources 时不写半状态：返回失败并让结果携带诊断。
#[tokio::test]
async fn background_without_resources_fails_closed() {
    let mut outcome = result();
    assert!(
        !crate::session::subagent::background::persist_background_terminal(
            None,
            "child",
            AgentStatus::Done,
            &mut outcome,
            None,
            &mut None,
        )
        .await
    );
    assert!(!outcome.success);
    assert!(
        outcome.output.contains("session resources unavailable"),
        "失败诊断必须可见: {}",
        outcome.output
    );
}

#[test]
fn child_run_replies_omit_inherited_and_previous_execution_text() {
    use crate::messages::{BaseMessage, ContentBlock};
    use crate::session::subagent::util::ChildRunReplies;
    use crate::session::MessageTranscript;
    use peri_acp_types::store::PersistedPayload;

    let mut transcript = MessageTranscript::new()
        .with_ancestor(vec![BaseMessage::ai("parent answer")])
        .with_own_payloads(vec![PersistedPayload::Message(BaseMessage::ai(
            "earlier child answer",
        ))]);
    let replies = ChildRunReplies::capture(&transcript);
    let before = transcript.active_payloads();
    let recovered = ChildRunReplies::capture_active(&before);
    assert!(replies.latest_text(&transcript).is_empty());
    assert!(recovered.latest_active_text(&before).is_empty());

    transcript.stage_ai_message(BaseMessage::ai_from_blocks(vec![
        ContentBlock::text(" current "),
        ContentBlock::reasoning("private reasoning"),
        ContentBlock::tool_use(
            "call",
            "lookup",
            serde_json::json!({"key":"private argument"}),
        ),
        ContentBlock::text("child answer "),
    ]));
    transcript.stage_tool_result(BaseMessage::tool_result("call", "private tool output"));
    transcript.commit_staged();
    let hidden = BaseMessage::ai("excluded answer");
    let hidden_id = hidden.id();
    for message in [BaseMessage::ai("  "), hidden] {
        transcript.stage_ai_message(message);
        transcript.commit_staged();
    }
    transcript.set_excluded(hidden_id, true);
    assert_eq!(replies.latest_text(&transcript), "current child answer");
    let mut after = transcript.active_payloads();
    assert_eq!(
        recovered.latest_active_text(&after),
        replies.latest_text(&transcript)
    );

    // Compact 后前缀消失、旧消息移到末尾，仍以消息身份区分本轮回复。
    after.drain(..before.len());
    after.push(before.last().expect("earlier child message").clone());
    assert_eq!(recovered.latest_active_text(&after), "current child answer");
}

#[tokio::test]
async fn finalization_replays_the_original_result_on_transient_errors_and_lost_replies() {
    use super::TerminalMqRoute;
    use peri_acp_types::session::MqFilter;
    for lost_reply in [false, true] {
        let store = resources();
        let target = ThreadId::from("parent");
        store.register_bound_session(&target, "/tmp");
        if lost_reply {
            store.fail_mq_enqueue_uncertain_after_write(0);
        } else {
            store.fail_next_finalizations(1);
        }
        let route = TerminalMqRoute {
            store: store.clone(),
            target: target.clone(),
        };
        let mut value = result();
        assert!(
            super::persist_background_terminal(
                Some(store.as_ref()),
                "child",
                AgentStatus::Done,
                &mut value,
                Some(&route),
                &mut None,
            )
            .await
        );
        let rows = store.mq_query(&target, MqFilter::default()).await.unwrap();
        assert!(value.success);
        assert_eq!(value.output, "done");
        assert_eq!(rows.len(), 1);
        assert_eq!(store.finalized_message_ids(), [rows[0].id; 2]);
        assert_eq!(
            store
                .load_session_meta(&ThreadId::from("child"))
                .await
                .unwrap()
                .agent_status,
            AgentStatus::Done
        );
    }
}

#[tokio::test]
async fn delayed_publication_retries_only_the_atomic_commit_before_notifying() {
    use super::TerminalMqRoute;
    use peri_acp_types::session::MqFilter;
    use peri_acp_types::tasks::{BgTaskKind, OnBgCompleteFn};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let store = resources();
    let target = ThreadId::from("parent");
    store.register_bound_session(&target, "/tmp");
    store.fail_next_finalizations(2);
    let route = TerminalMqRoute {
        store: store.clone(),
        target: target.clone(),
    };
    let notified = Arc::new(AtomicUsize::new(0));
    let calls = notified.clone();
    let mut notify: Option<OnBgCompleteFn> = Some(Arc::new(move |value, _| {
        assert!(value.success);
        assert_eq!(value.output, "done");
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    let mut value = result();
    assert!(
        !super::persist_background_terminal(
            Some(store.as_ref()),
            "child",
            AgentStatus::Done,
            &mut value,
            Some(&route),
            &mut notify,
        )
        .await
    );
    let retry = notify.expect("the original delivery must be retained");
    assert!(retry(&value, BgTaskKind::Agent).is_err());
    assert_eq!(notified.load(Ordering::SeqCst), 0);
    assert!(store
        .mq_query(&target, MqFilter::default())
        .await
        .unwrap()
        .is_empty());
    tokio::task::spawn_blocking(move || retry(&value, BgTaskKind::Agent))
        .await
        .unwrap()
        .unwrap();
    let rows = store.mq_query(&target, MqFilter::default()).await.unwrap();
    assert_eq!(notified.load(Ordering::SeqCst), 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(store.finalized_message_ids(), [rows[0].id; 3]);
}
