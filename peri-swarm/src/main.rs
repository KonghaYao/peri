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
//!
//! `check-config` is a separate read-only command: it prints one report to
//! stdout (`--json` for the stable schema) and exits 1 only when a check blocks
//! startup or a baseline regression is found. It never binds a port, opens a
//! migration or starts telemetry.

use std::process::ExitCode;

use peri_swarm::bootstrap::cli::{self, CheckConfigArgs, Command, ServeMode};
#[cfg(all(feature = "rivet", not(feature = "telemetry")))]
use peri_swarm::bootstrap::run;
#[cfg(not(feature = "telemetry"))]
use peri_swarm::bootstrap::run_mini;
#[cfg(feature = "telemetry")]
use peri_swarm::bootstrap::run_mini_with_process_telemetry;
#[cfg(all(feature = "rivet", feature = "telemetry"))]
use peri_swarm::bootstrap::run_with_process_telemetry;
use peri_swarm::bootstrap::{vault_drain_from_env, vault_rekey_from_env, BootstrapConfig};
use peri_swarm::config_check::{
    self, render_comparison_text, render_json, render_text, CheckMode, CheckOptions,
};
use peri_swarm::domain::LogicalId;
use peri_swarm::store::VaultRekeyOutcome;
#[cfg(feature = "telemetry")]
use peri_swarm::telemetry::{self, TelemetryMode};

fn main() -> ExitCode {
    match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::VaultRekey) => rekey(),
        Ok(Command::VaultDrain(id)) => drain(id),
        Ok(Command::Serve { mode }) => serve_command(mode),
        Ok(Command::CheckConfig(args)) => check_config(args),
        Err(error) => failed(error),
    }
}

fn serve_command(mode: ServeMode) -> ExitCode {
    let mini = mode.is_mini();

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

/// Print the preflight report. Reports go to stdout; comparison diagnostics and
/// baseline errors go to stderr so `--json` stays machine-readable.
#[tokio::main]
async fn check_config(args: CheckConfigArgs) -> ExitCode {
    let options = CheckOptions {
        mode: if args.mini {
            CheckMode::Mini
        } else {
            CheckMode::Cluster
        },
        probe: args.probe,
        compare: args.compare,
    };
    let outcome = config_check::run_from_env(options).await;
    if args.json {
        println!("{}", render_json(&outcome.report));
        if let Some(comparison) = &outcome.comparison {
            eprint!("{}", render_comparison_text(comparison));
        }
    } else {
        print!("{}", render_text(&outcome.report));
        if let Some(comparison) = &outcome.comparison {
            print!("{}", render_comparison_text(comparison));
        }
    }
    if let Some(error) = &outcome.comparison_error {
        eprintln!("peri-swarm: {error}");
    }
    ExitCode::from(outcome.exit_code)
}

fn exit(result: Result<(), impl std::fmt::Display>) -> ExitCode {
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

fn failed(error: impl std::fmt::Display) -> ExitCode {
    // stderr 不受 RUST_LOG 过滤，启动或维护失败始终可见。
    eprintln!("peri-swarm: {error}");
    ExitCode::FAILURE
}
