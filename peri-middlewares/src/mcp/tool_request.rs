//! Own one MCP request until completion. Dropping an invocation sends cancellation
//! instead of silently leaving server-side work running.
use peri_acp_types::tasks::ExternalExecutionGuard;
use rmcp::model::CallToolRequest;
use rmcp::model::CallToolRequestParams;
use rmcp::model::CallToolResponse;
use rmcp::model::CancelledNotificationParam;
use rmcp::model::ClientCapabilities;
use rmcp::model::ClientRequest;
use rmcp::model::ErrorData as McpError;
use rmcp::model::InputRequest;
use rmcp::model::InputResponses;
use rmcp::model::ProtocolVersion;
use rmcp::model::RequestId;
use rmcp::model::RequestMetaObject;
use rmcp::model::ServerResult;
use rmcp::model::DEFAULT_MRTR_MAX_ROUNDS;
use rmcp::service::Peer;
use rmcp::service::PeerRequestOptions;
use rmcp::service::RoleClient;
use rmcp::ServiceError;
use std::time::Duration;

use super::client::ElicitationChannelFailure;
use super::client::InteractionRoute;

const CANCEL_SEND_TIMEOUT: Duration = Duration::from_secs(1);

/// 单个 `inputRequests` 条目的作答结果。
pub(super) enum InputAnswer {
    /// 已得到可回填的值（序列化后的 `ElicitResult`）。
    Responded(serde_json::Value),
    /// sampling / roots 不在当前交互能力内：调用方显式失败，不伪造答案。
    Unsupported,
}

/// 把一条 server→client 输入请求接到既有的交互入口上。
///
/// MRTR 续调（`tools/call` 的 `inputRequests`）与任务内 `tasks/update` 共用这
/// 一份映射，elicitation 语义不会在两个入口漂移。
pub(super) async fn answer_one(
    interaction: &InteractionRoute,
    request: &InputRequest,
) -> Result<InputAnswer, ElicitationChannelFailure> {
    let InputRequest::Elicitation(request) = request else {
        return Ok(InputAnswer::Unsupported);
    };
    let mapped = interaction.ask(&request.params).await?;
    let value =
        serde_json::to_value(mapped.into_result()).map_err(|error| ElicitationChannelFailure {
            detail: format!("failed to serialize elicitation result: {error}"),
        })?;
    Ok(InputAnswer::Responded(value))
}

struct PendingRequest {
    peer: Peer<RoleClient>,
    id: Option<RequestId>,
}

impl PendingRequest {
    async fn cancel(&mut self) {
        if let Some(id) = self.id.take() {
            send_cancel(self.peer.clone(), id).await;
        }
    }
}

async fn send_cancel(peer: Peer<RoleClient>, id: RequestId) {
    let _ = peri_time::timeout(
        CANCEL_SEND_TIMEOUT,
        peer.notify_cancelled(CancelledNotificationParam::new(
            Some(id),
            Some("tool invocation cancelled".into()),
        )),
    )
    .await;
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            // Rust cannot await in Drop. This bounded transport notification owns no
            // execution; server-side resources remain owned by the request/session.
            // If runtime shutdown already occurred, pool close owns server cleanup.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(send_cancel(self.peer.clone(), id));
            }
        }
    }
}

/// The server has answered this round with input_required, without creating a
/// task. Only the local answer is pending. If the broker fails or its future is
/// dropped here, no remote execution remains to block session shutdown.
struct AwaitingInput<'a>(Option<&'a mut dyn ExternalExecutionGuard>);

impl Drop for AwaitingInput<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take() {
            guard.confirm_stopped();
        }
    }
}

pub(super) async fn call_tool(
    peer: &Peer<RoleClient>,
    params: CallToolRequestParams,
    timeout: Option<Duration>,
    interaction: Option<&InteractionRoute>,
    request_capabilities: Option<&ClientCapabilities>,
    mut execution: Option<&mut dyn ExternalExecutionGuard>,
) -> Result<CallToolResponse, ServiceError> {
    // 每轮尝试独立 deadline；跨轮只保留 inputResponses 与 server 的 requestState。
    let mut input_responses: Option<InputResponses> = None;
    let mut request_state: Option<String> = None;

    for round in 0..=DEFAULT_MRTR_MAX_ROUNDS {
        let mut attempt = params.clone();
        attempt.input_responses = input_responses.clone();
        attempt.request_state = request_state.clone();
        let result = call_tool_once(
            peer,
            attempt,
            request_options(peer, request_capabilities),
            timeout,
        )
        .await?;
        match result {
            ServerResult::InputRequiredResult(required) => {
                let mut waiting = AwaitingInput(execution.take());
                if round == DEFAULT_MRTR_MAX_ROUNDS {
                    return Err(ServiceError::InputRequiredRoundsExceeded {
                        max_rounds: DEFAULT_MRTR_MAX_ROUNDS,
                    });
                }
                let requests = required.input_requests.unwrap_or_default();
                let Some(interaction) = interaction else {
                    // 没有交互入口时不能伪造 inputResponses：显式失败，由工具层转述。
                    return Err(ServiceError::McpError(McpError::invalid_params(
                        "server requires elicitation input but this call has no interaction route",
                        None,
                    )));
                };
                let mut responses = input_responses.take().unwrap_or_default();
                for (key, request) in requests {
                    match answer_one(interaction, &request).await.map_err(|failure| {
                        ServiceError::McpError(McpError::internal_error(
                            "MCP elicitation channel failed",
                            Some(serde_json::json!({ "detail": failure.detail })),
                        ))
                    })? {
                        InputAnswer::Responded(value) => {
                            // 工具调用整体取消：立即停止续调，不再发送下一轮 tools/call。
                            if interaction.cancellation.is_cancelled() {
                                return Err(ServiceError::Cancelled {
                                    reason: Some("tool invocation cancelled".to_string()),
                                });
                            }
                            responses.insert(key, value);
                        }
                        // sampling / roots 不在本 PR 的交互能力内：显式失败，不伪造答案。
                        InputAnswer::Unsupported => {
                            return Err(ServiceError::McpError(McpError::invalid_params(
                                "unsupported input request: sampling/roots",
                                None,
                            )));
                        }
                    }
                }
                input_responses = Some(responses);
                // requestState 逐字回传；该轮省略时下一轮也随之省略。
                request_state = required.request_state;
                // The next tools/call can create a task. A timeout or lost reply
                // there must leave execution unconfirmed.
                execution = waiting.0.take();
            }
            ServerResult::CallToolResult(result) => {
                return Ok(CallToolResponse::Complete(result));
            }
            ServerResult::CreateTaskResult(result) => {
                return Ok(CallToolResponse::Task(result));
            }
            _ => return Err(ServiceError::UnexpectedResponse),
        }
    }
    Err(ServiceError::InputRequiredRoundsExceeded {
        max_rounds: DEFAULT_MRTR_MAX_ROUNDS,
    })
}

/// 2026-07-28 的单次请求能力覆盖：只有本次调用确有交互入口时才携带 EL。
///
/// 更早协商版本不写 `_meta`，旧 initialize 包也不声明 EL。
fn request_options(
    peer: &Peer<RoleClient>,
    capabilities: Option<&ClientCapabilities>,
) -> PeerRequestOptions {
    let Some(capabilities) = capabilities else {
        return PeerRequestOptions::no_options();
    };
    let negotiated = peer.peer_info().map(|info| info.protocol_version.clone());
    if negotiated.is_none_or(|version| version < ProtocolVersion::V_2026_07_28) {
        return PeerRequestOptions::no_options();
    }
    let mut meta = RequestMetaObject::new();
    meta.set_client_capabilities(capabilities.clone());
    PeerRequestOptions::no_options().with_meta(meta)
}

/// 单轮 `tools/call`：发送 + 响应等待。传输超时只覆盖本轮发送与响应，
/// 用户作答发生在 `InputRequiredResult` 之后，由交互 broker 自己的超时约束。
async fn call_tool_once(
    peer: &Peer<RoleClient>,
    params: CallToolRequestParams,
    options: PeerRequestOptions,
    timeout: Option<Duration>,
) -> Result<ServerResult, ServiceError> {
    let send = peer.send_request_with_option(
        ClientRequest::CallToolRequest(CallToolRequest::new(params)),
        options,
    );
    let mut handle = match timeout {
        Some(duration) => peri_time::timeout(duration, send)
            .await
            .map_err(|_| ServiceError::Timeout { timeout: duration })??,
        None => send.await?,
    };
    let mut pending = PendingRequest {
        peer: peer.clone(),
        id: Some(handle.id.clone()),
    };

    let result = match timeout {
        Some(duration) => match peri_time::timeout(duration, &mut handle.rx).await {
            Ok(response) => response.map_err(|_| ServiceError::TransportClosed)??,
            Err(_) => {
                pending.cancel().await;
                return Err(ServiceError::Timeout { timeout: duration });
            }
        },
        None => handle
            .rx
            .await
            .map_err(|_| ServiceError::TransportClosed)??,
    };
    pending.id.take();
    Ok(result)
}

#[cfg(test)]
#[path = "tool_request_test.rs"]
mod tests;
