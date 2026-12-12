//! Read-only probes used only by `check-config --probe`.
//!
//! Every probe is observable but non-mutating: the state store opens with
//! `open_existing_current` (no migration, no write), the session store runs one
//! `SELECT 1`, the sandbox sends one unauthenticated `GET /healthz`, Rivet and
//! OTLP only accept a TCP connection, and the Vault bridge uses its existing
//! handshake. No probe creates a session, binds a port, starts a scheduler or
//! upgrades a schema. Details are fixed reasons plus store `target()`; driver
//! or HTTP error text is never rendered.

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use super::report::{CheckEntry, CheckStatus};
use super::{CheckEnv, CheckMode};
use crate::bootstrap::BootstrapConfig;
use crate::config::PostgresLocator;
use crate::store::{SwarmStateStore, SwarmStateStoreConfig};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const TCP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) const STATE_STORE_ID: &str = "probe.state_store";
pub(super) const SESSION_STORE_ID: &str = "probe.session_store";
pub(super) const SANDBOX_ID: &str = "probe.sandbox";
pub(super) const RIVET_ID: &str = "probe.rivet";
pub(super) const TELEMETRY_ID: &str = "probe.telemetry";
pub(super) const VAULT_ID: &str = "probe.vault";

pub(super) async fn run(
    config: &BootstrapConfig,
    mode: CheckMode,
    env: &CheckEnv,
) -> Vec<CheckEntry> {
    vec![
        state_store(config).await,
        session_store(config).await,
        sandbox(config).await,
        rivet(config, mode).await,
        telemetry(env).await,
        vault(config, env).await,
    ]
}

async fn state_store(config: &BootstrapConfig) -> CheckEntry {
    let target = config.state_store_locator.target();
    let store_config = SwarmStateStoreConfig {
        locator: config.state_store_locator.clone(),
    };
    let opened = tokio::time::timeout(
        PROBE_TIMEOUT,
        SwarmStateStore::open_existing_current(&store_config),
    )
    .await;
    match opened {
        Ok(Ok(store)) => {
            let _ = tokio::time::timeout(PROBE_TIMEOUT, store.close()).await;
            CheckEntry::new(
                STATE_STORE_ID,
                CheckStatus::Ok,
                true,
                crate::bootstrap::STATE_STORE_ENV,
                format!("read-only current-schema check succeeded at {target}"),
            )
        }
        _ => CheckEntry::new(
            STATE_STORE_ID,
            CheckStatus::Failed,
            true,
            crate::bootstrap::STATE_STORE_ENV,
            format!("connection or current-schema check failed at {target}"),
        ),
    }
}

async fn session_store(config: &BootstrapConfig) -> CheckEntry {
    let target = config.session_store_locator.target();
    let reachable = ping_session_store(&config.session_store_locator).await;
    CheckEntry::new(
        SESSION_STORE_ID,
        if reachable {
            CheckStatus::Ok
        } else {
            CheckStatus::Failed
        },
        true,
        crate::bootstrap::SESSION_STORE_ENV,
        if reachable {
            format!("SELECT 1 succeeded at {target}")
        } else {
            format!("connection or SELECT 1 failed at {target}")
        },
    )
}

/// One connection, one `SELECT 1`, then close. `peri-resources` exposes no
/// read-only pool that skips schema initialization, so this diagnostic uses the
/// driver directly and never calls `Resources::open*`.
async fn ping_session_store(locator: &PostgresLocator) -> bool {
    let connected = tokio::time::timeout(
        SESSION_PROBE_TIMEOUT,
        PgPoolOptions::new()
            .max_connections(1)
            .min_connections(0)
            .acquire_timeout(SESSION_PROBE_TIMEOUT)
            .connect(locator.as_str()),
    )
    .await;
    let Ok(Ok(pool)) = connected else {
        return false;
    };
    let selected = tokio::time::timeout(
        SESSION_PROBE_TIMEOUT,
        sqlx::query("SELECT 1").execute(&pool),
    )
    .await;
    let ok = matches!(selected, Ok(Ok(_)));
    let _ = tokio::time::timeout(PROBE_TIMEOUT, pool.close()).await;
    ok
}

async fn sandbox(config: &BootstrapConfig) -> CheckEntry {
    let Some(sandbox) = config.sandbox.as_ref() else {
        return CheckEntry::new(
            SANDBOX_ID,
            CheckStatus::Skipped,
            false,
            crate::config::SANDBOX_BASE_URL_ENV,
            "sandbox service is not configured",
        );
    };
    let client = crate::sandbox::SandboxClient::new(sandbox.clone());
    match client.health().await {
        Ok(()) => CheckEntry::new(
            SANDBOX_ID,
            CheckStatus::Ok,
            false,
            crate::config::SANDBOX_BASE_URL_ENV,
            "GET /healthz succeeded",
        ),
        Err(_) => CheckEntry::new(
            SANDBOX_ID,
            CheckStatus::Failed,
            false,
            crate::config::SANDBOX_BASE_URL_ENV,
            "GET /healthz is unreachable or rejected the request",
        ),
    }
}

async fn rivet(config: &BootstrapConfig, mode: CheckMode) -> CheckEntry {
    use crate::bootstrap::RivetEngineSpawn;
    if mode == CheckMode::Mini {
        return CheckEntry::new(
            RIVET_ID,
            CheckStatus::Skipped,
            false,
            crate::bootstrap::RIVET_ENDPOINT_ENV,
            "mini does not use an engine",
        );
    }
    if matches!(
        config.rivet.engine_spawn,
        RivetEngineSpawn::Always | RivetEngineSpawn::Auto
    ) {
        return CheckEntry::new(
            RIVET_ID,
            CheckStatus::Skipped,
            false,
            crate::bootstrap::RIVET_ENGINE_SPAWN_ENV,
            "this process spawns the engine",
        );
    }
    let host = config.rivet.endpoint.host_str();
    let port = config.rivet.endpoint.port_or_known_default();
    let (Some(host), Some(port)) = (host, port) else {
        return CheckEntry::new(
            RIVET_ID,
            CheckStatus::Failed,
            false,
            crate::bootstrap::RIVET_ENDPOINT_ENV,
            "the engine endpoint has no dialable host and port",
        );
    };
    let reachable = tcp_reachable(host, port).await;
    CheckEntry::new(
        RIVET_ID,
        if reachable {
            CheckStatus::Ok
        } else {
            CheckStatus::Failed
        },
        false,
        crate::bootstrap::RIVET_ENDPOINT_ENV,
        if reachable {
            "engine endpoint accepted a TCP connection"
        } else {
            "engine endpoint TCP connect failed or timed out"
        },
    )
}

async fn tcp_reachable(host: &str, port: u16) -> bool {
    // URL hosts retain IPv6 brackets; tuple socket addresses require a bare host.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    matches!(
        tokio::time::timeout(
            TCP_PROBE_TIMEOUT,
            tokio::net::TcpStream::connect((host, port)),
        )
        .await,
        Ok(Ok(_))
    )
}

async fn telemetry(env: &CheckEnv) -> CheckEntry {
    let requested = crate::telemetry_env::export_requested(|name| env.get(name));
    let Some(variable) = requested else {
        return CheckEntry::new(
            TELEMETRY_ID,
            CheckStatus::Skipped,
            false,
            crate::telemetry_env::ENV_ENDPOINT,
            "OTLP export is not requested",
        );
    };
    #[cfg(feature = "telemetry")]
    {
        let config = crate::telemetry::TelemetryConfig::from_env_map(|name| env.get(name));
        let endpoint = [&config.traces, &config.metrics, &config.logs]
            .into_iter()
            .find_map(|signal| {
                let url = signal.endpoint.as_deref()?;
                Some((url, signal.endpoint_variable.unwrap_or(variable)))
            });
        let Some((endpoint, variable)) = endpoint else {
            return CheckEntry::new(
                TELEMETRY_ID,
                CheckStatus::Skipped,
                false,
                variable,
                "no OTLP endpoint is configured",
            );
        };
        let Ok(url) = url::Url::parse(endpoint) else {
            return CheckEntry::new(
                TELEMETRY_ID,
                CheckStatus::Failed,
                false,
                variable,
                "the configured OTLP endpoint is not a URL",
            );
        };
        let Some(host) = url.host_str() else {
            return CheckEntry::new(
                TELEMETRY_ID,
                CheckStatus::Failed,
                false,
                variable,
                "the configured OTLP endpoint has no host",
            );
        };
        let Some(port) = url.port_or_known_default() else {
            return CheckEntry::new(
                TELEMETRY_ID,
                CheckStatus::Failed,
                false,
                variable,
                "the configured OTLP endpoint has no port",
            );
        };
        let reachable = tcp_reachable(host, port).await;
        CheckEntry::new(
            TELEMETRY_ID,
            if reachable {
                CheckStatus::Ok
            } else {
                CheckStatus::Failed
            },
            false,
            variable,
            if reachable {
                "OTLP endpoint accepted a TCP connection"
            } else {
                "OTLP endpoint TCP connect failed or timed out"
            },
        )
    }
    #[cfg(not(feature = "telemetry"))]
    {
        CheckEntry::new(
            TELEMETRY_ID,
            CheckStatus::Skipped,
            false,
            variable,
            "this build has no telemetry feature",
        )
    }
}

async fn vault(config: &BootstrapConfig, env: &CheckEnv) -> CheckEntry {
    if config.vaults.key().is_none() {
        return CheckEntry::new(
            VAULT_ID,
            CheckStatus::Skipped,
            false,
            crate::config::SANDBOX_TOKEN_ENV,
            "vault is disabled",
        );
    }
    #[cfg(unix)]
    {
        let Some(bearer) = config
            .sandbox
            .as_ref()
            .and_then(|sandbox| sandbox.token.as_deref())
        else {
            return CheckEntry::new(
                VAULT_ID,
                CheckStatus::Failed,
                false,
                crate::config::SANDBOX_TOKEN_ENV,
                "the vault bridge needs the sandbox bearer token",
            );
        };
        let path = env
            .get(peri_sandbox_protocol::VAULT_SOCKET_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(peri_sandbox_protocol::VAULT_DEFAULT_SOCKET)
            });
        let Ok(client) = crate::sandbox::vault::NativeVaultClient::new(path, bearer) else {
            return CheckEntry::new(
                VAULT_ID,
                CheckStatus::Failed,
                false,
                crate::config::SANDBOX_TOKEN_ENV,
                "the vault bridge client could not be constructed",
            );
        };
        let probed = tokio::time::timeout(PROBE_TIMEOUT, client.probe()).await;
        CheckEntry::new(
            VAULT_ID,
            if matches!(probed, Ok(Ok(()))) {
                CheckStatus::Ok
            } else {
                CheckStatus::Failed
            },
            false,
            crate::config::SANDBOX_TOKEN_ENV,
            if matches!(probed, Ok(Ok(()))) {
                "vault bridge handshake succeeded"
            } else {
                "vault bridge handshake failed"
            },
        )
    }
    #[cfg(not(unix))]
    {
        let _ = env;
        CheckEntry::new(
            VAULT_ID,
            CheckStatus::Failed,
            false,
            crate::config::SANDBOX_TOKEN_ENV,
            "the private vault bridge requires a Unix host",
        )
    }
}

#[cfg(all(test, feature = "telemetry"))]
mod tests {
    use super::*;
    use crate::telemetry_env::{ENV_ENDPOINT, ENV_TRACES_ENDPOINT};

    #[tokio::test]
    async fn telemetry_probe_reports_the_signal_override_it_dialed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback");
        let endpoint = format!("http://{}/v1/traces", listener.local_addr().unwrap());
        let env = CheckEnv::from_pairs([
            (ENV_ENDPOINT, "http://127.0.0.1:0"),
            (ENV_TRACES_ENDPOINT, endpoint.as_str()),
        ]);
        let entry = telemetry(&env).await;
        assert_eq!(entry.status, CheckStatus::Ok);
        assert_eq!(entry.source, ENV_TRACES_ENDPOINT);
        assert!(!entry.detail.contains(&endpoint));
    }

    #[tokio::test]
    async fn telemetry_probe_dials_an_ipv6_url() {
        let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
            return; // IPv6 disabled on this host.
        };
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let entry = telemetry(&CheckEnv::from_pairs([(ENV_ENDPOINT, endpoint)])).await;
        assert_eq!(entry.status, CheckStatus::Ok);
        assert_eq!(entry.source, ENV_ENDPOINT);
    }
}
