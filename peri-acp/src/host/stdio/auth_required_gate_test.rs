//! 无配置降级宿主的 wire 回归：经真实 [`StdioTransport`] 帧驱动
//! [`super::auth_required_gate::run_auth_required_gate`]。
//!
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use crate::transport::stdio::StdioTransport;
use crate::transport::AcpTransport;

fn duplex_transport() -> (StdioTransport, DuplexStream, DuplexStream) {
    let (input_write, transport_read) = tokio::io::duplex(64 * 1024);
    let (transport_write, output_read) = tokio::io::duplex(64 * 1024);
    let transport = StdioTransport::from_reader_writer(transport_read, transport_write);
    (transport, input_write, output_read)
}

async fn write_line(stream: &mut DuplexStream, line: &str) {
    stream.write_all(line.as_bytes()).await.unwrap();
    stream.write_all(b"\n").await.unwrap();
}

async fn read_line(stream: &mut DuplexStream) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            assert_eq!(
                stream.read(&mut byte).await.unwrap(),
                1,
                "输出流不应提前关闭: 已读 {buf:?}"
            );
            if byte[0] == b'\n' {
                break;
            }
            buf.push(byte[0]);
        }
        String::from_utf8(buf).expect("stdout 应为 UTF-8 JSON")
    })
    .await
    .expect("read_line 超时：降级宿主未在期限内产生输出")
}

async fn read_line_or_timeout(
    stream: &mut DuplexStream,
    wait: std::time::Duration,
) -> Option<String> {
    tokio::time::timeout(wait, read_line(stream)).await.ok()
}

async fn request(
    input: &mut DuplexStream,
    output: &mut DuplexStream,
    id: i64,
    method: &str,
    params: Value,
) -> Value {
    write_line(
        input,
        &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
    )
    .await;
    let line = read_line(output).await;
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["id"], id, "RequestId 往返: {value}");
    value
}

async fn initialize(
    input: &mut DuplexStream,
    output: &mut DuplexStream,
    id: i64,
    extra: Value,
) -> Value {
    let mut params = json!({"protocolVersion":2,"info":{"name":"peer","version":"1"}});
    if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            params.insert(key.clone(), value.clone());
        }
    }
    request(input, output, id, "initialize", params).await
}

async fn spawn_gate() -> (tokio::task::JoinHandle<()>, DuplexStream, DuplexStream) {
    let (transport, input, output) = duplex_transport();
    let transport: Arc<dyn AcpTransport> = Arc::new(transport);
    let task = tokio::spawn(super::auth_required_gate::run_auth_required_gate(transport));
    (task, input, output)
}

async fn await_exit(task: tokio::task::JoinHandle<()>, input: DuplexStream) {
    drop(input);
    tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .expect("降级宿主应在 stdin EOF 后退出")
        .expect("降级宿主任务不应 panic");
}

#[tokio::test]
async fn test_gate_enforces_v2_even_when_unconfigured() {
    let (task, mut input, mut output) = spawn_gate().await;
    let unsupported = request(
        &mut input,
        &mut output,
        1,
        "initialize",
        json!({"protocolVersion":1}),
    )
    .await;
    assert_eq!(unsupported["error"]["code"], -32022);
    assert_eq!(
        unsupported["error"]["data"],
        json!({"requested":1,"supported":[2]})
    );
    for params in [json!({}), json!({"protocolVersion":2})] {
        let v = request(&mut input, &mut output, 1, "initialize", params).await;
        assert_eq!(v["error"]["code"], -32602);
    }
    let v = request(&mut input, &mut output, 2, "session/new", json!({})).await;
    assert_eq!(v["error"]["code"], -32600);
    let v = initialize(&mut input, &mut output, 3, json!({})).await;
    assert_eq!(v["result"]["protocolVersion"], 2);
    assert_eq!(v["result"]["info"]["name"], "peri");
    assert_eq!(v["result"]["capabilities"], json!({}));
    assert!(v["result"].get("authMethods").is_none());
    let v = request(&mut input, &mut output, 4, "session/load", json!({})).await;
    assert_eq!(v["error"]["code"], -32601);
    await_exit(task, input).await;
}

#[tokio::test]
async fn test_gate_session_new_returns_auth_required_with_operation_hint() {
    let (task, mut input, mut output) = spawn_gate().await;
    initialize(&mut input, &mut output, 1, json!({})).await;

    let v = request(
        &mut input,
        &mut output,
        2,
        "session/new",
        json!({ "cwd": "/tmp", "mcpServers": [] }),
    )
    .await;
    let error = &v["error"];
    assert_eq!(error["code"], -32000, "session/new 未配置错误码: {v}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("AUTH_REQUIRED: ")),
        "错误消息必须带 AUTH_REQUIRED 前缀: {v}"
    );
    assert_eq!(
        error["data"]["reason"], "auth_required",
        "用 data.reason 区分仓库其它 -32000: {v}"
    );
    assert_eq!(
        error["data"]["setupCommand"], "peri --setup",
        "可操作的 setup 命令: {v}"
    );
    assert!(
        error["data"]["hint"]
            .as_str()
            .is_some_and(|hint| !hint.is_empty()),
        "必须提供操作提示: {v}"
    );
    assert!(error["data"].get("authMethods").is_none());
    await_exit(task, input).await;
}

#[tokio::test]
async fn test_gate_unknown_method_reports_peri_not_configured() {
    let (task, mut input, mut output) = spawn_gate().await;
    initialize(&mut input, &mut output, 0, json!({})).await;
    let v = request(&mut input, &mut output, 1, "foo/bar", json!({})).await;
    assert_eq!(v["error"]["code"], -32601, "未知方法错误码: {v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("not configured")),
        "错误消息必须说明 Peri 尚未配置: {v}"
    );
    await_exit(task, input).await;
}

#[tokio::test]
async fn test_gate_ignores_notifications_and_responses() {
    let (task, mut input, mut output) = spawn_gate().await;
    // 通知与 client→server 响应都不得产生回包。
    write_line(
        &mut input,
        &json!({"jsonrpc": "2.0", "method": "session/update", "params": {}}).to_string(),
    )
    .await;
    write_line(
        &mut input,
        &json!({"jsonrpc": "2.0", "id": 99, "result": {}}).to_string(),
    )
    .await;
    initialize(&mut input, &mut output, 1, json!({})).await;
    assert!(
        read_line_or_timeout(&mut output, std::time::Duration::from_millis(100))
            .await
            .is_none(),
        "通知/响应不得产生额外回包"
    );
    await_exit(task, input).await;
}

#[tokio::test]
async fn test_gate_eof_exits_cleanly() {
    let (task, input, _output) = spawn_gate().await;
    drop(input);
    tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .expect("stdin EOF 后降级宿主必须退出")
        .expect("降级宿主任务不应 panic");
}
