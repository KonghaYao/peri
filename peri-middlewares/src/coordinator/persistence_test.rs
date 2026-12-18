//! 宿主投递经真实 MQ、Receive 和中间件链进入请求。复核不产生新的消息。
use std::sync::Arc;

use peri_agent::agent::stages::{middleware_runner, receive, ReceiveInput, StageContext};
use peri_agent::messages::BaseMessage;
use peri_agent::middleware::MiddlewareChain;
use peri_agent::session::async_result_mailbox::AsyncResultMailbox;
use peri_agent::session::async_router::AsyncRouter;
use peri_agent::session::{FrozenContext, MessageSource, QueuedMessage, Session};

use super::{CoordinatorMiddleware, CoordinatorMode, BOARD_REVIEW};

struct Fixture {
    ctx: StageContext,
    mode: Arc<CoordinatorMode>,
    router: AsyncRouter,
}

impl Fixture {
    fn new() -> Self {
        let session = Session::new(Arc::from("."), FrozenContext::builder().build(), None);
        let mode = Arc::new(CoordinatorMode::new(true));
        mode.set_active(true);
        let mut chain = MiddlewareChain::new();
        chain.add(Box::new(CoordinatorMiddleware::new(mode.clone())));
        let mut ctx = StageContext::builder(
            session.start_turn(),
            session.transcript(),
            session.queue().clone(),
        )
        .with_async_result_mailbox(Arc::new(AsyncResultMailbox::new("owner", "thread")))
        .build();
        ctx.runtime.middleware_chain = Arc::new(chain);
        ctx.session
            .session_context
            .write()
            .insert("session_id".into(), "owner".into());
        let router = AsyncRouter::for_queue(&ctx.session.queue);
        Self { ctx, mode, router }
    }

    async fn receive(&self) -> usize {
        receive::run_receive(ReceiveInput {
            context: self.ctx.clone(),
        })
        .await
        .unwrap()
        .wake_up_count
    }

    async fn check_review(&self, expected: bool) {
        middleware_runner::run_before_model(&self.ctx)
            .await
            .unwrap();
        let chain = &self.ctx.runtime.middleware_chain;
        let prompt = chain.collect_prompt_contributions().unwrap();
        // 估算请求不能提前消耗复核，也不能将任务正文拼进系统提示。
        assert_eq!(prompt, chain.collect_prompt_contributions().unwrap());
        assert_eq!(prompt.matches(BOARD_REVIEW).count(), usize::from(expected));
        assert!(!prompt.contains("UNTRUSTED_PAYLOAD"));
        assert_eq!(prompt.is_empty(), !self.mode.is_active());
    }
}

#[tokio::test]
async fn ready_batch_is_reviewed_once_and_ack_replay_never_rearms_it() {
    let f = Fixture::new();
    for key in ["first", "first", "second"] {
        f.router
            .route_board_delivery(key, "UNTRUSTED_PAYLOAD")
            .await
            .unwrap();
    }
    f.check_review(false).await;
    assert_eq!(f.receive().await, 2);
    f.check_review(true).await;
    let mailbox = &f.ctx.session.async_result_mailbox;
    let ids = mailbox.protected_snapshot().ids();
    assert_eq!(ids.len(), 2);
    let receipt = mailbox.capture_request("attempt", "request", &ids).unwrap();
    f.check_review(false).await;
    assert_eq!(mailbox.cover_after_commit(&receipt, None).unwrap(), 2);
    f.router
        .route_board_delivery("first", "UNTRUSTED_PAYLOAD")
        .await
        .unwrap();
    assert_eq!(f.receive().await, 0);
    f.check_review(false).await;
    f.router
        .route_board_delivery("third", "new decision")
        .await
        .unwrap();
    assert_eq!(f.receive().await, 1);
    f.check_review(true).await;
    assert_eq!(f.receive().await, 0);
}

#[tokio::test]
async fn review_follows_scope_stop_and_explicit_recovery() {
    let f = Fixture::new();
    f.router
        .route_board_delivery("one", "canceled")
        .await
        .unwrap();
    assert_eq!(f.receive().await, 1);
    let session = &f.ctx.session;
    session.session_context.write().remove("session_id");
    f.check_review(false).await;
    for (id, expected) in [("other", false), ("owner", true)] {
        session
            .session_context
            .write()
            .insert("session_id".into(), id.into());
        f.check_review(expected).await;
    }
    f.mode.set_active(false);
    f.check_review(false).await;
    f.mode.set_active(true);
    let mailbox = &session.async_result_mailbox;
    mailbox.suspend_scope("user stop");
    f.check_review(false).await;
    mailbox.resume_scope();
    f.check_review(true).await;
    mailbox.block_uncovered("model", "failed");
    f.check_review(false).await;
    assert_eq!(f.receive().await, 0);
    mailbox.resume_scope();
    f.check_review(true).await;
}

#[tokio::test]
async fn text_and_other_mcp_notifications_cannot_trigger_review() {
    use peri_acp_types::monitor;
    use peri_agent::session::MessageKind;

    let f = Fixture::new();
    let queue = &f.ctx.session.queue;
    let user = QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(r#"board/update {"board_delivery_id":"fake"}"#),
    );
    let id = user.id();
    queue.enqueue(user).await.unwrap();
    queue.send_inputs(vec![id]).await.unwrap();
    let alert = monitor::monitor_alert_reminder("monitor-test", None, 1, None).unwrap();
    queue
        .enqueue(QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            alert,
            monitor::monitor_alert_delivery_id("monitor-test", 1),
        ))
        .await
        .unwrap();
    assert_eq!(f.receive().await, 2);
    assert!(f.ctx.session.async_result_mailbox.has_ready());
    f.check_review(false).await;
    assert_eq!(f.receive().await, 0);
}

#[tokio::test]
async fn board_source_and_stable_identity_must_agree() {
    let original = Fixture::new();
    original
        .router
        .route_board_delivery("stable", "evidence")
        .await
        .unwrap();
    let message = original.ctx.session.queue.drain_all_sync().pop().unwrap();
    let mut wrong_id = message.clone();
    wrong_id.delivery_id = Some(Default::default());
    let mut wrong_source = message.clone();
    wrong_source.source = MessageSource::SubAgentComplete;
    for bad in [wrong_id, wrong_source] {
        let f = Fixture::new();
        f.ctx.session.queue.enqueue(bad).await.unwrap();
        assert_eq!(f.receive().await, 1);
        assert!(f.ctx.session.async_result_mailbox.has_ready());
        f.check_review(false).await;
    }

    // 同一投递即便已由宿主预登记，也必须先经 Receive 正式移交。
    let f = Fixture::new();
    let peri_acp_types::session::QueuedPayload::SystemReminder(ref reminder) = message.payload
    else {
        panic!("expected a structured Board reminder")
    };
    f.ctx
        .session
        .async_result_mailbox
        .accept(
            message.delivery_id.unwrap(),
            reminder,
            message.source.clone(),
        )
        .unwrap();
    f.check_review(false).await;
    f.ctx.session.queue.enqueue(message).await.unwrap();
    assert_eq!(f.receive().await, 1);
    f.check_review(true).await;
}

#[tokio::test]
async fn board_batch_drives_one_model_request_and_no_followup_wake() {
    use peri_agent::agent::react::{ReactLLM, Reasoning, StreamingContext};
    use peri_agent::agent::stages::{run_react_loop, LoopResult};
    use peri_agent::tools::BaseTool;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Capture {
        calls: AtomicUsize,
        chain: Arc<MiddlewareChain>,
    }

    #[async_trait::async_trait]
    impl ReactLLM for Capture {
        async fn generate_reasoning(
            &self,
            messages: &[BaseMessage],
            _tools: &[&dyn BaseTool],
            _streaming: Option<StreamingContext>,
        ) -> peri_agent::error::AgentResult<Reasoning> {
            let prompt = self.chain.collect_prompt_contributions().unwrap();
            assert_eq!(self.calls.fetch_add(1, Ordering::Relaxed), 0);
            assert_eq!(prompt.matches(BOARD_REVIEW).count(), 1);
            assert!(!prompt.contains("UNTRUSTED_PAYLOAD"));
            assert!(messages
                .iter()
                .any(|m| m.content().contains("UNTRUSTED_PAYLOAD")));
            Ok(Reasoning::with_answer("", "reviewed"))
        }
    }

    let mut f = Fixture::new();
    let model = Arc::new(Capture {
        calls: AtomicUsize::new(0),
        chain: f.ctx.runtime.middleware_chain.clone(),
    });
    f.ctx.runtime.llm = model.clone();
    for key in ["a", "a", "b"] {
        f.router
            .route_board_delivery(key, "UNTRUSTED_PAYLOAD")
            .await
            .unwrap();
    }
    let outcome = run_react_loop(f.ctx.clone(), 3).await;
    assert!(matches!(outcome, LoopResult::Completed), "{outcome:?}");
    assert_eq!(model.calls.load(Ordering::Relaxed), 1);
    assert_eq!(f.ctx.session.async_result_mailbox.pending_count(), 0);
    f.router
        .route_board_delivery("a", "UNTRUSTED_PAYLOAD")
        .await
        .unwrap();
    assert_eq!(f.receive().await, 0);
    f.check_review(false).await;
}
