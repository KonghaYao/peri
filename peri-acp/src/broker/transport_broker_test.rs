//! Tests for `broker/transport_broker.rs` 提取的 elicitation 纯函数
//! （`build_elicitation_params` / `parse_elicitation_response`）。
//!
//! TUI/notify（mpsc）与 stdio 两路共用同一 `AcpTransportBroker` 及这两处
//! 逻辑（行为零变化复用面），纯函数单测直接锁住 schema 构造
//! （单选 oneOf / 多选 array+items.anyOf / 自由文本 + option description 注入）
//! 与响应解析语义（accept/decline/cancel/未知 action/解析失败兜底）。

use peri_acp_types::interaction::{
    InteractionFailure, InteractionResponse, QuestionItem, QuestionOption, UnansweredCause,
};
use serde_json::json;

use crate::broker::transport_broker::AcpTransportBroker;
use agent_client_protocol_schema::v2::SessionId;
use peri_acp_types::interaction::ApprovalDecision;
use peri_acp_types::interaction::ApprovalItem;
use peri_acp_types::interaction::InteractionContext;
use peri_acp_types::interaction::TrustedInteractionOwner;
use peri_acp_types::interaction::UserInteractionBroker;
use std::sync::Arc;
use std::time::Duration;

/// 测试用 session-owned 交互门：与生产同语义（session 持有、broker 借用）。
fn interaction_gate() -> Arc<tokio::sync::Mutex<()>> {
    Arc::new(tokio::sync::Mutex::new(()))
}

/// 测试用可信归属（模型 turn owner）——本文件只验证 endpoint 行为，
/// 归属值不参与裁决。
fn owner() -> TrustedInteractionOwner {
    TrustedInteractionOwner::model(
        "s1",
        peri_acp_types::session::ExecutionBinding {
            turn_id: peri_acp_types::session::TurnId::new(),
            attempt_id: peri_acp_types::identity::AttemptId::new(),
        },
    )
}

/// 三形态问题集（与 stdio 双端测试同构）：单选 / 多选 / 自由文本。
fn sample_questions() -> Vec<QuestionItem> {
    vec![
        QuestionItem {
            id: "choice".into(),
            question: "选择部署环境？".into(),
            header: "部署环境".into(),
            options: vec![
                QuestionOption {
                    label: "生产".into(),
                    description: Some("生产环境".into()),
                },
                QuestionOption {
                    label: "测试".into(),
                    description: None,
                },
            ],
            multi_select: false,
        },
        QuestionItem {
            id: "multi".into(),
            question: "选择功能？".into(),
            header: "功能".into(),
            options: vec![
                QuestionOption {
                    label: "a".into(),
                    description: Some("desc-a".into()),
                },
                QuestionOption {
                    label: "b".into(),
                    description: None,
                },
            ],
            multi_select: true,
        },
        QuestionItem {
            id: "text".into(),
            question: "补充说明？".into(),
            header: "补充".into(),
            options: vec![],
            multi_select: false,
        },
    ]
}

#[path = "transport_broker_response_test.rs"]
mod response;

// ─── AcpTransportBroker 行为：ApprovalMode / timeout（mock transport） ───

use std::future::Future;
use std::sync::Mutex;
use std::task::Poll;

use crate::transport::types::AcpError;
use crate::transport::RequestTransport;
use tokio::sync::{mpsc, oneshot, Semaphore};

/// Mock `RequestTransport`：记录调用；`Behavior::Respond` 回固定响应，
/// `Behavior::Pending` 永不完成（模拟客户端不响应）。
struct MockTransport {
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    behavior: Behavior,
}

enum Behavior {
    Respond(serde_json::Value),
    Pending,
}

#[async_trait::async_trait]
impl RequestTransport for MockTransport {
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, AcpError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        match &self.behavior {
            Behavior::Respond(v) => Ok(v.clone()),
            Behavior::Pending => std::future::pending().await,
        }
    }
}

fn approval_context() -> InteractionContext {
    InteractionContext::Approval {
        items: vec![ApprovalItem {
            tool_call_id: "call_1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command": "ls"}),
            mcp_origin: None,
        }],
    }
}

fn approval_context_with_items(count: usize) -> InteractionContext {
    InteractionContext::Approval {
        items: (0..count)
            .map(|index| ApprovalItem {
                tool_call_id: format!("call_{index}"),
                tool_name: "Bash".into(),
                tool_input: json!({"command": format!("echo {index}")}),
                mcp_origin: None,
            })
            .collect(),
    }
}

fn questions_context() -> InteractionContext {
    InteractionContext::Questions {
        requests: sample_questions(),
    }
}

/// 可因果控制 transport 入口和完成时机的 broker gate 测试夹具。
///
/// 每次请求进入后立刻记录并通知观察端，再消耗一个显式 release permit；
/// `forget` 保证完成的请求不会把 permit 自动归还给下一请求。
struct CausalTransport {
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    entered_tx: mpsc::UnboundedSender<String>,
    releases: Arc<Semaphore>,
}

#[async_trait::async_trait]
impl RequestTransport for CausalTransport {
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, AcpError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        let _ = self.entered_tx.send(method.to_string());

        self.releases
            .clone()
            .acquire_owned()
            .await
            .expect("causal transport release semaphore must remain open")
            .forget();

        match method {
            "session/request_permission" => Ok(json!({
                "outcome": { "outcome": "selected", "optionId": "allow_once" }
            })),
            "elicitation/create" => Ok(json!({ "action": "accept", "content": {} })),
            other => panic!("unexpected causal transport method: {other}"),
        }
    }
}

struct CausalFixture {
    transport: Arc<CausalTransport>,
    entered_rx: mpsc::UnboundedReceiver<String>,
    calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    releases: Arc<Semaphore>,
}

fn causal_fixture() -> CausalFixture {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let releases = Arc::new(Semaphore::new(0));
    let (entered_tx, entered_rx) = mpsc::unbounded_channel();
    let transport = Arc::new(CausalTransport {
        calls: Arc::clone(&calls),
        entered_tx,
        releases: Arc::clone(&releases),
    });
    CausalFixture {
        transport,
        entered_rx,
        calls,
        releases,
    }
}

async fn next_entered(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("transport entry must not hang")
        .expect("causal transport observation channel must remain open")
}

/// Poll a nested broker request once and mark only after that poll returned Pending.
async fn request_with_first_pending_marker(
    broker: Arc<dyn UserInteractionBroker>,
    context: InteractionContext,
    marker: oneshot::Sender<()>,
) -> InteractionResponse {
    let request = broker.request(owner(), context);
    tokio::pin!(request);
    let mut marker = Some(marker);
    std::future::poll_fn(|cx| match request.as_mut().poll(cx) {
        Poll::Pending => {
            if let Some(marker) = marker.take() {
                let _ = marker.send(());
            }
            Poll::Pending
        }
        Poll::Ready(response) => Poll::Ready(response),
    })
    .await
}

#[tokio::test]
async fn test_interaction_gate_serializes_whole_approval_before_questions() {
    let CausalFixture {
        transport,
        mut entered_rx,
        calls,
        releases,
        ..
    } = causal_fixture();
    let broker = Arc::new(AcpTransportBroker::new(
        transport,
        SessionId::new("s1"),
        interaction_gate(),
    ));

    let first = tokio::spawn({
        let broker = Arc::clone(&broker);
        async move {
            broker
                .request(owner(), approval_context_with_items(2))
                .await
        }
    });
    assert_eq!(
        next_entered(&mut entered_rx).await,
        "session/request_permission"
    );

    let (pending_tx, pending_rx) = oneshot::channel();
    let second = tokio::spawn(request_with_first_pending_marker(
        broker.clone(),
        questions_context(),
        pending_tx,
    ));
    pending_rx
        .await
        .expect("second request must report its first Pending poll");
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "Questions must not enter transport while the whole Approval context owns the gate"
    );

    releases.add_permits(1);
    assert_eq!(
        next_entered(&mut entered_rx).await,
        "session/request_permission"
    );
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|(method, _)| method.as_str())
            .collect::<Vec<_>>(),
        vec!["session/request_permission", "session/request_permission"]
    );

    releases.add_permits(1);
    let InteractionResponse::Decisions(decisions) = first.await.unwrap() else {
        panic!("first approval must return Decisions");
    };
    assert_eq!(decisions.len(), 2);

    assert_eq!(next_entered(&mut entered_rx).await, "elicitation/create");
    releases.add_permits(1);
    assert!(matches!(
        second.await.unwrap(),
        InteractionResponse::Answers(_)
    ));
}

#[tokio::test]
async fn test_interaction_gate_cancelled_waiter_does_not_block_third_request() {
    let CausalFixture {
        transport,
        mut entered_rx,
        calls,
        releases,
        ..
    } = causal_fixture();
    let broker = Arc::new(AcpTransportBroker::new(
        transport,
        SessionId::new("s1"),
        interaction_gate(),
    ));

    let first = tokio::spawn({
        let broker = Arc::clone(&broker);
        async move { broker.request(owner(), approval_context()).await }
    });
    assert_eq!(
        next_entered(&mut entered_rx).await,
        "session/request_permission"
    );

    let (pending_tx, pending_rx) = oneshot::channel();
    let second = tokio::spawn(request_with_first_pending_marker(
        broker.clone(),
        questions_context(),
        pending_tx,
    ));
    pending_rx
        .await
        .expect("second request must report its first Pending poll");
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "queued waiter must not enter transport before the active interaction settles"
    );

    second.abort();
    let error = second.await.expect_err("aborted waiter must be cancelled");
    assert!(error.is_cancelled());

    releases.add_permits(1);
    assert!(matches!(
        first.await.unwrap(),
        InteractionResponse::Decisions(_)
    ));

    let third = tokio::spawn({
        let broker = Arc::clone(&broker);
        async move { broker.request(owner(), questions_context()).await }
    });
    assert_eq!(next_entered(&mut entered_rx).await, "elicitation/create");
    releases.add_permits(1);
    assert!(matches!(
        third.await.unwrap(),
        InteractionResponse::Answers(_)
    ));
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|(method, _)| method.as_str())
            .collect::<Vec<_>>(),
        vec!["session/request_permission", "elicitation/create"]
    );
}

#[path = "transport_broker_session_gate_test.rs"]
mod session_gate;

#[tokio::test]
async fn test_auto_approve_bypasses_busy_transport_gate() {
    let CausalFixture {
        transport,
        mut entered_rx,
        calls,
        releases,
        ..
    } = causal_fixture();
    let broker = Arc::new(
        AcpTransportBroker::new(transport, SessionId::new("s1"), interaction_gate())
            .with_auto_approve(),
    );

    let questions = tokio::spawn({
        let broker = Arc::clone(&broker);
        async move { broker.request(owner(), questions_context()).await }
    });
    assert_eq!(next_entered(&mut entered_rx).await, "elicitation/create");

    let approval = broker.request(owner(), approval_context_with_items(2));
    tokio::pin!(approval);
    let first_poll = std::future::poll_fn(|cx| Poll::Ready(approval.as_mut().poll(cx))).await;
    let Poll::Ready(InteractionResponse::Decisions(decisions)) = first_poll else {
        panic!("AutoApprove must be Ready on its first poll while the transport gate is busy");
    };
    assert_eq!(decisions.len(), 2);
    assert!(decisions
        .iter()
        .all(|decision| matches!(decision, ApprovalDecision::Approve { source: None })));
    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "AutoApprove must not emit a transport request"
    );

    releases.add_permits(1);
    assert!(matches!(
        questions.await.unwrap(),
        InteractionResponse::Answers(_)
    ));
}

#[tokio::test]
async fn test_approval_mode_auto_approve_never_calls_transport() {
    // stdio 装配（with_auto_approve）：全部 Approve 且零 transport 调用。
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        behavior: Behavior::Pending,
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    )
    .with_auto_approve();
    let resp = broker.request(owner(), approval_context()).await;
    let InteractionResponse::Decisions(decisions) = resp else {
        panic!("auto-approve 应返回 Decisions: {resp:?}");
    };
    assert_eq!(decisions.len(), 1);
    assert!(
        matches!(decisions[0], ApprovalDecision::Approve { source: None }),
        "auto-approve 应为 Approve: {:?}",
        decisions[0]
    );
    assert!(
        calls.lock().unwrap().is_empty(),
        "auto-approve 不应发起任何 transport 请求"
    );
}

#[tokio::test]
async fn test_approval_mode_forward_sends_request_permission() {
    // mpsc/TUI 默认装配（Forward）：经 request_permission 转发，accept → Approve。
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        // ACP schema 真实 wire 格式（见 peri-tui hitl_response.rs 协议注释）。
        behavior: Behavior::Respond(json!({
            "outcome": { "outcome": "selected", "optionId": "allow_once" }
        })),
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    );
    let resp = broker.request(owner(), approval_context()).await;
    let InteractionResponse::Decisions(decisions) = resp else {
        panic!("forward 应返回 Decisions: {resp:?}");
    };
    assert!(matches!(decisions[0], ApprovalDecision::Approve { .. }));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "session/request_permission");
    let request = &calls[0].1;
    assert_eq!(request["sessionId"], "s1");
    assert_eq!(request["title"], "Bash");
    assert!(request.get("toolCall").is_none());
    assert_eq!(request["subject"]["type"], "tool_call");
    let tool = &request["subject"]["toolCall"];
    assert_eq!(tool["toolCallId"], "call_1");
    assert_eq!(tool["name"], "Bash");
    assert_eq!(tool["status"], "pending");
    assert_eq!(tool["rawInput"], json!({"command": "ls"}));
}

#[tokio::test]
async fn test_questions_timeout_returns_timeout_failure() {
    // 客户端存活但不响应：超时是通道失败，不是 Rejected（用户拒绝）或空答案。
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        behavior: Behavior::Pending,
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    )
    .with_timeout(Some(Duration::from_millis(50)));
    let resp = broker
        .request(
            owner(),
            InteractionContext::Questions {
                requests: sample_questions(),
            },
        )
        .await;
    assert!(
        matches!(
            resp,
            InteractionResponse::Failed {
                failure: InteractionFailure::Timeout
            }
        ),
        "超时必须显式失败: {resp:?}"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "elicitation/create");
}

/// 提问链路（不只纯函数）：客户端回裸 `cancel` 时 broker 必须按明确拒绝结算，
/// 不得产生空 `Answers`。
#[tokio::test]
async fn test_questions_bare_cancel_returns_rejected() {
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        behavior: Behavior::Respond(json!({ "action": "cancel" })),
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    );
    let resp = broker.request(owner(), questions_context()).await;
    assert!(
        matches!(resp, InteractionResponse::Rejected),
        "裸 cancel 必须按明确拒绝结算: {resp:?}"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "elicitation/create");
}

/// `decline` 仍是明确拒绝（与裸 cancel 同结果，但由不同 wire 动作触发）。
#[tokio::test]
async fn test_questions_decline_returns_rejected() {
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        behavior: Behavior::Respond(json!({ "action": "decline" })),
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    );
    let resp = broker.request(owner(), questions_context()).await;
    assert!(
        matches!(resp, InteractionResponse::Rejected),
        "decline 必须保持 Rejected: {resp:?}"
    );
}

/// 带 `_meta` 的 cancel（`-p` 非交互声明）仍走 `Unanswered`，不得升级为拒绝。
#[tokio::test]
async fn test_questions_cancel_with_unanswered_meta_returns_unanswered() {
    let calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> = Arc::new(Mutex::new(vec![]));
    let transport = MockTransport {
        calls: Arc::clone(&calls),
        behavior: Behavior::Respond(json!({
            "action": "cancel",
            "_meta": { "peri.elicitationUnanswered": "non_interactive_client" }
        })),
    };
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    );
    let resp = broker.request(owner(), questions_context()).await;
    assert!(
        matches!(
            resp,
            InteractionResponse::Unanswered {
                cause: UnansweredCause::NonInteractiveClient
            }
        ),
        "带声明的 cancel 必须保持 Unanswered: {resp:?}"
    );
}

#[tokio::test]
async fn test_questions_timeout_notifies_client_cancel_request() {
    // 回归：超时放弃 elicitation 后必须通知客户端撤销，否则 TUI 面板会永久
    // pending，后续输入无法作为普通 prompt 发出。
    use crate::transport::mpsc as mpsc_functions;
    use crate::transport::types::{IncomingMessage, RequestId};
    use crate::transport::{AcpRequestBridge, AcpTransport};

    let (client, server) = mpsc_functions::mpsc_transport_pair();
    let broker = AcpTransportBroker::new(
        Arc::new(AcpRequestBridge(Arc::new(server))),
        SessionId::new("s1"),
        interaction_gate(),
    )
    .with_timeout(Some(Duration::from_millis(50)));
    let resp = broker
        .request(
            owner(),
            InteractionContext::Questions {
                requests: sample_questions(),
            },
        )
        .await;
    assert!(matches!(
        resp,
        InteractionResponse::Failed {
            failure: InteractionFailure::Timeout
        }
    ));

    let IncomingMessage::Request { id, method, .. } = client.recv().await.unwrap() else {
        panic!("expected elicitation request");
    };
    assert_eq!(method, "elicitation/create");
    let message = tokio::time::timeout(Duration::from_secs(1), client.recv())
        .await
        .expect("超时后必须送达取消通知")
        .unwrap();
    let IncomingMessage::Notification { method, params } = message else {
        panic!("expected cancel notification");
    };
    assert_eq!(method, "$/cancel_request");
    assert_eq!(
        serde_json::from_value::<RequestId>(params["requestId"].clone()).unwrap(),
        id
    );
}

/// 固定错误码的 transport：返回指定 `AcpError`（模拟网关能力缺失/断连）。
struct ErrorTransport {
    code: i64,
    message: &'static str,
}

#[async_trait::async_trait]
impl RequestTransport for ErrorTransport {
    async fn send_request(
        &self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, AcpError> {
        assert_eq!(method, "elicitation/create");
        Err(AcpError::new(self.code, self.message))
    }
}

async fn question_response_with_error(transport: ErrorTransport) -> InteractionResponse {
    let broker = AcpTransportBroker::new(
        Arc::new(transport),
        SessionId::new("s1"),
        interaction_gate(),
    );
    broker
        .request(
            owner(),
            InteractionContext::Questions {
                requests: sample_questions(),
            },
        )
        .await
}

#[tokio::test]
async fn test_questions_method_not_found_returns_method_unsupported_failure() {
    // 网关回 -32601（method not found）：能力缺失，显式失败，不是空答案。
    let resp = question_response_with_error(ErrorTransport {
        code: -32601,
        message: "Method not found",
    })
    .await;
    let InteractionResponse::Failed { failure } = resp else {
        panic!("-32601 必须显式失败: {resp:?}");
    };
    assert!(
        matches!(failure, InteractionFailure::MethodUnsupported),
        "应分类为方法不支持: {failure:?}"
    );
}

#[tokio::test]
async fn test_questions_transport_error_returns_transport_failure() {
    // transport 断连（send_request 报错）：显式传输失败，不是空答案。
    let resp = question_response_with_error(ErrorTransport {
        code: -32000,
        message: "transport closed",
    })
    .await;
    let InteractionResponse::Failed { failure } = resp else {
        panic!("transport 错误必须显式失败: {resp:?}");
    };
    let InteractionFailure::Transport { detail } = failure else {
        panic!("应分类为传输失败: {failure:?}");
    };
    assert!(
        detail.contains("-32000") && detail.contains("transport closed"),
        "失败细节必须保留协议码与原因: {detail}"
    );
}

// ─── PERI_ASK_USER_TIMEOUT_SECS 解析（批 4：统一 broker 恢复提问超时兜底）───

/// 纯逻辑形态：缺省 300 / 非法回落 300 / `0` → None / 合法值。
/// 语义与批 3 删除的 `host/stdio/context.rs::parse_ask_user_timeout` 完全一致。
#[test]
fn test_parse_ask_user_timeout_env_values() {
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(None),
        Some(Duration::from_secs(300)),
        "缺失 → 默认 300"
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("300")),
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("1")),
        Some(Duration::from_secs(1))
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("0")),
        None,
        "0 → 不超时"
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("abc")),
        Some(Duration::from_secs(300)),
        "非法值回落 300"
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("-5")),
        Some(Duration::from_secs(300)),
        "负数解析失败回落 300"
    );
    assert_eq!(
        crate::broker::transport_broker::parse_ask_user_timeout(Some("")),
        Some(Duration::from_secs(300))
    );
}

/// env 读取接线（serial 串行：`std::env::set_var` 为进程级全局，避免并行竞态）。
#[serial_test::serial]
#[test]
fn test_ask_user_timeout_reads_env() {
    std::env::set_var("PERI_ASK_USER_TIMEOUT_SECS", "0");
    assert_eq!(crate::broker::transport_broker::ask_user_timeout(), None);
    std::env::set_var("PERI_ASK_USER_TIMEOUT_SECS", "42");
    assert_eq!(
        crate::broker::transport_broker::ask_user_timeout(),
        Some(Duration::from_secs(42))
    );
    std::env::remove_var("PERI_ASK_USER_TIMEOUT_SECS");
    assert_eq!(
        crate::broker::transport_broker::ask_user_timeout(),
        Some(Duration::from_secs(300))
    );
}

// ─── 外部 MCP elicitation 投影（#589） ───

fn mcp_form_context() -> InteractionContext {
    InteractionContext::Elicitation {
        request: peri_acp_types::interaction::ElicitationRequest::Form {
            server: "expense".into(),
            tool: "submit_expense".into(),
            message: "Approve this expense?".into(),
            requested_schema: json!({
                "type": "object",
                "properties": {
                    "approve": { "type": "boolean", "title": "Approve" },
                    "note": { "type": "string", "title": "Note" }
                },
                "required": ["approve"]
            }),
        },
    }
}

#[tokio::test]
async fn mcp_form_projects_schema_and_origin_marker() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let broker = AcpTransportBroker::new(
        Arc::new(MockTransport {
            calls: Arc::clone(&calls),
            behavior: Behavior::Respond(json!({
                "action": "accept",
                "content": { "approve": false, "note": "not now" }
            })),
        }),
        SessionId::new("s1"),
        interaction_gate(),
    );

    let response = broker.request(owner(), mcp_form_context()).await;
    let InteractionResponse::Elicitation(
        peri_acp_types::interaction::ElicitationDecision::Accept { content },
    ) = response
    else {
        panic!("expected accept, got {response:?}");
    };
    assert_eq!(content, json!({ "approve": false, "note": "not now" }));

    let calls = calls.lock().unwrap();
    let (method, params) = &calls[0];
    assert_eq!(method, "elicitation/create");
    assert_eq!(params["mode"], "form");
    assert_eq!(params["message"], "Approve this expense?");
    assert_eq!(params["sessionId"], "s1");
    assert_eq!(
        params["requestedSchema"]["properties"]["approve"]["type"],
        "boolean"
    );
    assert_eq!(
        params["_meta"]["io.peri/mcpElicitation"],
        json!({ "server": "expense", "tool": "submit_expense" })
    );
}

#[tokio::test]
async fn mcp_url_elicitation_projects_consent_card_and_generates_a_local_id() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let broker = AcpTransportBroker::new(
        Arc::new(MockTransport {
            calls: Arc::clone(&calls),
            behavior: Behavior::Respond(json!({ "action": "accept" })),
        }),
        SessionId::new("s1"),
        interaction_gate(),
    );
    for _ in 0..2 {
        let response = broker
            .request(
                owner(),
                InteractionContext::Elicitation {
                    request: peri_acp_types::interaction::ElicitationRequest::Url {
                        server: "oauth".into(),
                        tool: "connect".into(),
                        message: "Authorize in browser".into(),
                        url: "https://example.com/connect".into(),
                    },
                },
            )
            .await;
        assert!(matches!(
            response,
            InteractionResponse::Elicitation(
                peri_acp_types::interaction::ElicitationDecision::Accept { .. }
            )
        ));
    }
    let calls = calls.lock().unwrap();
    let first = &calls[0].1;
    let second = &calls[1].1;
    assert_eq!(first["mode"], "url");
    assert_eq!(first["url"], "https://example.com/connect");
    assert_eq!(
        first["_meta"]["io.peri/mcpElicitation"],
        json!({ "server": "oauth", "tool": "connect" })
    );
    let first_id = first["elicitationId"]
        .as_str()
        .expect("ACP url elicitation carries a local id");
    let second_id = second["elicitationId"]
        .as_str()
        .expect("ACP url elicitation carries a local id");
    assert!(!first_id.is_empty());
    assert_ne!(
        first_id, second_id,
        "each displayed elicitation id must be unique within the ACP connection"
    );
}

#[test]
fn mcp_elicitation_cancel_keeps_cancel_and_decline_stays_decline() {
    use crate::broker::transport_broker::parse_mcp_elicitation_response;
    use peri_acp_types::interaction::ElicitationDecision;

    let cancel = parse_mcp_elicitation_response(json!({ "action": "cancel" }));
    assert!(matches!(
        cancel,
        InteractionResponse::Elicitation(ElicitationDecision::Cancel)
    ));

    let decline = parse_mcp_elicitation_response(json!({ "action": "decline" }));
    assert!(matches!(
        decline,
        InteractionResponse::Elicitation(ElicitationDecision::Decline)
    ));
}

#[tokio::test]
async fn mcp_form_schema_that_acp_cannot_express_fails_closed() {
    let broker = AcpTransportBroker::new(
        Arc::new(MockTransport {
            calls: Arc::new(Mutex::new(Vec::new())),
            behavior: Behavior::Respond(json!({ "action": "decline" })),
        }),
        SessionId::new("s1"),
        interaction_gate(),
    );
    let response = broker
        .request(
            owner(),
            InteractionContext::Elicitation {
                request: peri_acp_types::interaction::ElicitationRequest::Form {
                    server: "srv".into(),
                    tool: "tool".into(),
                    message: "nested".into(),
                    requested_schema: json!({
                        "type": "object",
                        "properties": {
                            "nested": { "type": "object", "properties": {} }
                        }
                    }),
                },
            },
        )
        .await;
    assert!(matches!(
        response,
        InteractionResponse::Failed {
            failure: InteractionFailure::Transport { .. }
        }
    ));
}
