//! `peri-sandbox` 进程入口。
//!
//! 子命令分派在**初始化 Tokio 之前**完成：`mcp-start` 与将来的
//! `--srt-apply-seccomp` 要在 exec/隔离前拿到干净的进程状态，不能在 runtime 里
//! 二次进入。`mcp-start` 是 worker 的隐藏入口（固定 Workspace 能力 + stdio），
//! 由 `direct` launcher 用 `current_exe()` 拉起。
//!
//! 退出码：`serve`/`doctor` 失败 1（`doctor` 自检不通过同为 1，与 Bun `cli.ts`
//! 一致），用法错误与未实现入口 2；`mcp-start` 运行期失败 1。

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use peri_sandbox::admin::{router, AdminState};
use peri_sandbox::bindings::BindingsStore;
use peri_sandbox::config::{prepare_sandboxes_root, ServeConfig};
use peri_sandbox::errors::{ErrorCode, SwarmError};
use peri_sandbox::idle::{sweep_interval, Sweeper};
use peri_sandbox::lifecycle::launch::{srt_runtime_for_provider, SRT_CLI_ENV, SRT_SECCOMP_FLAG};
use peri_sandbox::lifecycle::provider::{selection_from_env, ProviderKind};
use peri_sandbox::lifecycle::worker::{ProcessLauncher, WorkerLauncher};
use peri_sandbox::lifecycle::{select_provider, Manager, ManagerConfig};
use peri_sandbox::mcp_start;

const USAGE: &str = "用法：
  peri-sandbox serve                启动普通 TCP 服务
  peri-sandbox doctor               打印宿主与配置自检 JSON
  peri-sandbox mcp-start <args>     沙箱内 Workspace MCP（worker 隐藏入口）
  peri-sandbox --srt-apply-seccomp   SRT seccomp helper（SRT PR 实现）";

const DEFAULT_LOG_FILTER: &str = "peri_sandbox=info";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if command == OsStr::new("--help") || command == OsStr::new("-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    // 内部子命令先于参数校验分派：它们的 argv 由 SRT / worker 启动方定义。
    if command == OsStr::new("mcp-start") {
        let raw: Vec<OsString> = args.collect();
        return match mcp_start::parse_args(&raw) {
            Ok(options) => match mcp_start::run(options) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failed(&error),
            },
            Err(error) => {
                eprintln!("peri-sandbox: {error}\n{USAGE}");
                ExitCode::from(2)
            }
        };
    }
    if command == OsStr::new(SRT_SECCOMP_FLAG) {
        return not_implemented(SRT_SECCOMP_FLAG, "SRT 库入口 PR");
    }
    if args.next().is_some() {
        eprintln!("peri-sandbox: {command:?} 不接受参数\n{USAGE}");
        return ExitCode::from(2);
    }
    if command == OsStr::new("serve") {
        return serve();
    }
    if command == OsStr::new("doctor") {
        return doctor();
    }
    eprintln!(
        "peri-sandbox: 未知子命令 {}\n{USAGE}",
        command.to_string_lossy()
    );
    ExitCode::from(2)
}

fn serve() -> ExitCode {
    init_tracing();
    let config = match ServeConfig::from_env() {
        Ok(config) => config,
        Err(error) => return failed(&error),
    };
    let root = match prepare_sandboxes_root(&config.sandboxes_root) {
        Ok(root) => root,
        Err(error) => return failed(&error),
    };
    // 绑定文件在 runtime 之前同步读一次：损坏或权限过宽的 `bindings.json`
    // 使服务直接起不来，与 Bun 构造函数抛错一致。
    let bindings = match BindingsStore::load(&root) {
        Ok(bindings) => bindings,
        Err(error) => return failed(&error),
    };
    let selection = selection_from_env();
    let provider = match select_provider(std::env::consts::OS, &selection) {
        Ok(provider) => provider,
        Err(error) => return failed(&error),
    };
    // `direct` 不读取 SRT CLI：非法值不得阻塞无隔离 provider（doctor 同义）。
    let srt_value = std::env::var_os(SRT_CLI_ENV);
    let srt = match srt_runtime_for_provider(provider, srt_value.as_deref()) {
        Ok(srt) => srt,
        Err(error) => return failed(&error),
    };
    let launcher = match ProcessLauncher::new(provider, srt.clone()) {
        Ok(launcher) => Arc::new(launcher),
        Err(error) => return failed(&error),
    };
    let worker_launcher: Arc<dyn WorkerLauncher> = launcher.clone();
    if provider != ProviderKind::Direct && srt.is_none() {
        // 不回落 direct：选择结果与 argv 必须一致。缺少 SRT CLI 时每个 ensure 都会
        // 以 start_failed 明确失败；doctor 会把这一项报成 unsupported。
        tracing::warn!(
            event = "swarm_provider_unconfigured",
            provider = provider.as_str(),
            launcher = "srt",
            "isolation provider is selected but its SRT CLI is not configured; starts will fail"
        );
    }
    let manager = match Manager::new(ManagerConfig {
        root: root.clone(),
        bindings: Arc::new(bindings),
        idle_ms: config.idle_ms,
        launcher: worker_launcher,
    }) {
        Ok(manager) => manager,
        Err(error) => return failed(&error),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return failed(&format!("cannot build the Tokio runtime: {error}"));
        }
    };
    // 冷态快照始终用同一二进制的 direct 形状：它不是沙箱实例，不经过隔离 provider。
    let cold_launcher = launcher.direct_copy();
    match runtime.block_on(serve_until_shutdown(config, root, manager, cold_launcher)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

async fn serve_until_shutdown(
    config: ServeConfig,
    root: PathBuf,
    manager: Manager,
    cold_launcher: ProcessLauncher,
) -> Result<(), SwarmError> {
    // 冷态工具面在开始监听前取一次；失败直接拒绝启动（快照是 MCP 的对外契约）。
    let cold = peri_sandbox::mcp::cold::ColdSnapshot::load_for_service(&cold_launcher).await?;
    let addresses = config.bind.socket_addrs()?;
    let listener = tokio::net::TcpListener::bind(addresses.as_slice())
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("cannot bind {}: {error}", config.bind.display()),
            )
        })?;
    let display = config.bind.display();
    let url = format!("http://{display}");
    let interval_ms = sweep_interval(config.idle_ms)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let sweeper = Sweeper::spawn(manager.clone(), config.idle_ms);
    tracing::info!(
        event = "swarm_server_listening",
        url = %url,
        sandboxes_root = %root.display(),
        auth = config.token.is_some(),
        idle_ms = config.idle_ms,
        idle_sweep_interval_ms = interval_ms,
        pid = std::process::id(),
        "swarm server listening"
    );
    let state = AdminState::with_cold_snapshot(
        Arc::new(manager.clone()),
        config.token,
        display,
        Arc::new(cold),
    );
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::InternalError,
                format!("http server failed: {error}"),
            )
        })?;
    if let Some(sweeper) = sweeper {
        sweeper.stop().await;
    }
    // 关闭所有 worker；任何无法证实的停止都只记日志，避免退出路径卡住。
    for error in manager.close_all().await {
        tracing::error!(error = %error, "sandbox did not close cleanly during shutdown");
    }
    tracing::info!(
        event = "swarm_server_stopping",
        pid = std::process::id(),
        "swarm server stopped"
    );
    Ok(())
}

fn doctor() -> ExitCode {
    let report = peri_sandbox::doctor::run();
    match serde_json::to_string_pretty(&report) {
        Ok(text) => println!("{text}"),
        Err(error) => return failed(&format!("cannot render the doctor report: {error}")),
    }
    if report.supported {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn failed(error: &impl std::fmt::Display) -> ExitCode {
    // stderr 不受 RUST_LOG 过滤，启动失败始终可见。
    eprintln!("peri-sandbox: {error}");
    tracing::error!(error = %error, "peri-sandbox failed");
    ExitCode::FAILURE
}

fn not_implemented(command: &str, owner: &str) -> ExitCode {
    eprintln!("peri-sandbox: {command} 尚未实现（{owner}）。");
    ExitCode::from(2)
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER));
    let _ = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .try_init();
}

/// SIGINT 或 SIGTERM 触发优雅关闭；Windows 只有 Ctrl-C。
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
