//! 父子会话的真实进程恢复测试。由 `family` 驱动 `peri acp` 子进程，
//! 在隔离的临时库与本地模型端点上核对中断重启前后的结果投递。

#![cfg(unix)]

#[path = "session_recovery_process/family.rs"]
mod family;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, Command};

const RECOVERY_BODY: &str = "会话从中断后的已提交历史继续";
const TURN_TIMEOUT: Duration = Duration::from_secs(60);
const QUIET_WINDOW: Duration = Duration::from_millis(1500);

/// 读一条完整的 HTTP 请求（只在测试内使用，请求体是 ACP 侧发出的模型调用）。
async fn read_session_request(socket: &mut TcpStream) -> (Option<String>, Value) {
    let mut bytes = Vec::new();
    let (body_start, body_len, session) = loop {
        let mut chunk = [0; 4096];
        let count = socket
            .read(&mut chunk)
            .await
            .expect("read request: fixture task and request must complete successfully");
        assert_ne!(count, 0, "模型请求不应提前结束");
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..end])
                .expect("read request: fixture paths and protocol text must be valid UTF-8");
            assert!(
                headers.starts_with("POST /v1/messages "),
                "模型端点只接受 anthropic 协议：{headers}"
            );
            let length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .expect("read request: fixture must contain the searched item")
                .1
                .trim()
                .parse::<usize>()
                .expect("read request: fixture must contain the searched item");
            let session = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("x-session-id"))
                .map(|(_, id)| id.trim().to_owned());
            break (end + 4, length, session);
        }
    };
    while bytes.len() < body_start + body_len {
        let mut chunk = [0; 4096];
        let count = socket
            .read(&mut chunk)
            .await
            .expect("read request: fixture task and request must complete successfully");
        assert_ne!(count, 0, "模型请求 body 不应被截断");
        bytes.extend_from_slice(&chunk[..count]);
    }
    let body = serde_json::from_slice(&bytes[body_start..body_start + body_len])
        .expect("read request: fixture JSON must match the expected schema");
    (session, body)
}

/// anthropic 流式响应：一段文本后正常收尾。
async fn respond_text(socket: &mut TcpStream, text: &str) {
    respond_block(
        socket,
        json!({"type":"text","text":""}),
        json!({"type":"text_delta","text":text}),
        "end_turn",
    )
    .await;
}

async fn respond_block(socket: &mut TcpStream, block: Value, delta: Value, stop: &str) {
    let events = [
        (
            "message_start",
            json!({"message": {"id":"fixture-response", "type":"message", "role":"assistant", "model":"fixture-model", "content":[], "usage":{"input_tokens":1,"output_tokens":0}}}),
        ),
        (
            "content_block_start",
            json!({"index":0, "content_block":block}),
        ),
        ("content_block_delta", json!({"index":0, "delta":delta})),
        ("content_block_stop", json!({"index":0})),
        (
            "message_delta",
            json!({"delta":{"stop_reason":stop}, "usage":{"input_tokens":100,"output_tokens":7}}),
        ),
        ("message_stop", json!({})),
    ];
    let body = events
        .into_iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect::<String>();
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("respond text: fixture task and request must complete successfully");
    socket
        .shutdown()
        .await
        .expect("respond text: fixture task and request must complete successfully");
}

struct AcpProcess {
    child: Child,
    stdin: ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: i64,
}

impl AcpProcess {
    fn spawn(root: &Path, db_path: &Path, stderr_log: &Path) -> Self {
        let stderr = std::fs::File::create(stderr_log)
            .expect("spawn: the fixture storage and layout must support the requested operation");
        let mut child = Command::new(env!("CARGO_BIN_EXE_peri"))
            .env_clear()
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(root)
            .arg("--db-path")
            .arg(db_path)
            .arg("acp")
            .arg("--cwd")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true)
            .spawn()
            .expect("peri acp 必须能启动");
        let stdin = child
            .stdin
            .take()
            .expect("spawn: the fixture process was launched with piped standard input");
        let stdout = child
            .stdout
            .take()
            .expect("spawn: the fixture process outcome must include the expected output stream");
        Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("request: fixture task and request must complete successfully");
        self.stdin
            .flush()
            .await
            .expect("request: fixture task and request must complete successfully");
        id
    }

    /// 读到指定 id 的响应；途中的通知按原样返回。
    async fn response(&mut self, id: i64) -> Result<Value, String> {
        loop {
            let line = tokio::time::timeout(TURN_TIMEOUT, self.lines.next_line())
                .await
                .expect("ACP 响应超时")
                .expect("response: fixture task and request must complete successfully")
                .expect("ACP 子进程提前退出");
            let value: Value = serde_json::from_str(&line).expect("ACP 输出必须是 JSON");
            if value.get("id").and_then(Value::as_i64) != Some(id) {
                continue;
            }
            return match value.get("error") {
                Some(error) => Err(error.to_string()),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
        }
    }

    async fn initialize(&mut self) {
        let id = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": 2,
                    "info": {"name": "peri-recovery-test", "version": "1"},
                    "capabilities": {"_meta": {"peri.extensions": true}},
                }),
            )
            .await;
        let result = self.response(id).await.expect("initialize 必须成功");
        assert_eq!(result["protocolVersion"], 2);
        assert_eq!(result["capabilities"]["_meta"]["peri.extensions"], true);
    }
}

/// 子进程 stderr 的末段：失败时把它带进 panic，避免只剩超时。
fn stderr_tail(path: &Path) -> String {
    let log = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<&str> = log.lines().rev().take(20).collect();
    lines.reverse();
    lines.join("\n")
}

fn write_settings(root: &Path, address: std::net::SocketAddr) {
    std::fs::create_dir_all(root.join(".peri"))
        .expect("write settings: isolated fixture workspace must remain accessible");
    std::fs::write(
        root.join(".peri/settings.json"),
        json!({"config":{"providers":[{"id":"fixture", "type":"anthropic", "apiKey":"test-only", "baseUrl":format!("http://{address}"), "models":{"opus":"fixture-model"}}]}})
            .to_string(),
    )
    .expect("write settings: isolated fixture workspace must remain accessible");
}
