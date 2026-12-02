//! `peri-sandbox` 进程入口。
//!
//! 子命令分派在**初始化 Tokio 之前**完成：`--srt-apply-seccomp` 与 `mcp-start`
//! 将来要在 exec/隔离前拿到干净的进程状态，不能在 runtime 里二次进入。
//! S1 只实现 `serve` 与 `doctor`；另外两个入口返回明确的“尚未实现”错误。
//!
//! 退出码：`serve`/`doctor` 失败 1（`doctor` 自检不通过同为 1，与 Bun `cli.ts`
//! 一致），用法错误与未实现入口 2。

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use peri_sandbox::admin::{router, AdminState};
use peri_sandbox::bindings::BindingsStore;
use peri_sandbox::config::{prepare_sandboxes_root, ServeConfig};
use peri_sandbox::errors::{ErrorCode, SwarmError};

const USAGE: &str = "用法：
  peri-sandbox serve                启动普通 TCP 服务
  peri-sandbox doctor               打印宿主与配置自检 JSON
  peri-sandbox mcp-start <args>     沙箱内 Workspace MCP（S2 实现）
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
        return not_implemented("mcp-start", "S2");
    }
    if command == OsStr::new("--srt-apply-seccomp") {
        return not_implemented("--srt-apply-seccomp", "SRT 库入口 PR");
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
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return failed(&format!("cannot build the Tokio runtime: {error}"));
        }
    };
    match runtime.block_on(serve_until_shutdown(config, root, bindings)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

async fn serve_until_shutdown(
    config: ServeConfig,
    root: PathBuf,
    bindings: BindingsStore,
) -> Result<(), SwarmError> {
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
    tracing::info!(
        event = "swarm_server_listening",
        url = %url,
        sandboxes_root = %root.display(),
        auth = config.token.is_some(),
        idle_ms = config.idle_ms,
        pid = std::process::id(),
        "swarm server listening"
    );
    let state = AdminState::new(root, Arc::new(bindings), config.token, display);
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::InternalError,
                format!("http server failed: {error}"),
            )
        })?;
    tracing::info!(event = "swarm_server_stopping", "swarm server stopped");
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
    eprintln!("peri-sandbox: {command} 尚未实现（{owner}）；S1 只交付 serve 与 doctor。");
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
