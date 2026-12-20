//! 去除 `board:` run_id 前缀特判后的 profile 执行回归。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::tools::{BaseTool, ToolContext};
use peri_acp_types::workflow::{AgentExecutor, AgentRunResult};
use serde_json::json;

use crate::agent::profile::{OutputMode, ProtocolTools};
use crate::agent::workflow::agent::settlement_tests::params;
use crate::agent::workflow::agent::settlement_tests::workflow_context;
use crate::agent::workflow::agent::settlement_tests::CWD;
use crate::agent::workflow::agent::settlement_tests::PARENT;

fn first_user_text(requests: &Mutex<Vec<peri_model::ModelRequest>>) -> String {
    let requests = requests
        .lock()
        .expect("self requests mutex must remain unpoisoned throughout the test");
    let request = requests.first().expect("model must receive a request");
    request
        .messages
        .iter()
        .find_map(|message| match message {
            peri_model::ModelMessage::User { content } => Some(
                content
                    .iter()
                    .filter_map(|block| match block {
                        peri_model::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

struct PromptCapturingModel {
    requests: Mutex<Vec<peri_model::ModelRequest>>,
    reply: String,
}

impl PromptCapturingModel {
    fn new(reply: impl Into<String>) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            reply: reply.into(),
        }
    }
}

#[async_trait::async_trait]
impl peri_model::Model for PromptCapturingModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .push(request);
        let response = peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text(self.reply.clone()),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(peri_model::ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

struct ProtocolTool {
    name: &'static str,
    fail: bool,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl BaseTool for ProtocolTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "fixture protocol tool"
    }
    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }
    fn is_direct(&self) -> bool {
        true
    }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err(std::io::Error::other("fixture protocol failure").into())
        } else {
            Ok("{\"accepted\":true}".into())
        }
    }
}

struct SubmitThenReplyModel {
    requests: Mutex<Vec<peri_model::ModelRequest>>,
    tool_name: &'static str,
}

impl SubmitThenReplyModel {
    fn new(tool_name: &'static str) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            tool_name,
        }
    }
}

#[async_trait::async_trait]
impl peri_model::Model for SubmitThenReplyModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        let saw_result = request
            .messages
            .iter()
            .any(|message| matches!(message, peri_model::ModelMessage::ToolResult { .. }));
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .push(request);
        let (message, stop) = if saw_result {
            (
                peri_model::ModelMessage::assistant_text("raw final answer"),
                peri_model::StopReason::EndTurn,
            )
        } else {
            (
                peri_model::ModelMessage::assistant(
                    Vec::new(),
                    vec![peri_model::ToolCall::new(
                        "call-1",
                        self.tool_name,
                        peri_model::JsonObject::from_value(serde_json::json!({
                            "id": "status-1",
                            "text": "evidence"
                        }))?,
                    )],
                ),
                peri_model::StopReason::ToolUse,
            )
        };
        let response = peri_model::ModelResponse::try_new(message, stop, None, None)?;
        Ok(peri_model::ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

#[tokio::test]
async fn workflow_profile_ignores_board_run_id_prefix() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let model = Arc::new(PromptCapturingModel::new(
        "<workflow-result>{\"status\":\"done\"}</workflow-result>",
    ));
    let ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::clone(&model) as Arc<dyn peri_model::Model>,
    );
    let mut run = params();
    run.run_id = "board:claim-1".into();

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(run)
        .await;
    let AgentRunResult::Ok { output, .. } = result else {
        panic!("workflow profile must not admit a board-like run id as Board: {result:?}");
    };
    assert_eq!(output, json!("{\"status\":\"done\"}"));
    let prompt = first_user_text(&model.requests);
    assert!(
        prompt.starts_with("task\n\nWorkflow handoff protocol:"),
        "workflow profile wraps the prompt in the envelope: {prompt}"
    );
    assert!(prompt.contains("<workflow-result>"), "{prompt}");
}

#[tokio::test]
async fn raw_profile_ignores_non_board_run_id() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let reply = "<workflow-result>{\"status\":\"done\"}</workflow-result>";
    let model = Arc::new(PromptCapturingModel::new(reply));
    let mut ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::clone(&model) as Arc<dyn peri_model::Model>,
    );
    ctx.profile.output = OutputMode::Raw;

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(params())
        .await;
    let AgentRunResult::Ok { output, .. } = result else {
        panic!("raw profile run must succeed: {result:?}");
    };
    assert_eq!(output, json!(reply));
    assert_eq!(first_user_text(&model.requests), "task");
}

#[tokio::test]
async fn named_protocol_tool_stops_on_successful_submit() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let model = Arc::new(SubmitThenReplyModel::new("SubmitReport"));
    let mut ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::clone(&model) as Arc<dyn peri_model::Model>,
    );
    ctx.profile.output = OutputMode::Raw;
    ctx.profile.protocol_tools = ProtocolTools {
        terminating: crate::agent::profile::TerminatingTools::Named(vec!["SubmitReport".into()]),
        ..Default::default()
    };
    let calls = Arc::new(AtomicUsize::new(0));

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(
            params(),
            vec![Box::new(ProtocolTool {
                name: "SubmitReport",
                fail: false,
                calls: Arc::clone(&calls),
            })],
        )
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        model
            .requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .len(),
        1,
        "successful SubmitReport must stop before another Reason"
    );
    assert_eq!(first_user_text(&model.requests), "task");
}

#[tokio::test]
async fn failed_report_submission_keeps_running() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let model = Arc::new(SubmitThenReplyModel::new("SubmitReport"));
    let mut ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::clone(&model) as Arc<dyn peri_model::Model>,
    );
    ctx.profile.output = OutputMode::Raw;
    ctx.profile.protocol_tools = ProtocolTools {
        terminating: crate::agent::profile::TerminatingTools::Named(vec!["SubmitReport".into()]),
        ..Default::default()
    };
    let calls = Arc::new(AtomicUsize::new(0));

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(
            params(),
            vec![Box::new(ProtocolTool {
                name: "SubmitReport",
                fail: true,
                calls: Arc::clone(&calls),
            })],
        )
        .await;
    let AgentRunResult::Ok { output, .. } = result else {
        panic!("failed SubmitReport must let the run finish: {result:?}");
    };
    assert_eq!(output, json!("raw final answer"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        model
            .requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .len(),
        2,
        "failed SubmitReport must not stop the run"
    );
}

#[tokio::test]
async fn board_thread_reply_does_not_replace_the_raw_final_answer() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let model = Arc::new(SubmitThenReplyModel::new("mcp__board__reply"));
    let mut ctx = workflow_context(
        CWD.into(),
        resources as Arc<dyn SessionResources>,
        Arc::clone(&model) as Arc<dyn peri_model::Model>,
    );
    ctx.profile.output = OutputMode::Raw;
    ctx.profile.protocol_tools.terminating =
        crate::agent::profile::TerminatingTools::Named(Vec::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(
            params(),
            vec![Box::new(ProtocolTool {
                name: "mcp__board__reply",
                fail: false,
                calls: Arc::clone(&calls),
            })],
        )
        .await;
    let AgentRunResult::Ok { output, .. } = result else {
        panic!("reply interrupted the worker: {result:?}");
    };
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(output, json!("raw final answer"));
}
