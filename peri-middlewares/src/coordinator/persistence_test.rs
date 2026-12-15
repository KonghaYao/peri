//! 真实 Receive、模型工具派发、进程内 v5 Kanban 和完成提醒队列。
//! 只替代模型的决策，不手写工具回执、来源投影或执行摘要。
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use peri_acp_types::builtin_mcp::{BUILTIN_V5_CAPABILITIES_ENV, BUILTIN_V5_SERVER_NAME};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::tools::ToolExecutionStatus;
use peri_agent::agent::async_tasks::TaskManager;
use peri_agent::agent::react::{AgentOutput, Reasoning, ToolCall};
use peri_agent::agent::stages::{
    middleware_runner, receive, tool_dispatch, ReceiveInput, StageContext,
};
use peri_agent::messages::{BaseMessage, MessageContent};
use peri_agent::middleware::MiddlewareChain;
use peri_agent::session::{
    FrozenContext, MessageKind, MessagePolicy, MessageSource, QueuedMessage, QueuedPayload, Session,
};
use peri_agent::tools::BaseTool;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::CoordinatorMiddleware;
use crate::mcp::builtin::{context::BuiltinInstanceContext, runtime};
use crate::mcp::client::{self, McpServiceWrapper};
use crate::mcp::{
    ClientStatus, ConfigSource, McpCapabilityProfile, McpClientHandle, McpClientPool, McpToolBridge,
};
use crate::ExecuteExtraToolResolver;

const SESSION: &str = "coordinator-review";

struct Fixture {
    ctx: StageContext,
    _root: tempfile::TempDir,
    _pool: Arc<McpClientPool>,
    service: McpServiceWrapper,
    supervisor: runtime::BuiltinInstanceSupervisor,
}

impl Fixture {
    async fn open(builtin: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_string_lossy().into_owned();
        let server = BUILTIN_V5_SERVER_NAME;
        let context = BuiltinInstanceContext::new(cwd.clone())
            .with_workspace_root(root.path().to_path_buf())
            .with_workspace_resources(peri_mcp_workspace::WorkspaceResourcesInput::new());
        let env = HashMap::from([(
            BUILTIN_V5_CAPABILITIES_ENV.into(),
            "workspace,kanban".into(),
        )]);
        let (io, supervisor) =
            runtime::spawn_builtin_transport_with_context(server, &context, &env)
                .unwrap()
                .into_parts();
        let service = client::serve_client_auto(
            io,
            &McpCapabilityProfile::disabled(),
            Duration::from_secs(5),
        )
        .await
        .unwrap()
        .unwrap();
        let peer = service.peer().clone();
        let tools = peer.list_all_tools().await.unwrap();
        let board = tools
            .iter()
            .find(|tool| tool.name == "Kanban")
            .unwrap()
            .clone();
        // 对照组保留同名 server、工具和真实返回体，唯一差异是没有宿主的 builtin 身份。
        let handle = Arc::new(McpClientHandle {
            name: server.into(),
            call_gate: Default::default(),
            version: None,
            connected_at: None,
            protocol_version: None,
            cache_version: None,
            tools,
            resources: Vec::new(),
            peer: Some(peer),
            status: ClientStatus::Connected,
            oauth_status: Default::default(),
            source: builtin.then(|| ConfigSource::Builtin {
                instance: server.into(),
            }),
            url: None,
            skills_capable: false,
        });
        let pool = Arc::new(McpClientPool::new_empty());
        let manager: Arc<dyn peri_acp_types::tasks::TaskManager> = Arc::new(TaskManager::new());
        pool.bind_session_task_manager(SESSION, &manager);
        let tool: Arc<dyn BaseTool> = Arc::new(
            McpToolBridge::new(server, &board, handle)
                .with_system_direct()
                .with_output_store(&pool, Some(SESSION)),
        );
        let mode = Arc::new(CoordinatorMode::new(true));
        mode.set_active(true);
        let mut chain = MiddlewareChain::new();
        chain.add(Box::new(CoordinatorMiddleware::new(mode)));
        let session = Session::new(Arc::from(cwd), FrozenContext::builder().build(), None);
        let ctx = StageContext::builder(
            session.start_turn(),
            session.transcript(),
            session.queue().clone(),
        )
        .with_session_context(Arc::new(RwLock::new(HashMap::from([(
            "session_id".into(),
            SESSION.into(),
        )]))))
        .with_tools(Arc::new(RwLock::new(BTreeMap::from([(
            "Kanban".into(),
            tool,
        )]))))
        .with_tool_invocation_resolver(Arc::new(ExecuteExtraToolResolver::default()))
        .with_middleware_chain(Arc::new(chain))
        .with_idle_should_wait(Arc::new(|| false))
        .build();
        Self {
            ctx,
            _root: root,
            _pool: pool,
            service,
            supervisor,
        }
    }

    async fn close(mut self) {
        drop(self.ctx);
        let _ = self
            .service
            .close_with_timeout(Duration::from_millis(500))
            .await;
        let status = self
            .supervisor
            .close(runtime::BUILTIN_CONVERGE_TIMEOUT)
            .await;
        assert!(matches!(status.server, runtime::BuiltinServerExit::Quit(_)));
    }

    async fn user_input(&self, text: &str, first: bool) {
        self.ctx
            .session
            .queue
            .push_async(QueuedMessage::prompt(
                MessageSource::UserInput,
                BaseMessage::human(MessageContent::text(text)),
            ))
            .await;
        let received = receive::run_receive(ReceiveInput {
            context: self.ctx.clone(),
        })
        .await
        .unwrap();
        assert_eq!(received.input_message_ids.len(), 1);
        if first {
            // 首批 run_before_agent 也会调用 before_input。
            middleware_runner::run_before_agent(&self.ctx, &received.input_message_ids)
                .await
                .unwrap();
        } else {
            middleware_runner::run_before_input(&self.ctx, &received.input_message_ids)
                .await
                .unwrap();
        }
    }

    async fn write(&self, id: &str, input: Value) -> Value {
        self.ctx.session.turn.advance_step();
        let reasoning = Reasoning::with_tools("", vec![ToolCall::new(id, "Kanban", input)]);
        middleware_runner::run_after_model(&self.ctx, &reasoning)
            .await
            .unwrap();
        let outcome = tool_dispatch::dispatch_tools(
            &self.ctx,
            &reasoning,
            &self.ctx.runtime.tool_catalog.snapshot(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let [(call, result)] = outcome.results.as_slice() else {
            panic!("expected one Kanban result")
        };
        assert_eq!(call.id, id);
        assert!(!result.is_error, "{}", result.output);
        let body = match &result.execution {
            Some(evidence) => {
                assert_eq!(evidence.status, ToolExecutionStatus::Completed);
                result
                    .output
                    .strip_suffix(&format!("\n{}", evidence.render_summary()))
                    .expect("projected_text")
            }
            None => {
                assert!(self.ctx.runtime.tools.read()["Kanban"]
                    .builtin_mcp_instance()
                    .is_none());
                result.output.as_str()
            }
        };
        let receipt: Value = serde_json::from_str(body).unwrap();
        let task = &receipt["task"];
        assert_eq!(task["owner_session"], SESSION);
        assert_eq!(task["attempts"], 0);
        assert_eq!(task["blocked_by"], json!([]));
        assert_eq!(task["item_counts"]["total"], 1);
        assert_eq!(task["stale_dispatch"], false);
        assert_eq!(task["unverified_dispatch"], false);
        task.clone()
    }

    async fn pending(&self) -> Value {
        self.user_input("执行已确认的改动", true).await;
        let pending = self
            .write(
                "create",
                json!({
                    "action":"create_task", "title":"private-card-title", "acceptance":["测试通过"]
                }),
            )
            .await;
        assert_eq!(pending["status"], "pending");
        pending
    }

    async fn ready(&self) {
        let pending = self.pending().await;
        let ready = self.write("ready", json!({
            "action":"update_task", "task_id":pending["id"], "status":"ready", "expected_attempts":0
        })).await;
        assert_eq!(ready["id"], pending["id"]);
        assert_eq!(ready["status"], "ready");
    }

    async fn finish(&self, prior_block: Option<&str>) -> (Option<String>, Vec<QueuedMessage>) {
        let end = Reasoning::with_answer("", "已准备好任务");
        middleware_runner::run_after_model(&self.ctx, &end)
            .await
            .unwrap();
        let mut output = AgentOutput::new("已准备好任务", self.ctx.session.turn.current_step());
        output.block_continue = prior_block.map(str::to_owned);
        let result = middleware_runner::run_after_agent(&self.ctx, output)
            .await
            .unwrap();
        self.ctx.session.queue.await_pending_enqueues().await;
        (
            result.block_continue,
            self.ctx.session.queue.drain_all_async().await,
        )
    }

    async fn assert_quiet(&self) {
        let (block, messages) = self.finish(None).await;
        assert!(block.is_none());
        assert!(messages.is_empty());
    }
}

#[tokio::test]
async fn committed_ready_receipt_requests_one_review_in_this_execution_only() {
    let fixture = Fixture::open(true).await;
    fixture.ready().await;
    let (block, messages) = fixture.finish(None).await;
    assert_eq!(block.as_deref(), Some("coordinator_review"));
    let [message] = messages.as_slice() else {
        panic!("expected one reminder")
    };
    assert_eq!(message.kind, MessageKind::Defer);
    assert_eq!(message.source, MessageSource::SystemInjected);
    assert_eq!(
        message.policy,
        MessagePolicy::continue_current_run(fixture.ctx.session.turn.execution_binding())
    );
    let QueuedPayload::SystemReminder(reminder) = &message.payload else {
        panic!("expected a trusted reminder")
    };
    assert_eq!(reminder.as_reminder().kind, "review_ready");
    assert!(!reminder.as_reminder().body.contains("private-card-title"));
    // 已排空 MQ，重复完成回调也不能再次提醒。
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn detached_background_work_or_prior_block_consumes_the_review() {
    let mut fixture = Fixture::open(true).await;
    fixture.ready().await;
    fixture.ctx.async_ctx.background_activity = Some(Arc::new(|| true));
    fixture.assert_quiet().await;
    fixture.ctx.async_ctx.background_activity = None;
    fixture.assert_quiet().await;
    fixture.close().await;

    let fixture = Fixture::open(true).await;
    fixture.ready().await;
    let (block, messages) = fixture.finish(Some("goal_active")).await;
    assert_eq!(block.as_deref(), Some("goal_active"));
    assert!(messages.is_empty());
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn same_named_external_mcp_cannot_trigger_review() {
    let fixture = Fixture::open(false).await;
    fixture.ready().await;
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn user_input_in_the_same_execution_disarms_previous_ready_receipt() {
    let fixture = Fixture::open(true).await;
    fixture.ready().await;
    fixture.user_input("暂停执行", false).await;
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn pending_user_enqueue_wins_before_the_next_receive() {
    let fixture = Fixture::open(true).await;
    fixture.ready().await;
    let queue = fixture.ctx.session.queue.clone();
    let (entered, release) = queue.gate_next_enqueue();
    let message = QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("先等等")),
    );
    let id = message.id();
    let write = tokio::spawn(async move { queue.enqueue_sent(message).await });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("user enqueue must reach the commit gate")
        .unwrap();

    // 此时用户消息已受理，存储仍为空。直接 poll 完成钩子，不能靠测试夹具等待入队。
    {
        let finish =
            middleware_runner::run_after_agent(&fixture.ctx, AgentOutput::new("已就绪", 3));
        tokio::pin!(finish);
        assert!(futures::poll!(&mut finish).is_pending());
        release.send(()).unwrap();
        write.await.unwrap().unwrap();
        assert!(finish.await.unwrap().block_continue.is_none());
    }
    let queue = &fixture.ctx.session.queue;
    queue.await_pending_enqueues().await;
    assert_eq!(queue.len().await.unwrap(), 1);
    let received = receive::run_receive(ReceiveInput {
        context: fixture.ctx.clone(),
    })
    .await
    .unwrap();
    assert_eq!(received.input_message_ids, vec![id]);
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn unresolved_sibling_in_model_batch_disarms_committed_ready_receipt() {
    let fixture = Fixture::open(true).await;
    let pending = fixture.pending().await;
    fixture.ctx.session.turn.advance_step();
    let reasoning = Reasoning::with_tools(
        "",
        vec![
            ToolCall::new(
                "ready",
                "Kanban",
                json!({
                    "action":"update_task", "task_id":pending["id"], "status":"ready", "expected_attempts":0
                }),
            ),
            ToolCall::new("unknown", "NoSuchTool", json!({})),
        ],
    );
    middleware_runner::run_after_model(&fixture.ctx, &reasoning)
        .await
        .unwrap();
    let outcome = tool_dispatch::dispatch_tools(
        &fixture.ctx,
        &reasoning,
        &fixture.ctx.runtime.tool_catalog.snapshot(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let [(ready, success), (unknown, error)] = outcome.results.as_slice() else {
        panic!("expected a committed update and a resolution error")
    };
    assert_eq!(ready.id, "ready");
    assert!(!success.is_error, "{}", success.output);
    assert_eq!(unknown.id, "unknown");
    assert!(error.is_error);
    assert!(error.execution.is_none());
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn ready_with_preexisting_dispatch_ids_is_not_a_fresh_candidate() {
    let fixture = Fixture::open(true).await;
    let pending = fixture.pending().await;
    let task = fixture
        .write(
            "ready-bound",
            json!({
                "action":"update_task", "task_id":pending["id"], "status":"ready",
                "expected_attempts":0, "executor_task_id":"bg-x", "child_thread_id":"child-x"
            }),
        )
        .await;
    assert_eq!(task["status"], "ready");
    assert_eq!(task["executor_task_id"], "bg-x");
    assert_eq!(task["child_thread_id"], "child-x");
    fixture.assert_quiet().await;
    fixture.close().await;
}

#[tokio::test]
async fn filtered_model_reply_disarms_review_before_agent_output_loses_stop_reason() {
    let fixture = Fixture::open(true).await;
    fixture.ready().await;
    let mut rejected = Reasoning::with_answer("", "请求未完成");
    rejected.stop_reason = peri_model::StopReason::Other {
        value: "content_filter".into(),
    };
    middleware_runner::run_after_model(&fixture.ctx, &rejected)
        .await
        .unwrap();
    let output = AgentOutput::new("请求未完成", fixture.ctx.session.turn.current_step());
    let result = middleware_runner::run_after_agent(&fixture.ctx, output)
        .await
        .unwrap();
    assert!(result.block_continue.is_none());
    fixture.ctx.session.queue.await_pending_enqueues().await;
    assert!(fixture.ctx.session.queue.drain_all_async().await.is_empty());
    fixture.close().await;
}
