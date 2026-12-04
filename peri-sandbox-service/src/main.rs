//! `peri-sandbox` 进程入口。
//!
//! 子命令分派在**初始化 Tokio 之前**完成：`mcp-start` 与
//! `--srt-apply-seccomp` 要在 exec/隔离前拿到干净的进程状态，不能在 runtime 里
//! 二次进入。`mcp-start` 是 worker 的隐藏入口（固定 Workspace 能力 + stdio），
//! 由 `direct` launcher 用 `current_exe()` 拉起。
//!
//! 服务自检失败与运行期失败退出 1；未知命令退出 2。

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use peri_sandbox::config::{
    home_dir, prepare_sandboxes_root, resolve_sandboxes_root, ServeConfig, ROOT_ENV,
};
use peri_sandbox::errors::{ErrorCode, SwarmError};
use peri_sandbox::idle::{sweep_interval, Sweeper};
use peri_sandbox::lifecycle::launch::{service_runtime, EMBEDDED_SRT_COMMAND, SRT_SECCOMP_FLAG};
use peri_sandbox::lifecycle::provider::service_selection;
use peri_sandbox::lifecycle::worker::ProcessLauncher;
use peri_sandbox::lifecycle::{select_provider, Manager};
use peri_sandbox::mcp_start;
use tokio_util::sync::CancellationToken;

const USAGE: &str = "用法：
  peri-sandbox init [--settings PATH] [--sandboxes-root ABS]
  peri-sandbox run [--stdio] [--sandbox-id ID | --session-key KEY] [--workspace ABS]
      [--settings PATH] [--sandboxes-root ABS] [--profile NAME | --profile-json JSON]
      [--port N] [--startup-timeout-ms N] [--stop-timeout-ms N] [--bash-calls N]
      [--min-free-bytes N] [--disabled-srt]
  peri-sandbox delete (--sandbox-id ID | --session-key KEY) [--settings PATH] [--sandboxes-root ABS]
  peri-sandbox doctor --local [--settings PATH] [--sandboxes-root ABS] [--disabled-srt]
  peri-sandbox serve  [--disabled-srt]  启动普通 TCP 服务
  peri-sandbox doctor [--disabled-srt]  打印宿主与配置自检 JSON
  peri-sandbox import-bindings [--disabled-srt]  停机导入旧目录登记
  peri-sandbox compose-nodes -f <herdr-compose.yml>  由 compose ports 生成 NODES_FILE
  peri-sandbox mcp-start <args>     沙箱内 Workspace MCP（worker 隐藏入口）
  peri-sandbox --srt-apply-seccomp   SRT seccomp helper";

const DEFAULT_LOG_FILTER: &str = "peri_sandbox=info";

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let argv0 = args
        .next()
        .unwrap_or_else(|| OsString::from("peri-sandbox"));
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
    if command == OsStr::new(EMBEDDED_SRT_COMMAND) {
        return run_srt(std::iter::once(argv0).chain(args));
    }
    if command == OsStr::new(SRT_SECCOMP_FLAG) {
        return run_srt([argv0, command].into_iter().chain(args));
    }
    let args: Vec<_> = args.collect();
    if args
        .iter()
        .any(|arg| matches!(arg.to_str(), Some("--help" | "-h")))
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if command == OsStr::new("compose-nodes") {
        return compose_nodes(args);
    }
    let local_doctor = command == OsStr::new("doctor")
        && args.iter().any(|arg| {
            matches!(
                arg.to_str(),
                Some("--local" | "--settings" | "--sandboxes-root")
            )
        });
    if matches!(command.to_str(), Some("init" | "run" | "delete")) || local_doctor {
        #[cfg(unix)]
        return local(command.to_str().expect("known command"), args);
        #[cfg(not(unix))]
        return failed(&"local sandbox requires Unix");
    }
    if ["serve", "doctor", "import-bindings"]
        .iter()
        .any(|name| command == OsStr::new(name))
    {
        let mut args = args.into_iter();
        let disabled_srt = match (args.next(), args.next()) {
            (None, None) => false,
            (Some(flag), None) if flag == OsStr::new("--disabled-srt") => true,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        };
        return match command.to_str() {
            Some("serve") => serve(disabled_srt),
            Some("doctor") => doctor(disabled_srt),
            _ => import_bindings(disabled_srt),
        };
    }
    eprintln!(
        "peri-sandbox: 未知子命令 {}\n{USAGE}",
        command.to_string_lossy()
    );
    ExitCode::from(2)
}

fn compose_nodes(args: Vec<OsString>) -> ExitCode {
    let mut file: Option<PathBuf> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == OsStr::new("-f") || arg == OsStr::new("--file") {
            index += 1;
            let Some(path) = args.get(index) else {
                eprintln!("peri-sandbox compose-nodes: missing value for -f\n{USAGE}");
                return ExitCode::from(2);
            };
            file = Some(PathBuf::from(path));
        } else if let Some(path) = arg.to_str().and_then(|text| {
            text.strip_prefix("--file=")
                .or_else(|| text.strip_prefix("-f="))
        }) {
            if path.is_empty() {
                eprintln!("peri-sandbox compose-nodes: missing value for -f\n{USAGE}");
                return ExitCode::from(2);
            }
            file = Some(PathBuf::from(path));
        } else if file.is_none() {
            file = Some(PathBuf::from(arg));
        } else {
            eprintln!("peri-sandbox compose-nodes: unexpected argument\n{USAGE}");
            return ExitCode::from(2);
        }
        index += 1;
    }
    let Some(path) = file else {
        eprintln!("peri-sandbox compose-nodes: need herdr-compose.yml path\n{USAGE}");
        return ExitCode::from(2);
    };
    match peri_sandbox::v1::compose_inventory::inventory_from_compose_path(&path) {
        Ok(nodes) => {
            print!(
                "{}",
                peri_sandbox::v1::compose_inventory::render_nodes_file(&nodes)
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("peri-sandbox compose-nodes: {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn local(command: &str, args: impl IntoIterator<Item = OsString>) -> ExitCode {
    // The SDK reserves stdout for one ready frame. Only opt into worker
    // diagnostics, even when the host also enables verbose HTTP tracing.
    if std::env::var("RUST_LOG")
        .ok()
        .and_then(|value| value.parse::<tracing_subscriber::filter::Targets>().ok())
        .is_some_and(|targets| targets.would_enable("peri_sandbox::worker", &tracing::Level::DEBUG))
    {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter("off,peri_sandbox::worker=debug")
            .try_init();
    }
    match peri_sandbox::local::execute(command, args, shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "{}",
                serde_json::json!({"code":error.code().as_str(), "message":error.message()})
            );
            ExitCode::FAILURE
        }
    }
}

fn run_srt(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let output = srt::run_os(args);
    let _ = std::io::stdout().write_all(output.stdout.as_bytes());
    let _ = std::io::stderr().write_all(output.stderr.as_bytes());
    ExitCode::from(u8::try_from(output.code).unwrap_or(1))
}

#[tokio::main(flavor = "current_thread")]
async fn import_bindings(disabled_srt: bool) -> ExitCode {
    init_tracing();
    let root_setting = std::env::var(ROOT_ENV).ok();
    let root = match resolve_sandboxes_root(root_setting.as_deref(), home_dir().as_deref())
        .and_then(|root| prepare_sandboxes_root(&root))
    {
        Ok(root) => root,
        Err(error) => return failed(&error),
    };
    match peri_sandbox::v1::import_bindings(root, disabled_srt).await {
        Ok(count) => {
            tracing::info!(count, "legacy sandbox bindings imported");
            ExitCode::SUCCESS
        }
        Err(error) => failed(&error),
    }
}

fn serve(disabled_srt: bool) -> ExitCode {
    init_tracing();
    let config = match ServeConfig::from_env() {
        Ok(config) => config,
        Err(error) => return failed(&error),
    };
    let root = match prepare_sandboxes_root(&config.sandboxes_root) {
        Ok(root) => root,
        Err(error) => return failed(&error),
    };
    let inventory = std::env::var_os("PERI_SANDBOX_NODES_FILE").map(PathBuf::from);
    let launcher = if inventory.is_none() {
        match process_launcher(disabled_srt) {
            Ok(launcher) => Some(Arc::new(launcher)),
            Err(error) => return failed(&error),
        }
    } else {
        None
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return failed(&format!("cannot build the Tokio runtime: {error}")),
    };
    match runtime.block_on(serve_until_shutdown(
        config,
        root,
        launcher,
        inventory,
        disabled_srt,
    )) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

fn process_launcher(disabled_srt: bool) -> Result<ProcessLauncher, SwarmError> {
    let selection = service_selection(std::env::consts::OS, disabled_srt)?;
    let provider = select_provider(std::env::consts::OS, &selection)?;
    let executable = std::env::current_exe().map_err(|error| {
        SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("cannot locate service binary: {error}"),
        )
    })?;
    let srt = service_runtime(provider, None, &executable)?;
    let settings = peri_sandbox::settings::load_from_env()?.settings;
    let launcher = ProcessLauncher::new(provider, srt)
        .map_err(|error| SwarmError::new(error.code().as_error_code(), error.message()))?;
    Ok(launcher.with_settings(settings))
}

async fn serve_until_shutdown(
    config: ServeConfig,
    root: PathBuf,
    launcher: Option<Arc<ProcessLauncher>>,
    inventory: Option<PathBuf>,
    disabled_srt: bool,
) -> Result<(), peri_sandbox::v1::Problem> {
    let display = config.bind.display();
    let url = std::env::var("PERI_SANDBOX_PUBLIC_BASE_URL")
        .unwrap_or_else(|_| format!("http://{display}"));
    #[cfg(target_os = "linux")]
    let vault = peri_sandbox::vault::VaultService::from_env(
        &root,
        Some(config.token.clone()),
        config.idle_ms,
        disabled_srt,
    )
    .map_err(|error| {
        SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("Vault startup failed: {error}"),
        )
    })?;
    #[cfg(not(target_os = "linux"))]
    if std::env::var_os("PERI_SANDBOX_VAULT_ROOT").is_some()
        || std::env::var_os(peri_sandbox_protocol::VAULT_SOCKET_ENV).is_some()
    {
        return Err(SwarmError::new(
            ErrorCode::UnsupportedEnvironment,
            "Vault needs Linux cgroup v2",
        )
        .into());
    }
    let (app, manager) = if let Some(inventory) = inventory {
        if std::env::var_os("PERI_SANDBOX_NODE_ID").is_some() {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                "controller and executor modes are mutually exclusive",
            )
            .into());
        }
        let app = peri_sandbox::v1::cluster::app(
            root.clone(),
            &inventory,
            Some(config.token),
            url.clone(),
            disabled_srt,
        )
        .await?;
        (app, None)
    } else {
        let launcher = launcher.expect("standalone service has a launcher");
        let (app, manager) = peri_sandbox::v1::app(
            root.clone(),
            config.idle_ms,
            launcher,
            disabled_srt,
            Some(config.token),
            url.clone(),
        )
        .await?;
        (app, Some(manager))
    };
    let addresses = config.bind.socket_addrs()?;
    let listener = tokio::net::TcpListener::bind(addresses.as_slice())
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("cannot bind {}: {error}", config.bind.display()),
            )
        })?;
    let interval_ms = sweep_interval(config.idle_ms)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let sweeper = manager
        .as_ref()
        .and_then(|manager| Sweeper::spawn(manager.clone(), config.idle_ms));
    tracing::info!(
        event = "swarm_server_listening",
        url = %url,
        sandboxes_root = %root.display(),
        auth = true,
        idle_ms = config.idle_ms,
        idle_sweep_interval_ms = interval_ms,
        pid = std::process::id(),
        "swarm server listening"
    );
    let drain_manager = manager.clone();
    let stopping = CancellationToken::new();
    #[cfg(target_os = "linux")]
    let vault_task = vault.map(|vault| tokio::spawn(vault.serve(stopping.clone())));
    let drain_signal = stopping.clone();
    let outcome = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => drain_signal.cancel(),
                _ = drain_signal.cancelled() => {}
            }
            // Close active MCP streams before axum waits for them to drain.
            if let Some(manager) = drain_manager {
                tokio::spawn(async move { close_workers(&manager).await });
            }
        })
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::InternalError,
                format!("http server failed: {error}"),
            )
        });
    stopping.cancel();
    if let Some(sweeper) = sweeper {
        sweeper.stop().await;
    }
    // 关闭所有 worker；任何无法证实的停止都只记日志，避免退出路径卡住。
    if let Some(manager) = manager {
        close_workers(&manager).await;
    }
    #[cfg(target_os = "linux")]
    if let Some(task) = vault_task {
        task.await.ok().and_then(Result::ok).ok_or_else(|| {
            SwarmError::new(
                ErrorCode::StopIncomplete,
                "Vault runtime shutdown was not confirmed",
            )
        })?;
    }
    outcome?;
    tracing::info!(
        event = "swarm_server_stopping",
        pid = std::process::id(),
        "swarm server stopped"
    );
    Ok(())
}

async fn close_workers(manager: &Manager) {
    for error in manager.close_all().await {
        tracing::error!(error = %error, "sandbox did not close cleanly during shutdown");
    }
}

fn doctor(disabled_srt: bool) -> ExitCode {
    let report = peri_sandbox::doctor::run(disabled_srt);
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
