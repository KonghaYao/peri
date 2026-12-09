//! `peri-swarm` process entry (S6b).
//!
//! Parses the deployment environment, opens the remote session store, and runs
//! the gateway plus (in Cluster) the Rivet registry until SIGINT or SIGTERM. A
//! missing or invalid remote configuration is a startup failure; the process
//! never degrades to a local SQLite store.
//!
//! OpenTelemetry is initialized once for both entries when the `telemetry`
//! feature is compiled. The guard installs the process subscriber (or keeps the
//! pre-telemetry fmt subscriber when OTLP is unset) and stays alive until the
//! entry has drained the gateway and closed both stores, so the final flush
//! happens after the store close.
//!
//! `--mini` selects Mini in every build; without `rivet` it is also the
//! default. A build without `telemetry` fails fast when the environment
//! explicitly asks for OTLP export instead of silently exporting nothing.

use std::ffi::OsStr;
use std::fmt::Display;
use std::process::ExitCode;

#[cfg(all(feature = "rivet", not(feature = "telemetry")))]
use peri_swarm::bootstrap::run;
#[cfg(not(feature = "telemetry"))]
use peri_swarm::bootstrap::run_mini;
#[cfg(feature = "telemetry")]
use peri_swarm::bootstrap::run_mini_with_process_telemetry;
#[cfg(all(feature = "rivet", feature = "telemetry"))]
use peri_swarm::bootstrap::run_with_process_telemetry;
use peri_swarm::bootstrap::{vault_drain_from_env, vault_rekey_from_env, BootstrapConfig};
use peri_swarm::domain::LogicalId;
use peri_swarm::store::VaultRekeyOutcome;
#[cfg(feature = "telemetry")]
use peri_swarm::telemetry::{self, TelemetryMode};

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mini = match args.next().as_deref() {
        Some(command) if command == OsStr::new("vault-rekey") => {
            if args.next().is_some() {
                return failed("vault-rekey 不接受参数");
            }
            return rekey();
        }
        Some(command) if command == OsStr::new("vault-drain") => {
            let Some(id) = args.next().and_then(|id| id.into_string().ok()) else {
                return failed("用法：peri-swarm vault-drain <logical-id>");
            };
            if args.next().is_some() {
                return failed("用法：peri-swarm vault-drain <logical-id>");
            }
            return match LogicalId::parse(&id) {
                Ok(id) => drain(id),
                Err(error) => failed(error),
            };
        }
        Some(command) if command == OsStr::new("--mini") && args.next().is_none() => true,
        Some(_) => return failed("usage: peri-swarm [--mini]"),
        None => !cfg!(feature = "rivet"),
    };

    // 精简构建没有导出能力：显式配了 endpoint 就是配置错误，不能静默无遥测。
    // 错误只列变量名，不回显地址（地址可能带 userinfo）。
    #[cfg(not(feature = "telemetry"))]
    if let Some(variable) =
        peri_swarm::telemetry_env::export_requested(|name| std::env::var(name).ok())
    {
        return failed(format!(
            "{variable} requests OTLP export, but this build has no `telemetry` feature; \
             rebuild with the feature enabled or unset the variable"
        ));
    }

    let config = if mini {
        BootstrapConfig::from_env_for_mini()
    } else {
        BootstrapConfig::from_env()
    };
    let config = match config {
        Ok(config) => config,
        Err(error) => return failed(error),
    };
    if let Some(name) = config.vaults.key_env_name() {
        // 在单线程入口移除目标变量；禁用时也不让残留的值被子进程继承。
        std::env::remove_var(name);
    }
    // 显式 OTLP 配置非法时在构建 provider 之前失败；未配置 endpoint 的本地
    // 模式不受影响，错误只含变量名与固定原因。
    #[cfg(feature = "telemetry")]
    if let Err(error) = telemetry::validate_from_env() {
        return failed(error);
    }
    serve(config, mini)
}

/// Serve with one telemetry initialization for Mini and Cluster.
#[tokio::main]
async fn serve(config: BootstrapConfig, mini: bool) -> ExitCode {
    if mini {
        return serve_mini(config).await;
    }
    serve_cluster(config).await
}

#[cfg(feature = "telemetry")]
async fn serve_mini(config: BootstrapConfig) -> ExitCode {
    let guard = telemetry::init(TelemetryMode::Mini);
    let result = run_mini_with_process_telemetry(config, guard.process_telemetry()).await;
    // The entry closed both stores before returning; only then flush.
    drop(guard);
    exit(result)
}

#[cfg(not(feature = "telemetry"))]
async fn serve_mini(config: BootstrapConfig) -> ExitCode {
    let _ = tracing_subscriber::fmt().try_init();
    exit(run_mini(config).await)
}

#[cfg(all(feature = "rivet", feature = "telemetry"))]
async fn serve_cluster(config: BootstrapConfig) -> ExitCode {
    let guard = telemetry::init(TelemetryMode::Cluster);
    let result = run_with_process_telemetry(config, guard.process_telemetry()).await;
    // The entry closed both stores before returning; only then flush.
    drop(guard);
    exit(result)
}

#[cfg(all(feature = "rivet", not(feature = "telemetry")))]
async fn serve_cluster(config: BootstrapConfig) -> ExitCode {
    let _ = tracing_subscriber::fmt().try_init();
    exit(run(config).await)
}

#[cfg(not(feature = "rivet"))]
async fn serve_cluster(config: BootstrapConfig) -> ExitCode {
    let _ = config;
    failed("cluster mode requires the `rivet` feature; start with --mini")
}

fn exit(result: Result<(), impl Display>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(error),
    }
}

#[tokio::main]
async fn rekey() -> ExitCode {
    match vault_rekey_from_env().await {
        Ok(VaultRekeyOutcome::Applied) => {
            eprintln!("peri-swarm: Vault 密文换钥已确认");
            ExitCode::SUCCESS
        }
        Ok(VaultRekeyOutcome::NoCiphertext) => {
            eprintln!("peri-swarm: 无 Vault 密文需要换钥；只需切换部署配置");
            ExitCode::SUCCESS
        }
        Err(error) => failed(error),
    }
}

#[tokio::main]
async fn drain(id: LogicalId) -> ExitCode {
    match vault_drain_from_env(&id).await {
        Ok(()) => {
            eprintln!("peri-swarm: Vault 会话排空已确认；保留原 root 和挂载代");
            ExitCode::SUCCESS
        }
        Err(error) => failed(error),
    }
}

fn failed(error: impl Display) -> ExitCode {
    // stderr 不受 RUST_LOG 过滤，启动或维护失败始终可见。
    eprintln!("peri-swarm: {error}");
    ExitCode::FAILURE
}
