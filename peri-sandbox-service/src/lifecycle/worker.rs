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

use std::collections::VecDeque;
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
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio_util::sync::CancellationToken;

use crate::errors::ErrorCode;
use crate::lifecycle::fs_guard;
use crate::lifecycle::launch::{
    apply_launch_environment, layout_for, plan_for, plan_with_layout, LaunchPlan, SandboxLayout,
    SrtRuntime, SystemdLimits,
};
use crate::lifecycle::policy;
use crate::lifecycle::provider::ProviderKind;
use crate::mcp::backend::SandboxMcp;
use crate::settings::{Profile, Settings};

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
    /// 启动后的执行范围尚无退出证明。
    StopIncomplete,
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
            Self::StopIncomplete => ErrorCode::StopIncomplete,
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

    pub(crate) fn stop_incomplete(message: impl Into<String>) -> Self {
        Self {
            code: LaunchFailureCode::StopIncomplete,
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

    /// 在消息后追加诊断细节（仅启动失败路径使用）。
    fn with_detail(self, detail: impl std::fmt::Display) -> Self {
        Self {
            code: self.code,
            message: format!("{} ({detail})", self.message),
        }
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

/// 启动报告与 worker 就绪信息。
#[derive(Debug, Clone)]
pub struct LaunchedWorker {
    /// 已就绪的 worker。
    pub worker: Arc<dyn Worker>,
    /// `initialize` 的 `serverInfo`。
    pub server: WorkerServerInfo,
    /// `tools/list` 的工具名。
    pub tools: Vec<String>,
}

/// 平台 launcher：argv 由 [`plan_for`] 唯一产出，停止统一走 [`ProcessTree`]。
#[derive(Debug, Clone)]
pub struct ProcessLauncher {
    provider: ProviderKind,
    executable: PathBuf,
    srt: Option<SrtRuntime>,
    profile: Option<Profile>,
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
            profile: None,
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
            profile: None,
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

    pub fn with_settings(mut self, settings: Option<Settings>) -> Self {
        let Some(settings) = settings else {
            return self;
        };
        if let Some(timeout) = settings.startup_timeout_ms {
            self.startup_timeout = Duration::from_millis(timeout);
        }
        if let Some(timeout) = settings.stop_timeout_ms {
            self.stop_timeout = Duration::from_millis(timeout);
        }
        let profile = settings
            .default_profile
            .as_ref()
            .and_then(|name| settings.profiles.get(name))
            .or_else(|| settings.profiles.values().next())
            .cloned();
        if let Some(profile) = &profile {
            self.limits = SystemdLimits {
                memory_max: profile.memory_max.clone(),
                tasks_max: profile.tasks_max,
                cpu_quota: profile.cpu_quota.clone(),
            };
        }
        self.profile = profile;
        self
    }

    /// 同一二进制、同一超时的 `direct` 副本（冷态快照不经过隔离 provider）。
    #[must_use]
    pub fn direct_copy(&self) -> Self {
        Self {
            provider: ProviderKind::Direct,
            executable: self.executable.clone(),
            srt: None,
            profile: None,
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

    #[cfg(target_os = "linux")]
    pub(crate) fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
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
        self.start_with_scope(
            spec,
            #[cfg(target_os = "linux")]
            None,
        )
        .await
    }

    pub(crate) async fn start_with_scope(
        &self,
        spec: WorkerSpec,
        #[cfg(target_os = "linux")] vault: Option<crate::vault::launch::Setup>,
    ) -> Result<LaunchedWorker, LaunchError> {
        let layout = layout_for(self.provider, &spec)?;
        self.start_in_layout(
            spec,
            layout,
            None,
            CancellationToken::new(),
            #[cfg(target_os = "linux")]
            vault,
        )
        .await
    }

    #[cfg(unix)]
    pub(crate) async fn start_local(
        &self,
        spec: WorkerSpec,
        workspace: PathBuf,
        unit_prefix: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<LaunchedWorker, LaunchError> {
        let mut layout = layout_for(self.provider, &spec)?;
        layout.workspace = workspace;
        self.start_in_layout(
            spec,
            layout,
            unit_prefix,
            cancel,
            #[cfg(target_os = "linux")]
            None,
        )
        .await
    }

    async fn start_in_layout(
        &self,
        spec: WorkerSpec,
        layout: SandboxLayout,
        unit_prefix: Option<&str>,
        cancel: CancellationToken,
        #[cfg(target_os = "linux")] vault: Option<crate::vault::launch::Setup>,
    ) -> Result<LaunchedWorker, LaunchError> {
        let plan = plan_with_layout(
            self.provider,
            &spec,
            &self.executable,
            self.srt.as_ref(),
            &self.limits,
            &layout,
            unit_prefix,
        )?;
        let require_supervisor_exit = self.srt.as_ref().is_some_and(SrtRuntime::is_embedded);
        #[cfg(target_os = "linux")]
        if vault.is_some()
            && (plan.provider != ProviderKind::LinuxProcessGroup || !require_supervisor_exit)
        {
            return Err(crate::vault::launch::wrong_launcher());
        }
        fs_guard::prepare_layout(plan.provider, &layout).map_err(layout_error)?;
        if plan.provider != ProviderKind::Direct {
            if require_supervisor_exit {
                let paths = layout.clone();
                let executable = self.executable.clone();
                let profile = self.profile.clone();
                let provider = plan.provider;
                #[cfg(target_os = "linux")]
                let edit = vault.as_ref().map(|setup| setup.policy_edit());
                tokio::task::spawn_blocking(move || {
                    policy::write(&paths, &executable, provider, profile.as_ref(), |policy| {
                        #[cfg(target_os = "linux")]
                        if let Some(edit) = edit {
                            edit(policy);
                        }
                        #[cfg(not(target_os = "linux"))]
                        let _ = policy;
                    })
                })
                .await
                .map_err(|error| LaunchError::start_failed(error.to_string()))??;
            }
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
        #[cfg(target_os = "linux")]
        if let Some(setup) = vault.as_ref() {
            command.stderr(Stdio::null());
            setup.prepare_command(&mut command);
        }
        let mut tree = ProcessTree::try_new().map_err(|error| {
            LaunchError::start_failed(format!("cannot prepare the worker process tree: {error}"))
        })?;
        tree.prepare(&mut command);
        let cancelled = || LaunchError::start_failed("worker launch cancelled");
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let mut child = command.spawn().map_err(|error| {
            LaunchError::start_failed(format!(
                "cannot spawn the worker {}: {error}",
                plan.program.display()
            ))
        })?;
        #[cfg(target_os = "linux")]
        let vault_ca = vault.map(crate::vault::launch::Setup::send);
        if let Err(error) = tree.attach(&child) {
            tree.terminate();
            let _ = child.start_kill();
            return Err(LaunchError::start_failed(format!(
                "cannot attach the worker process tree: {error}"
            )));
        }
        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            return Err(abandon(child, tree, require_supervisor_exit, disconnected("stdin")).await);
        };
        let Some(stdout) = child.stdout.take() else {
            return Err(
                abandon(child, tree, require_supervisor_exit, disconnected("stdout")).await,
            );
        };
        let stderr = child.stderr.take().map(WorkerStderr::spawn);
        // worker 的 stdio 交给 rmcp 上游代理；外层固定 2026-07-28。
        let proxy = UpstreamProxy::new("workspace")
            .with_downstream_protocol_version(ProtocolVersion::V_2026_07_28);
        let connect = proxy.connect_upstream::<
            _,
            std::io::Error,
            rmcp::transport::async_rw::TransportAdapterAsyncRW,
        >((stdout, stdin), self.startup_timeout);
        let connected = tokio::select! {
            _ = cancel.cancelled() => Err(cancelled()),
            result = connect => result.map_err(|error| connect_error(error, self.startup_timeout)),
        };
        let connection = match connected {
            Ok(connection) => connection,
            Err(error) => {
                return Err(failed_launch(
                    abandon(child, tree, require_supervisor_exit, error).await,
                    stderr,
                )
                .await)
            }
        };
        let peer = connection.peer().clone();
        let listed = tokio::select! {
            _ = cancel.cancelled() => Err(cancelled()),
            result = tokio::time::timeout(self.startup_timeout, peer.list_tools(None)) => match result {
                Ok(Ok(result)) => Ok(result),
                Ok(Err(error)) => Err(LaunchError::backend_exited(format!("worker tools/list failed: {error}"))),
                Err(_) => Err(LaunchError::start_failed(format!(
                    "worker did not answer tools/list within {} ms", self.startup_timeout.as_millis()
                ))),
            },
        };
        let tools = match listed {
            Ok(result) => result,
            Err(error) => {
                connection.shutdown();
                return Err(failed_launch(
                    abandon(child, tree, require_supervisor_exit, error).await,
                    stderr,
                )
                .await);
            }
        };
        let server = worker_server_info(&peer);
        let tools: Vec<String> = tools
            .tools
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        let mcp = Arc::new(SandboxMcp::new(proxy, connection));
        let worker = Arc::new(WorkerHandle {
            pid,
            tree,
            child: tokio::sync::Mutex::new(Some(child)),
            #[cfg(target_os = "linux")]
            _vault_ca: vault_ca,
            require_supervisor_exit,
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
/// `direct`。内嵌模式在此之前生成策略，显式外置 CLI 使用其预置策略。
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
            "SRT policy is missing: {}",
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

/// worker stderr 的有界尾部：启动失败时随错误返回，正常启动只保留 debug 日志。
struct WorkerStderr {
    lines: Arc<std::sync::Mutex<VecDeque<String>>>,
    reader: tokio::task::JoinHandle<()>,
}

/// 尾部保留的行数与单行字符上限；超出部分截断，避免错误体被无关输出淹没。
const STDERR_TAIL_LINES: usize = 8;
const STDERR_LINE_CHARS: usize = 512;
/// 失败路径等待 reader 排空的窗口；超时后直接用已有尾部。
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

impl WorkerStderr {
    fn spawn(stderr: tokio::process::ChildStderr) -> Self {
        let lines = Arc::new(std::sync::Mutex::new(VecDeque::new()));
        let sink = Arc::clone(&lines);
        let reader = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = stderr.next_line().await {
                tracing::debug!(target: STDERR_TARGET, line = %line, "worker stderr");
                if line.trim().is_empty() {
                    continue;
                }
                let mut chars = line.chars();
                let mut text: String = chars.by_ref().take(STDERR_LINE_CHARS).collect();
                if chars.next().is_some() {
                    text.push('…');
                }
                if let Ok(mut tail) = sink.lock() {
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(text);
                }
            }
        });
        Self { lines, reader }
    }

    async fn finish(self) -> String {
        let Self { lines, reader } = self;
        let _ = tokio::time::timeout(STDERR_DRAIN_TIMEOUT, reader).await;
        let Ok(tail) = lines.lock() else {
            return String::new();
        };
        tail.iter().cloned().collect::<Vec<_>>().join(" | ")
    }
}

/// 启动失败统一出口：先追加有界 stderr 尾部，再记录 warn 日志。
async fn failed_launch(error: LaunchError, stderr: Option<WorkerStderr>) -> LaunchError {
    let error = match stderr {
        Some(stderr) => {
            let tail = stderr.finish().await;
            if tail.is_empty() {
                error
            } else {
                error.with_detail(format!("worker stderr: {tail}"))
            }
        }
        None => error,
    };
    tracing::warn!(target: STDERR_TARGET, detail = %error.message(), "sandbox worker launch failed");
    error
}

async fn abandon(
    mut child: Child,
    tree: ProcessTree,
    require_supervisor_exit: bool,
    error: LaunchError,
) -> LaunchError {
    if require_supervisor_exit {
        // SRT reaps bwrap and its host bridges in its normal exit path.
        terminate_gracefully(&tree, child.id());
        if let Some(status) = wait_for_scope(Some(&mut child), &tree, KILL_GRACE).await {
            tracing::warn!(target: STDERR_TARGET, %status, "worker supervisor exited");
            if status.code().is_some() {
                return error.with_detail(format!("worker {status}"));
            }
        }
    }
    tree.terminate();
    let waited = wait_for_scope(Some(&mut child), &tree, KILL_GRACE).await;
    if let Some(status) = waited.as_ref() {
        tracing::warn!(target: STDERR_TARGET, %status, "worker exited while abandoning the launch");
    }
    if require_supervisor_exit {
        let status = waited
            .as_ref()
            .map(|status| format!("; worker {status}"))
            .unwrap_or_default();
        return LaunchError::stop_incomplete(format!(
            "sandbox launch failed and its execution scope has no confirmed exit: {error}{status}"
        ));
    }
    match waited {
        Some(status) => error.with_detail(format!("worker {status}")),
        None => LaunchError::stop_incomplete(format!(
            "sandbox launch failed and its execution scope has no confirmed exit: {error}"
        )),
    }
}

fn terminate_gracefully(tree: &ProcessTree, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.filter(|_| !tree.is_stopped()) {
        // SAFETY: The worker was started as a separate process group by ProcessTree.
        unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        tree.terminate();
    }
}

async fn wait_for_scope(
    child: Option<&mut Child>,
    tree: &ProcessTree,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    // Reap the process concurrently. A zombie still keeps the group present.
    let (status, _) = tokio::time::timeout(timeout, async {
        tokio::join!(async { child?.wait().await.ok() }, tree.wait_for_exit())
    })
    .await
    .ok()?;
    status.filter(|_| tree.is_stopped())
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
    #[cfg(target_os = "linux")]
    _vault_ca: Option<tempfile::TempDir>,
    require_supervisor_exit: bool,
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
        terminate_gracefully(&self.tree, self.pid);
        let mut child = self.child.lock().await;
        if let Some(status) = wait_for_scope(child.as_mut(), &self.tree, self.stop_timeout).await {
            if !self.require_supervisor_exit || status.code().is_some() {
                return self.settle_stop().await;
            }
        }
        // SIGTERM 超时：整组 SIGKILL，再给一个较短的确认窗口。
        self.tree.terminate();
        let stopped = wait_for_scope(child.as_mut(), &self.tree, KILL_GRACE).await;
        if self.require_supervisor_exit {
            return Err(WorkerStopError::unconfirmed(
                "SRT supervisor did not confirm shutdown of the isolated worker and its host bridges",
            ));
        }
        if stopped.is_some() {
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
}

impl Worker for WorkerHandle {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(self.shutdown())
    }

    fn mcp(&self) -> Option<Arc<SandboxMcp>> {
        Some(Arc::clone(&self.mcp))
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
