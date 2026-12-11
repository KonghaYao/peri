//! Kanban MCP server 协议测试夹具：duplex 双向连接与结果读取。

use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ErrorCode, ReadResourceRequestParams, RequestMetaObject,
    ResourceContents,
};
use rmcp::service::{Peer, QuitReason, RunningService};
use rmcp::RoleClient;
use serde_json::Value;

/// duplex 双向缓冲（与既有 MCP 夹具一致）。
pub(crate) const DUPLEX_BUF: usize = 8 * 1024;
/// client 侧握手上界。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// client 侧关闭上界。
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) struct Pair {
    pub(crate) service: RunningService<RoleClient, ()>,
    server_task: tokio::task::JoinHandle<Result<QuitReason, tokio::task::JoinError>>,
}

impl Pair {
    pub(crate) fn peer(&self) -> Peer<RoleClient> {
        self.service.peer().clone()
    }

    pub(crate) async fn shutdown(mut self) {
        let _ = self.service.close_with_timeout(CLOSE_TIMEOUT).await;
        if tokio::time::timeout(CLOSE_TIMEOUT, &mut self.server_task)
            .await
            .is_err()
        {
            self.server_task.abort();
            let _ = self.server_task.await;
        }
    }
}

pub(crate) async fn connect<S: rmcp::ServerHandler>(server: S) -> Pair {
    let (client_io, server_io) = tokio::io::duplex(DUPLEX_BUF);
    let (read, write) = tokio::io::split(server_io);
    let server_task = tokio::spawn(async move {
        let running = rmcp::serve_server(server, (read, write))
            .await
            .expect("builtin server 装配失败");
        running.waiting().await
    });
    let service = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        rmcp::serve_client_with_lifecycle(
            (),
            tokio::io::split(client_io),
            rmcp::ClientLifecycleMode::Auto {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
                legacy_version: None,
            },
        ),
    )
    .await
    .expect("client 侧握手超时")
    .expect("client 侧握手失败");
    Pair {
        service,
        server_task,
    }
}

/// `tools/call` 请求（`arguments` 必须是 JSON object；缺省 = 空对象）。
pub(crate) fn call(name: &str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_string())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default())
}

/// 带 `_meta` 的 `tools/call` 请求；宿主经此注入 `peri.invocation`。
pub(crate) fn call_with_meta(
    name: &str,
    arguments: Value,
    meta: RequestMetaObject,
) -> CallToolRequestParams {
    let mut params = call(name, arguments);
    params.meta = Some(meta);
    params
}

/// 结果里的首个文本块。
pub(crate) fn first_text(result: &CallToolResult) -> Option<String> {
    result.content.iter().find_map(|block| match block {
        rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    })
}

/// 调用一个预期成功的工具并解析 JSON 结果。
pub(crate) async fn call_json(peer: &Peer<RoleClient>, name: &str, arguments: Value) -> Value {
    let result = peer
        .call_tool(call(name, arguments))
        .await
        .expect("工具调用必须返回结果");
    assert_ne!(result.is_error, Some(true), "工具调用不得失败");
    let text = first_text(&result).expect("工具结果必须带文本");
    serde_json::from_str(&text).expect("kanban 工具结果必须是 JSON")
}

/// 读取一个 `kanban://` 资源并解析 JSON 正文。
pub(crate) async fn read_json(peer: &Peer<RoleClient>, uri: &str) -> Value {
    let result = peer
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .expect("kanban 资源读取必须成功返回正文");
    let ResourceContents::TextResourceContents { text, .. } = &result.contents[0] else {
        panic!("kanban 资源必须是 JSON 文本");
    };
    serde_json::from_str(text).expect("kanban 资源正文必须是 JSON")
}

/// 断言资源读取失败为 unknown-resource 协议错误。
///
/// rmcp 对 `2026-07-28` 及更新的协议把 resource-not-found 升级为
/// `invalid_params`（SEP-2164），因此两者都接受。
pub(crate) async fn expect_resource_not_found(peer: &Peer<RoleClient>, uri: &str) {
    match peer
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
    {
        Err(rmcp::ServiceError::McpError(error)) => {
            assert!(
                error.code == ErrorCode::RESOURCE_NOT_FOUND
                    || error.code == ErrorCode::INVALID_PARAMS,
                "uri = {uri}, code = {:?}",
                error.code
            );
        }
        Err(other) => panic!("期望 MCP 错误，实际：{other:?}"),
        Ok(_) => panic!("未知 kanban 资源必须拒绝：{uri}"),
    }
}
