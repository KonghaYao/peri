//! `peri-swarm` process entry (S6b).
//!
//! Parses the deployment environment, opens the remote session store, and runs
//! the gateway plus the Rivet registry until SIGINT or SIGTERM. A missing or
//! invalid remote configuration is a startup failure; the process never degrades
//! to a local SQLite store.
//!
//! OpenTelemetry is initialized before serving. The guard installs the process
//! subscriber (or keeps the pre-telemetry fmt subscriber when OTLP is unset) and
//! stays alive until `start()` has drained the gateway and closed both stores,
//! so the final flush happens after the store close.

use std::ffi::OsStr;
use std::fmt::Display;
use std::process::ExitCode;

#[cfg(feature = "full")]
use peri_swarm::bootstrap::run_with_telemetry;
use peri_swarm::bootstrap::{
    run_mini, vault_drain_from_env, vault_rekey_from_env, BootstrapConfig,
};
use peri_swarm::domain::LogicalId;
use peri_swarm::store::VaultRekeyOutcome;
#[cfg(feature = "full")]
use peri_swarm::telemetry;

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
        None => !cfg!(feature = "full"),
    };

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
    serve(config, mini)
}

#[tokio::main]
async fn serve(config: BootstrapConfig, mini: bool) -> ExitCode {
    if mini {
        let _ = tracing_subscriber::fmt().try_init();
        return match run_mini(config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => failed(error),
        };
    }
    #[cfg(feature = "full")]
    {
        let telemetry = telemetry::init();
        match run_with_telemetry(config, telemetry.http_telemetry()).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => failed(error),
        }
    }
    #[cfg(not(feature = "full"))]
    unreachable!("mini is the default without full features")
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
    tracing::error!(error = %error, "peri-swarm failed");
    ExitCode::FAILURE
}
