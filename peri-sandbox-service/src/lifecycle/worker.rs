//! worker 启动、就绪握手与停止。
//!
//! S2 只实现 `direct` launcher：`current_exe()` + 隐藏 `mcp-start`，经 stdio 做一次
//! `initialize` / `tools/list` 作为 ready 证明。停止顺序固定为「关闭 stdin →
//! SIGTERM（整组）→ 超时 → `ProcessTree` 整组 SIGKILL → 退出确认」；无法证实退出
//! 返回 [`WorkerStopError::unconfirmed`]，由 manager 标记 `stop_incomplete` 并阻止
//! 自动重启。systemd / process-group / macOS provider 的真实拉起留给 S6。

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_process::ProcessTree;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::errors::ErrorCode;

/// 启动相关 future 的统一装箱类型（避免引入 `async-trait`）。
pub type WorkerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 内层 MCP 协议版本：带 `initialize` 的最新稳定版（与 Bun 冷态协议不同层）。
const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const STDERR_TARGET: &str = "peri_sandbox::worker";
const CLIENT_NAME: &str = "peri-sandbox-launcher";

/// Bun `DEFAULT_STARTUP_TIMEOUT_MS`。
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(45);
/// Bun `DEFAULT_STOP_TIMEOUT_MS`。
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// SIGKILL 后的退出确认窗口。
const KILL_GRACE: Duration = Duration::from_secs(5);

/// 启动失败的稳定分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchFailureCode {
    /// spawn、握手超时或协议错误。
    StartFailed,
    /// worker 在就绪握手前退出。
    BackendExited,
}

impl LaunchFailureCode {
    /// 对应的线协议错误码。
    #[must_use]
    pub fn as_error_code(self) -> ErrorCode {
        match self {
            Self::StartFailed => ErrorCode::StartFailed,
            Self::BackendExited => ErrorCode::BackendExited,
        }
    }
}

/// 一次启动失败；`message` 只进入日志与响应体，不含 token。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    code: LaunchFailureCode,
    message: String,
}

impl LaunchError {
    /// 启动阶段失败。
    #[must_use]
    pub fn start_failed(message: impl Into<String>) -> Self {
        Self {
            code: LaunchFailureCode::StartFailed,
            message: message.into(),
        }
    }

    /// worker 提前退出。
    #[must_use]
    pub fn backend_exited(message: impl Into<String>) -> Self {
        Self {
            code: LaunchFailureCode::BackendExited,
            message: message.into(),
        }
    }

    /// 稳定分类。
    #[must_use]
    pub fn code(&self) -> LaunchFailureCode {
        self.code
    }

    /// 诊断消息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "[{}] {}",
            self.code.as_error_code().as_str(),
            self.message
        )
    }
}

impl std::error::Error for LaunchError {}

/// 停止无法证实：manager 据此写入 `stop_incomplete`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStopError {
    message: String,
}

impl WorkerStopError {
    /// 无法证实整组退出。
    #[must_use]
    pub fn unconfirmed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// 诊断消息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// 一次 worker 启动的输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpec {
    /// `sbx_` 身份（只用于诊断与 argv 之外的日志）。
    pub sandbox_id: String,
    /// 已创建的 `<root>/<sandboxId>/workspace`。
    pub workspace_path: PathBuf,
}

/// 已启动 worker 的最小控制面。
pub trait Worker: Send + Sync + std::fmt::Debug {
    /// 停止并确认整组退出；未确认时返回错误。
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>>;
}

/// worker 启动器；manager 只依赖这个 trait，测试用假实现。
pub trait WorkerLauncher: Send + Sync + std::fmt::Debug {
    /// 启动并等待 ready 证明。
    fn start(&self, spec: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>>;
}

/// worker `initialize` 返回的 `serverInfo`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerServerInfo {
    /// `serverInfo.name`。
    pub name: String,
    /// `serverInfo.version`。
    pub version: String,
}

/// 启动报告：供 manager 记录 ready，也供冒烟测试断言工具面。
#[derive(Debug, Clone)]
pub struct LaunchedWorker {
    /// 已就绪的 worker。
    pub worker: Arc<dyn Worker>,
    /// `initialize` 的 `serverInfo`。
    pub server: WorkerServerInfo,
    /// `tools/list` 的工具名。
    pub tools: Vec<String>,
}

/// `direct` launcher：同一二进制的隐藏 `mcp-start`。
#[derive(Debug, Clone)]
pub struct DirectLauncher {
    executable: PathBuf,
    startup_timeout: Duration,
    stop_timeout: Duration,
}

impl DirectLauncher {
    /// 使用 `current_exe()`；失败即 `start_failed`。
    pub fn new() -> Result<Self, LaunchError> {
        let executable = std::env::current_exe().map_err(|error| {
            LaunchError::start_failed(format!("cannot resolve the current executable: {error}"))
        })?;
        Ok(Self {
            executable,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
        })
    }

    /// 显式可执行文件与超时（测试/诊断）。
    #[must_use]
    pub fn with_executable(
        executable: PathBuf,
        startup_timeout: Duration,
        stop_timeout: Duration,
    ) -> Self {
        Self {
            executable,
            startup_timeout,
            stop_timeout,
        }
    }

    /// 将要执行的二进制。
    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// 启动并完成 `initialize` / `tools/list` 握手。
    pub async fn start_with_report(&self, spec: WorkerSpec) -> Result<LaunchedWorker, LaunchError> {
        tokio::fs::create_dir_all(&spec.workspace_path)
            .await
            .map_err(|error| {
                LaunchError::start_failed(format!(
                    "cannot create the sandbox workspace {}: {error}",
                    spec.workspace_path.display()
                ))
            })?;
        let mut command = tokio::process::Command::new(&self.executable);
        command.args(worker_args(&spec.workspace_path));
        command.current_dir(&spec.workspace_path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut tree = ProcessTree::try_new().map_err(|error| {
            LaunchError::start_failed(format!("cannot prepare the worker process tree: {error}"))
        })?;
        tree.prepare(&mut command);
        let mut child = command.spawn().map_err(|error| {
            LaunchError::start_failed(format!(
                "cannot spawn the worker {}: {error}",
                self.executable.display()
            ))
        })?;
        if let Err(error) = tree.attach(&child) {
            tree.terminate();
            let _ = child.start_kill();
            return Err(LaunchError::start_failed(format!(
                "cannot attach the worker process tree: {error}"
            )));
        }
        let pid = child.id();
        let Some(mut stdin) = child.stdin.take() else {
            return Err(abandon(child, tree, disconnected("stdin")).await);
        };
        let Some(stdout) = child.stdout.take() else {
            return Err(abandon(child, tree, disconnected("stdout")).await);
        };
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: STDERR_TARGET, line = %line, "worker stderr");
                }
            });
        }
        let mut stdout = BufReader::new(stdout);
        let handshake = handshake(&mut stdin, &mut stdout, &mut child, self.startup_timeout).await;
        let handshake = match handshake {
            Ok(handshake) => handshake,
            Err(error) => return Err(abandon(child, tree, error).await),
        };
        let worker = Arc::new(WorkerHandle {
            pid,
            tree,
            child: tokio::sync::Mutex::new(Some(child)),
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            stdout: tokio::sync::Mutex::new(Some(stdout)),
            stop_timeout: self.stop_timeout,
            stopped: AtomicBool::new(false),
            stop_serial: tokio::sync::Mutex::new(()),
            server: handshake.server.clone(),
            tools: handshake.tools.clone(),
        });
        tracing::info!(
            target: STDERR_TARGET,
            event = "swarm_worker_ready",
            sandbox_id = %spec.sandbox_id,
            pid = pid.unwrap_or_default(),
            server = %handshake.server.name,
            version = %handshake.server.version,
            tools = handshake.tools.len(),
            "sandbox worker is ready"
        );
        Ok(LaunchedWorker {
            worker,
            server: handshake.server,
            tools: handshake.tools,
        })
    }
}

impl WorkerLauncher for DirectLauncher {
    fn start(&self, spec: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>> {
        Box::pin(async move {
            self.start_with_report(spec)
                .await
                .map(|launched| launched.worker)
        })
    }
}

/// worker 的固定 argv 形状（与 Bun provider 传给 Peri 的部分一致）。
#[must_use]
pub fn worker_args(workspace: &Path) -> Vec<OsString> {
    vec![
        OsString::from("mcp-start"),
        OsString::from("peri"),
        OsString::from("--capability"),
        OsString::from("workspace"),
        OsString::from("--stdio"),
        OsString::from("--confine-to-workspace"),
        OsString::from("--workspace"),
        workspace.as_os_str().to_owned(),
    ]
}

fn disconnected(stream: &str) -> LaunchError {
    LaunchError::start_failed(format!("worker {stream} is not piped"))
}

async fn abandon(mut child: Child, tree: ProcessTree, error: LaunchError) -> LaunchError {
    tree.terminate();
    // 同时回收子进程与等待整组消失：zombie 不会让 `kill(-pgid, 0)` 失败。
    let _ = tokio::time::timeout(KILL_GRACE, async {
        let _ = tokio::join!(child.wait(), tree.wait_for_exit());
    })
    .await;
    error
}

struct Handshake {
    server: WorkerServerInfo,
    tools: Vec<String>,
}

async fn handshake(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    child: &mut Child,
    timeout: Duration,
) -> Result<Handshake, LaunchError> {
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") }
        }
    });
    write_message(stdin, &initialize).await?;
    let response = read_response(stdout, child, 1, timeout).await?;
    let result = response_result(&response, "initialize")?;
    let server = WorkerServerInfo {
        name: result
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        version: result
            .get("serverInfo")
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
    };
    // 通知没有响应；写失败说明 worker 已经退出。
    let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    write_message(stdin, &initialized).await?;
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
    write_message(stdin, &list).await?;
    let response = read_response(stdout, child, 2, timeout).await?;
    let result = response_result(&response, "tools/list")?;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| LaunchError::start_failed("worker tools/list result has no tools array"))?;
    let tools = tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    Ok(Handshake { server, tools })
}

fn response_result<'a>(response: &'a Value, method: &str) -> Result<&'a Value, LaunchError> {
    if let Some(error) = response.get("error") {
        return Err(LaunchError::start_failed(format!(
            "worker rejected {method}: {}",
            compact_json(error)
        )));
    }
    response
        .get("result")
        .ok_or_else(|| LaunchError::start_failed(format!("worker {method} response has no result")))
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "<unrenderable>".to_owned())
}

async fn write_message(stdin: &mut ChildStdin, value: &Value) -> Result<(), LaunchError> {
    let mut text = serde_json::to_vec(value).map_err(|error| {
        LaunchError::start_failed(format!("cannot encode a worker request: {error}"))
    })?;
    text.push(b'\n');
    stdin.write_all(&text).await.map_err(|error| {
        LaunchError::backend_exited(format!("worker stdin closed before the handshake: {error}"))
    })?;
    stdin.flush().await.map_err(|error| {
        LaunchError::backend_exited(format!("worker stdin closed before the handshake: {error}"))
    })
}

async fn read_response(
    stdout: &mut BufReader<ChildStdout>,
    child: &mut Child,
    id: u64,
    timeout: Duration,
) -> Result<Value, LaunchError> {
    let read = async {
        let mut line = String::new();
        loop {
            line.clear();
            let read = stdout.read_line(&mut line).await.map_err(|error| {
                LaunchError::start_failed(format!("cannot read worker stdout: {error}"))
            })?;
            if read == 0 {
                return Err(LaunchError::backend_exited(exit_message(child)));
            }
            let text = line.trim();
            if text.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(value);
            }
        }
    };
    match tokio::time::timeout(timeout, read).await {
        Ok(result) => result,
        Err(_) => Err(LaunchError::start_failed(format!(
            "worker did not answer MCP request {id} within {} ms",
            timeout.as_millis()
        ))),
    }
}

fn exit_message(child: &mut Child) -> String {
    match child.try_wait() {
        Ok(Some(status)) => {
            format!("worker exited before the MCP handshake completed: {status}")
        }
        _ => "worker closed stdout before the MCP handshake completed.".to_owned(),
    }
}

/// 已就绪的 worker；持有 stdio 会话供 S3 转发使用。
pub struct WorkerHandle {
    pid: Option<u32>,
    tree: ProcessTree,
    child: tokio::sync::Mutex<Option<Child>>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    stdout: tokio::sync::Mutex<Option<BufReader<ChildStdout>>>,
    server: WorkerServerInfo,
    tools: Vec<String>,
    stop_timeout: Duration,
    stopped: AtomicBool,
    stop_serial: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkerHandle")
            .field("pid", &self.pid)
            .field("server", &self.server)
            .field("tools", &self.tools.len())
            .finish_non_exhaustive()
    }
}

impl WorkerHandle {
    /// `initialize` 的 `serverInfo`。
    #[must_use]
    pub fn server_info(&self) -> &WorkerServerInfo {
        &self.server
    }

    /// `tools/list` 的工具名。
    #[must_use]
    pub fn tools(&self) -> &[String] {
        &self.tools
    }

    /// worker pid（诊断）。
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// 停止并确认整组退出。
    pub async fn shutdown(&self) -> Result<(), WorkerStopError> {
        let _serial = self.stop_serial.lock().await;
        if self.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        // 先让 stdio MCP 正常收到 EOF；standalone 会清理 shell 任务后退出。
        drop(self.stdin.lock().await.take());
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            if !self.tree.is_stopped() {
                // SAFETY: 已校验的非零 pid 是本进程创建的独立会话首进程；
                // `kill` 不接受指针，失败由后续退出确认覆盖。
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
            }
        }
        #[cfg(not(unix))]
        self.tree.terminate();

        if self.wait_for_group(self.stop_timeout).await {
            self.stopped.store(true, Ordering::Release);
            return Ok(());
        }
        // SIGTERM 超时：整组 SIGKILL，再给一个较短的确认窗口。
        self.tree.terminate();
        if self.wait_for_group(KILL_GRACE).await {
            self.stopped.store(true, Ordering::Release);
            return Ok(());
        }
        Err(WorkerStopError::unconfirmed(format!(
            "worker process group {} did not exit after SIGKILL",
            self.pid
                .map_or_else(|| "<unknown>".to_owned(), |pid| pid.to_string())
        )))
    }

    /// 同时回收子进程并等待整组消失。
    ///
    /// 顺序不能拆开：未 `wait()` 的子进程会以 zombie 留在进程组里，
    /// `kill(-pgid, 0)` 仍会成功，`ProcessTree::is_stopped` 永远为假。
    async fn wait_for_group(&self, timeout: Duration) -> bool {
        let mut child = self.child.lock().await;
        let wait_child = async {
            if let Some(child) = child.as_mut() {
                let _ = child.wait().await;
            }
        };
        let wait_tree = self.tree.wait_for_exit();
        let waited = tokio::time::timeout(timeout, async {
            tokio::join!(wait_child, wait_tree);
        })
        .await;
        if waited.is_err() {
            return false;
        }
        let stopped = self.tree.is_stopped();
        if stopped {
            drop(self.stdout.lock().await.take());
        }
        stopped
    }
}

impl Worker for WorkerHandle {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(self.shutdown())
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
