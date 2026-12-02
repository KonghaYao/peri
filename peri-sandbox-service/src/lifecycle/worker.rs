//! worker 启动、就绪握手与停止。
//!
//! [`ProcessLauncher`] 是唯一的 launcher：program/argv/env 全部来自
//! [`crate::lifecycle::launch::plan_for`]，因此 `PERI_SANDBOX_PROVIDER` 的选择结果与
//! 实际 argv 不可能分叉。`direct` 用 `current_exe()` + 隐藏 `mcp-start`；其余 provider
//! 先由 plan 指向 SRT CLI（systemd 时指向 `systemd-run`）。停止顺序固定为「取消上游
//! 客户端 → SIGTERM（整组）→ 超时 → `ProcessTree` 整组 SIGKILL → 退出确认」；无法
//! 证实退出返回 [`WorkerStopError::unconfirmed`]，由 manager 标记 `stop_incomplete`
//! 并阻止自动重启。
//!
//! 隔离 provider 的启动前提（SRT CLI 可执行、`policy.json` 已生成、home 布局存在）在
//! 拉起前检查；缺任何一项都返回 `start_failed` 且**不会**回落到 `direct`。
//!
//! S3 起 stdio 由 `UpstreamProxy` 的 rmcp client 持有，同时构造每沙箱的进程内
//! `StreamableHttpService`；worker 本身协议仍由两侧协商，外层固定 2026-07-28。

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_middlewares::mcp::upstream_proxy::UpstreamProxy;
use peri_process::ProcessTree;
use rmcp::model::ProtocolVersion;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;

use crate::errors::ErrorCode;
use crate::lifecycle::fs_guard;
use crate::lifecycle::launch::{
    apply_launch_environment, layout_for, plan_for, LaunchPlan, SandboxLayout, SrtRuntime,
    SystemdLimits,
};
use crate::lifecycle::provider::ProviderKind;
use crate::mcp::backend::SandboxMcp;

/// 启动相关 future 的统一装箱类型（避免引入 `async-trait`）。
pub type WorkerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const STDERR_TARGET: &str = "peri_sandbox::worker";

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
    /// 受管理路径不可信（符号链接、属主或权限不符）；对应 Bun `conflict` 的 409。
    Conflict,
}

impl LaunchFailureCode {
    /// 对应的线协议错误码。
    #[must_use]
    pub fn as_error_code(self) -> ErrorCode {
        match self {
            Self::StartFailed => ErrorCode::StartFailed,
            Self::BackendExited => ErrorCode::BackendExited,
            Self::Conflict => ErrorCode::Conflict,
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

    /// 受管理路径不可信（Bun `conflict`）。
    #[must_use]
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: LaunchFailureCode::Conflict,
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
    /// `sbx_` 身份（只用于诊断与 provider 命名）。
    pub sandbox_id: String,
    /// 本次运行的 `run_` id（systemd unit 名使用；`direct` 忽略）。
    pub run_id: String,
    /// 已创建的 `<root>/<sandboxId>/workspace`。
    pub workspace_path: PathBuf,
}

/// 已启动 worker 的最小控制面。
pub trait Worker: Send + Sync + std::fmt::Debug {
    /// 停止并确认整组退出；未确认时返回错误。
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>>;

    /// 每沙箱的进程内 MCP 服务；假 worker（测试）返回 `None`。
    fn mcp(&self) -> Option<Arc<SandboxMcp>> {
        None
    }

    /// 运行中 provider 的 `serverInfo.version`。
    fn provider_version(&self) -> Option<String> {
        None
    }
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

/// 启动报告：供 manager 记录 ready，也供冷态快照与冒烟测试断言工具面。
#[derive(Debug, Clone)]
pub struct LaunchedWorker {
    /// 已就绪的 worker。
    pub worker: Arc<dyn Worker>,
    /// `initialize` 的 `serverInfo`。
    pub server: WorkerServerInfo,
    /// `tools/list` 的工具名。
    pub tools: Vec<String>,
    /// `tools/list` 的完整工具对象（冷态快照使用）。
    pub tool_definitions: Vec<Value>,
}

/// 平台 launcher：argv 由 [`plan_for`] 唯一产出，停止统一走 [`ProcessTree`]。
#[derive(Debug, Clone)]
pub struct ProcessLauncher {
    provider: ProviderKind,
    executable: PathBuf,
    srt: Option<SrtRuntime>,
    limits: SystemdLimits,
    startup_timeout: Duration,
    stop_timeout: Duration,
}

impl ProcessLauncher {
    /// 使用 `current_exe()` 与已解析的 provider / SRT 入口。
    pub fn new(provider: ProviderKind, srt: Option<SrtRuntime>) -> Result<Self, LaunchError> {
        let executable = std::env::current_exe().map_err(|error| {
            LaunchError::start_failed(format!("cannot resolve the current executable: {error}"))
        })?;
        Ok(Self {
            provider,
            executable,
            srt,
            limits: SystemdLimits::default(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
        })
    }

    /// `direct` provider：不需要 SRT。
    pub fn direct() -> Result<Self, LaunchError> {
        Self::new(ProviderKind::Direct, None)
    }

    /// 显式可执行文件与超时（测试/诊断）。
    #[must_use]
    pub fn with_executable(
        executable: PathBuf,
        provider: ProviderKind,
        srt: Option<SrtRuntime>,
        startup_timeout: Duration,
        stop_timeout: Duration,
    ) -> Self {
        Self {
            provider,
            executable,
            srt,
            limits: SystemdLimits::default(),
            startup_timeout,
            stop_timeout,
        }
    }

    /// `direct` 的显式可执行文件（冷态快照与冒烟测试）。
    #[must_use]
    pub fn direct_with_executable(
        executable: PathBuf,
        startup_timeout: Duration,
        stop_timeout: Duration,
    ) -> Self {
        Self::with_executable(
            executable,
            ProviderKind::Direct,
            None,
            startup_timeout,
            stop_timeout,
        )
    }

    /// systemd transient unit 的资源额度（来自 settings profile；缺省用 Bun 默认）。
    #[must_use]
    pub fn with_systemd_limits(mut self, limits: SystemdLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 同一二进制、同一超时的 `direct` 副本（冷态快照不经过隔离 provider）。
    #[must_use]
    pub fn direct_copy(&self) -> Self {
        Self {
            provider: ProviderKind::Direct,
            executable: self.executable.clone(),
            srt: None,
            limits: self.limits.clone(),
            startup_timeout: self.startup_timeout,
            stop_timeout: self.stop_timeout,
        }
    }

    /// 解析后的 provider（`serve` 的日志与测试断言使用）。
    #[must_use]
    pub fn provider(&self) -> ProviderKind {
        self.provider
    }

    /// 将要执行的二进制。
    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// 该 spec 的实际启动形状；与 [`Self::start_with_report`] 使用同一函数。
    pub fn plan(&self, spec: &WorkerSpec) -> Result<LaunchPlan, LaunchError> {
        plan_for(
            self.provider,
            spec,
            &self.executable,
            self.srt.as_ref(),
            &self.limits,
        )
    }

    /// 启动并完成 `initialize` / `tools/list` 握手。
    pub async fn start_with_report(&self, spec: WorkerSpec) -> Result<LaunchedWorker, LaunchError> {
        let plan = self.plan(&spec)?;
        let layout = layout_for(plan.provider, &spec)?;
        fs_guard::prepare_layout(plan.provider, &layout).map_err(layout_error)?;
        if plan.provider != ProviderKind::Direct {
            prepare_isolated_layout(&layout, self.srt.as_ref()).await?;
        }
        let mut command = tokio::process::Command::new(&plan.program);
        command.args(&plan.args);
        command.current_dir(&plan.current_dir);
        apply_launch_environment(&mut command, &plan);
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
                plan.program.display()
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
        let Some(stdin) = child.stdin.take() else {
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
        // worker 的 stdio 交给 rmcp 上游代理；外层固定 2026-07-28。
        let proxy = UpstreamProxy::new("workspace")
            .with_downstream_protocol_version(ProtocolVersion::V_2026_07_28);
        let connection = match proxy
            .connect_upstream::<
                _,
                std::io::Error,
                rmcp::transport::async_rw::TransportAdapterAsyncRW,
            >((stdout, stdin), self.startup_timeout)
            .await
        {
            Ok(connection) => connection,
            Err(error) => {
                return Err(abandon(
                    child,
                    tree,
                    connect_error(error, self.startup_timeout),
                )
                .await);
            }
        };
        let peer = connection.peer().clone();
        let tools = match tokio::time::timeout(self.startup_timeout, peer.list_tools(None)).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                connection.shutdown();
                return Err(abandon(
                    child,
                    tree,
                    LaunchError::backend_exited(format!("worker tools/list failed: {error}")),
                )
                .await);
            }
            Err(_) => {
                connection.shutdown();
                return Err(abandon(
                    child,
                    tree,
                    LaunchError::start_failed(format!(
                        "worker did not answer tools/list within {} ms",
                        self.startup_timeout.as_millis()
                    )),
                )
                .await);
            }
        };
        let server = worker_server_info(&peer);
        let tool_definitions = tools
            .tools
            .iter()
            .filter_map(|tool| serde_json::to_value(tool).ok())
            .collect();
        let tools: Vec<String> = tools
            .tools
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        let mcp = Arc::new(SandboxMcp::new(proxy, connection, server.version.clone()));
        let worker = Arc::new(WorkerHandle {
            pid,
            tree,
            child: tokio::sync::Mutex::new(Some(child)),
            stop_timeout: self.stop_timeout,
            stopped: AtomicBool::new(false),
            stop_serial: tokio::sync::Mutex::new(()),
            mcp: Arc::clone(&mcp),
            server: server.clone(),
            tools: tools.clone(),
            macos_tmp: (plan.provider == ProviderKind::MacosProcessGroup).then_some(layout.tmp),
        });
        tracing::info!(
            target: STDERR_TARGET,
            event = "swarm_worker_ready",
            sandbox_id = %spec.sandbox_id,
            provider = plan.provider.as_str(),
            pid = pid.unwrap_or_default(),
            server = %server.name,
            version = %server.version,
            tools = tools.len(),
            "sandbox worker is ready"
        );
        Ok(LaunchedWorker {
            worker,
            server,
            tools,
            tool_definitions,
        })
    }
}

impl WorkerLauncher for ProcessLauncher {
    fn start(&self, spec: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>> {
        Box::pin(async move {
            self.start_with_report(spec)
                .await
                .map(|launched| launched.worker)
        })
    }
}

/// 隔离 provider 的启动前提：SRT CLI 可执行、policy 已生成。
///
/// 目录布局由 [`fs_guard::prepare_layout`] 统一创建/校验（0700、拒绝符号链接），
/// 这里只做隔离专属检查。任何一项缺失都返回 `start_failed`；刻意**不**回落到
/// `direct`——选择结果与实际 argv 必须一致。policy 生成不在本服务范围（见任务
/// 契约待确认项），当前由部署方在 `<root>/<sandboxId>/policy.json` 提供。
async fn prepare_isolated_layout(
    layout: &SandboxLayout,
    srt: Option<&SrtRuntime>,
) -> Result<(), LaunchError> {
    let srt = srt.ok_or_else(|| {
        LaunchError::start_failed(
            "SRT CLI is not configured; refusing to launch an isolated provider directly",
        )
    })?;
    if !is_executable_file(srt.cli()).await {
        return Err(LaunchError::start_failed(format!(
            "SRT CLI is not an executable file: {}",
            srt.cli().display()
        )));
    }
    if !tokio::fs::metadata(&layout.policy)
        .await
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
    {
        return Err(LaunchError::start_failed(format!(
            "SRT policy is missing: {}; policy generation is not implemented in the native \
             service yet (see spec pending item)",
            layout.policy.display()
        )));
    }
    Ok(())
}

/// 普通文件且带可执行位（Bun 通过 SRT 模块解析拿到可执行入口；这里与 doctor 同义）。
async fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 目录守卫的 `SwarmError` → `LaunchError`：Bun `conflict` 映射 409，其余按启动失败。
fn layout_error(error: crate::errors::SwarmError) -> LaunchError {
    match error.code() {
        ErrorCode::Conflict => LaunchError::conflict(error.message().to_owned()),
        _ => LaunchError::start_failed(error.message().to_owned()),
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

fn connect_error(
    error: peri_middlewares::mcp::upstream_proxy::UpstreamConnectError,
    timeout: Duration,
) -> LaunchError {
    use peri_middlewares::mcp::upstream_proxy::UpstreamConnectError;
    use rmcp::service::ClientInitializeError;

    match error {
        UpstreamConnectError::Timeout => LaunchError::start_failed(format!(
            "worker did not complete the MCP handshake within {} ms",
            timeout.as_millis()
        )),
        UpstreamConnectError::Initialize(error) => match error.as_ref() {
            ClientInitializeError::ConnectionClosed(message) => LaunchError::backend_exited(
                format!("worker exited before the MCP handshake completed: {message}"),
            ),
            ClientInitializeError::TransportError { error, context } => {
                LaunchError::backend_exited(format!(
                    "worker transport closed during the MCP handshake ({context}): {error}"
                ))
            }
            other => LaunchError::start_failed(format!("worker MCP handshake failed: {other}")),
        },
        other => LaunchError::start_failed(format!("worker MCP handshake failed: {other}")),
    }
}

fn worker_server_info(peer: &rmcp::service::Peer<rmcp::RoleClient>) -> WorkerServerInfo {
    let info = peer.peer_info();
    let server = info
        .as_ref()
        .and_then(|info| info.server_info.as_ref())
        .map(|server| (server.name.to_string(), server.version.to_string()));
    match server {
        Some((name, version)) => WorkerServerInfo { name, version },
        None => WorkerServerInfo {
            name: "unknown".to_owned(),
            version: "unknown".to_owned(),
        },
    }
}

/// 已就绪的 worker；持有 stdio 会话供 S3 转发使用。
pub struct WorkerHandle {
    pid: Option<u32>,
    tree: ProcessTree,
    child: tokio::sync::Mutex<Option<Child>>,
    mcp: Arc<SandboxMcp>,
    server: WorkerServerInfo,
    tools: Vec<String>,
    stop_timeout: Duration,
    stopped: AtomicBool,
    stop_serial: tokio::sync::Mutex<()>,
    /// macOS provider 的 `/private/tmp/peri-<suffix>`；停止确认后按 Bun 语义清理。
    macos_tmp: Option<PathBuf>,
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
        // 先取消上游客户端与所有进行中的 HTTP 会话；standalone 会清理 shell 任务后退出。
        self.mcp.shutdown();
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
            return self.settle_stop().await;
        }
        // SIGTERM 超时：整组 SIGKILL，再给一个较短的确认窗口。
        self.tree.terminate();
        if self.wait_for_group(KILL_GRACE).await {
            return self.settle_stop().await;
        }
        Err(WorkerStopError::unconfirmed(format!(
            "worker process group {} did not exit after SIGKILL",
            self.pid
                .map_or_else(|| "<unknown>".to_owned(), |pid| pid.to_string())
        )))
    }

    /// 整组退出后清理 macOS tmp（Bun `removeMacTmp`）；不可信目录拒绝删除并阻止
    /// 标记 stopped，让 manager 记录 `stop_incomplete`。
    async fn settle_stop(&self) -> Result<(), WorkerStopError> {
        if let Some(tmp) = self.macos_tmp.as_ref() {
            fs_guard::remove_macos_tmp(tmp)
                .map_err(|error| WorkerStopError::unconfirmed(error.message().to_owned()))?;
        }
        self.stopped.store(true, Ordering::Release);
        Ok(())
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
        self.tree.is_stopped()
    }
}

impl Worker for WorkerHandle {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(self.shutdown())
    }

    fn mcp(&self) -> Option<Arc<SandboxMcp>> {
        Some(Arc::clone(&self.mcp))
    }

    fn provider_version(&self) -> Option<String> {
        Some(self.mcp.provider_version().to_owned())
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
