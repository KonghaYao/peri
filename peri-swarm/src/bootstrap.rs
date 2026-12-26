//! Process assembly and configuration for the Swarm gateway.
//!
//! One process owns **two** PostgreSQL databases:
//!
//! 1. the **remote Peri session store** (`design §4.1`): opened once with the
//!    deployment's DSN and a virtual workspace identity. Opening also runs the
//!    Peri schema check/upgrade (`design §4.2`); an unknown or newer store
//!    fails closed. There is no local SQLite fallback on this entry.
//! 2. the **Swarm state store** (S6c1a): `PERI_SWARM_STATE_STORE` is a separate
//!    PostgreSQL database opened by [`crate::store::SwarmStateStore`] with its own
//!    `swarm_meta` schema version. Both DSNs are required and must name
//!    different databases (the same instance is fine); a failure to open either
//!    one stops the process instead of reusing the other.
//!
//! A transaction-scoped advisory lock probe verifies database isolation
//! before schema initialization. Each process owns both pools and the sole
//! session-store close right. Executors reuse those handles across sessions.
//!
//! Mini settles previous turns under exclusive process ownership. Cluster
//! starts a supervised registry and verifies a read-only directory lookup.
//! Only then can the gateway serve or the scheduler claim work. Shutdown
//! stops ingress and subscriptions before closing session hosts and pools.
//!
//! `--mini` and the Cluster entry share the `launch` runner; mode-specific
//! services, tasks, startup settlement and host stop are assembled in `modes`.
//! The Rivet registry is only compiled with the `rivet` feature; both entries
//! receive the process telemetry `main` built when the `telemetry` feature is
//! compiled.
//!
//! Environment (secrets are only read by name, never rendered):
//!
//! | variable | meaning |
//! | --- | --- |
//! | `PERI_SWARM_BIND` | gateway address, default `127.0.0.1:8080` |
//! | `PERI_SWARM_BIND_ALLOW_NON_LOOPBACK` | opt-in switch for a non-loopback bind, default off |
//! | `PERI_SWARM_API_KEY` | deployment bearer key (required) |
//! | `PERI_SWARM_SESSION_STORE` | Peri session store PostgreSQL DSN (required) |
//! | `PERI_SWARM_STATE_STORE` | Swarm state store PostgreSQL DSN (required, different database) |
//! | Vaults | 开关与主密钥变量名见 `docs/standards/environment-variables.md` |
//! | `PERI_SWARM_ARTIFACT_BACKEND` | session artifact blob backend: `fs` or `s3`; unset leaves artifact routes at `503 storage_unavailable` |
//! | `PERI_SWARM_ARTIFACT_*` | fs root / s3 bucket + credential selectors and bounds; see `docs/standards/environment-variables.md` |
//! | `PERI_SWARM_STORE_ENGINE` | remote engine name, default `postgres` |
//! | `PERI_SWARM_MACHINE_ID` | stable machine UUID (required) |
//! | `PERI_SWARM_WORKSPACE_ROOT` | absolute, normalized virtual workspace root |
//! | `PERI_SWARM_MODEL` | optional deployment model |
//! | `PERI_SWARM_SETTINGS_JSON` | optional trusted settings document (JSON) |
//! | `PERI_SWARM_SETTINGS_PATH` | optional settings document path; wins over `PERI_SWARM_SETTINGS_JSON` |
//! | `PERI_SWARM_OPENAI_PASSTHROUGH` | opt-in switch for `/v1/chat/completions` and `/v1/models`, default off |
//! | `PERI_SWARM_SANDBOX_BASE_URL` | optional Rust sandbox service, loopback `http://127.0.0.1:<port>` by default |
//! | `PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK` | opt-in switch for a non-loopback service host, default off |
//! | `PERI_SWARM_BUN_TOKEN` | sandbox service outer bearer token (value; not rendered); required whenever the base URL is set; name shared with the native service |
//! | `PERI_SWARM_SANDBOX_BEARER_ENV` | alternative: **name** of the variable holding that token |
//! | `PERI_SWARM_SSE_HEARTBEAT_MS` | SSE heartbeat in milliseconds, default `15000` |
//! | `PERI_SWARM_SESSION_IDLE_SECS` | Mini session idle retirement in seconds, default `300`; `0` disables it |
//! | `PERI_SWARM_STATS_INTERVAL_SECS` | periodic runtime snapshot in seconds, default `60`; `0` disables the periodic log (the shutdown snapshot still runs) |
//! | `PERI_SWARM_RIVET_ENDPOINT` | engine endpoint, default `http://127.0.0.1:6420` (plaintext `http` only) |
//! | `PERI_SWARM_RIVET_TOKEN_ENV` | **name** of the variable holding the engine token; required for a non-loopback endpoint |
//! | `PERI_SWARM_RIVET_NAMESPACE` | engine namespace (deployment identity), default `default` |
//! | `PERI_SWARM_RIVET_POOL` | engine pool (deployment identity), default `peri-swarm` |
//! | `PERI_SWARM_RIVET_ENGINE_SPAWN` | `always` (default), `auto` or `never`; a non-loopback endpoint requires `never` |

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[cfg(feature = "rivet")]
use rivetkit::EngineSpawnMode;
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

use crate::actor::runtime::SessionStoreDeployment;
use crate::actor::service::ActorServiceConfig;
use crate::config::{
    is_env_var_name, is_loopback_endpoint, optional_non_empty, parse_bind,
    parse_bind_allow_non_loopback, parse_sandbox_allow_non_loopback, parse_session_idle,
    parse_sse_heartbeat, parse_stats_interval, validate_rivet_endpoint, validate_rivet_identity,
    validate_sandbox_url, validate_state_store_locator, ConfigError, DeploymentApiKey, ModelConfig,
    PostgresLocator, SessionStoreConfig, StoreAccess, SwarmConfig, API_KEY_ENV, BIND_ENV,
    MODEL_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_BEARER_ENV, SANDBOX_TOKEN_ENV, WORKSPACE_ROOT_ENV,
};
use crate::http::openai::OpenAiPassthrough;
use crate::sandbox::SandboxClientConfig;
#[path = "bootstrap_vaults.rs"]
pub(crate) mod vaults;
pub use vaults::{vault_drain_from_env, vault_rekey_from_env};
pub mod cli;
#[cfg(feature = "rivet")]
mod engine;
mod ingress;
mod launch;
mod maintenance;
mod mini;
mod modes;
mod signal;
mod stores;
mod supervise;
mod tasks;
pub use mini::run_mini;
#[cfg(feature = "rivet")]
pub use modes::ClusterStatsSource;
pub use modes::MiniStatsSource;

/// PostgreSQL DSN for the Peri session store.
pub const SESSION_STORE_ENV: &str = "PERI_SWARM_SESSION_STORE";
/// PostgreSQL DSN for the **Swarm state** database (S6c1a).
///
/// A dedicated database: it must not name the session store's database, so a
/// Swarm schema change can never touch Peri's session schema. The same
/// PostgreSQL instance is supported.
pub const STATE_STORE_ENV: &str = "PERI_SWARM_STATE_STORE";
/// Remote engine name; only needed when the locator cannot decide it.
pub const STORE_ENGINE_ENV: &str = "PERI_SWARM_STORE_ENGINE";
/// Stable machine UUID persisted for the virtual workspace identity.
pub const MACHINE_ID_ENV: &str = "PERI_SWARM_MACHINE_ID";
/// Optional trusted settings document handed to every child host.
pub use crate::config::SETTINGS_JSON_ENV;

pub const DEFAULT_BOOTSTRAP_BIND: &str = "127.0.0.1:8080";
pub const DEFAULT_STORE_ENGINE: &str = "postgres";

/// Rivet engine endpoint (M1). A local engine is the default; an external one
/// is reachable through the same configuration surface.
pub const RIVET_ENDPOINT_ENV: &str = "PERI_SWARM_RIVET_ENDPOINT";
/// **Name** of the environment variable that holds the engine token. Never the
/// value: the token is resolved once in [`run`] and never stored in a config.
pub const RIVET_TOKEN_ENV: &str = "PERI_SWARM_RIVET_TOKEN_ENV";
/// Engine namespace (deployment identity).
pub const RIVET_NAMESPACE_ENV: &str = "PERI_SWARM_RIVET_NAMESPACE";
/// Engine pool name (deployment identity).
pub const RIVET_POOL_ENV: &str = "PERI_SWARM_RIVET_POOL";
/// Whether this process may start a local engine (`always`/`auto`) or must
/// attach to an external one (`never`).
pub const RIVET_ENGINE_SPAWN_ENV: &str = "PERI_SWARM_RIVET_ENGINE_SPAWN";

/// Defaults match the constants used before M1 byte for byte, so an unchanged
/// environment keeps the local development chain identical.
pub const DEFAULT_RIVET_ENDPOINT: &str = "http://127.0.0.1:6420";
/// The local engine's fixed development token. Only used for a loopback
/// endpoint; a non-loopback endpoint must name its own variable.
pub const DEFAULT_RIVET_TOKEN: &str = "default";
pub const DEFAULT_RIVET_NAMESPACE: &str = "default";
pub const DEFAULT_RIVET_POOL: &str = "peri-swarm";

/// How this process relates to the engine process (M1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RivetEngineSpawn {
    /// Start or reuse the local engine; only valid for a loopback endpoint.
    Always,
    /// Delegate start-or-reuse to RivetKit; only valid for a loopback endpoint.
    Auto,
    /// Never start an engine: the configured endpoint must already serve one.
    Never,
}

impl RivetEngineSpawn {
    fn parse(value: &str, variable: &'static str) -> Result<Self, ConfigError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "auto" => Ok(Self::Auto),
            "never" => Ok(Self::Never),
            _ => Err(ConfigError::Invalid {
                variable,
                reason: "expected always, auto or never".to_owned(),
            }),
        }
    }

    fn is_local(self) -> bool {
        matches!(self, Self::Always | Self::Auto)
    }

    /// Stable spelling for logs and errors (no secret involved).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Auto => "auto",
            Self::Never => "never",
        }
    }

    #[must_use]
    #[cfg(feature = "rivet")]
    pub fn rivetkit_mode(self) -> EngineSpawnMode {
        match self {
            Self::Always => EngineSpawnMode::Always,
            Self::Auto => EngineSpawnMode::Auto,
            Self::Never => EngineSpawnMode::Never,
        }
    }
}

/// Engine endpoint and deployment identity (M1).
///
/// The token **value** is deliberately absent: [`Self::token_env`] names the
/// environment variable and [`run`] resolves it once, so neither `Debug` nor a
/// startup log can render a credential.
#[derive(Clone)]
pub struct RivetConfig {
    pub endpoint: Url,
    pub token_env: Option<String>,
    pub namespace: String,
    pub pool: String,
    pub engine_spawn: RivetEngineSpawn,
}

impl RivetConfig {
    /// The endpoint in the spelling the engine client uses. `Url` always adds a
    /// trailing `/`; the previous constants had none, so the default must be
    /// byte-identical after stripping it.
    #[must_use]
    pub fn endpoint_string(&self) -> String {
        let raw = self.endpoint.as_str();
        raw.strip_suffix('/').unwrap_or(raw).to_owned()
    }

    /// Resolve the token value once. A named variable is re-checked at runtime
    /// so a value present at parse time but unset later fails visibly.
    #[cfg(feature = "rivet")]
    fn resolve_token<F>(&self, lookup: F) -> Result<String, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        match &self.token_env {
            Some(name) => match lookup(name) {
                Some(value) if !value.trim().is_empty() => Ok(value),
                Some(_) => Err(ConfigError::Invalid {
                    variable: RIVET_TOKEN_ENV,
                    reason: format!("{name} is set but empty"),
                }),
                None => Err(ConfigError::Invalid {
                    variable: RIVET_TOKEN_ENV,
                    reason: format!("{name} is not set"),
                }),
            },
            // Loopback only: the local engine's fixed development token.
            None => Ok(DEFAULT_RIVET_TOKEN.to_owned()),
        }
    }
}

impl std::fmt::Debug for RivetConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RivetConfig")
            .field("endpoint", &self.endpoint)
            .field("token_env", &self.token_env)
            .field("namespace", &self.namespace)
            .field("pool", &self.pool)
            .field("engine_spawn", &self.engine_spawn)
            .finish()
    }
}

/// One model per actor (`design §0.4-3`); the channel is the SSE fan-out bound.
const ACTOR_CHANNEL_CAPACITY: usize = 256;

/// Bound on the reachability probe for an engine this process must not spawn.
#[cfg(feature = "rivet")]
const RIVET_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);

/// A parse or validation failure of the process environment.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("invalid remote workspace environment: {0}")]
    Environment(String),
    /// The external engine is unreachable. Raised before either database is
    /// opened, so a failed start leaves no half-initialized process behind.
    #[error("external Rivet engine at {endpoint} is not reachable: {reason}")]
    RivetUnreachable { endpoint: String, reason: String },
    /// Opening the remote session store failed (credential, connection, schema).
    /// The inner text comes from `peri-resources` and contains no credential
    /// value.
    #[error("cannot open the remote Peri session store: {0}")]
    StoreOpen(String),
    /// Opening the independent Swarm state store failed. No fallback exists:
    /// the process does not run against the session store instead.
    #[error("cannot open the swarm state store: {0}")]
    StateStoreOpen(String),
    #[error("cannot verify PostgreSQL database isolation: {0}")]
    StoreIsolation(String),
    /// Another Mini process already holds this state database. Raised after the
    /// gateway address is bound and before either store is opened, so a
    /// mis-start leaves no pool behind.
    #[error(
        "another Mini instance already holds the swarm state store at {target}: stop it and \
         verify its sessions and external tools have stopped before starting this one"
    )]
    DuplicateInstance { target: String },
    /// The Mini process lock could not be taken or was lost mid-run. New
    /// admission stops through the normal required-task drain.
    #[error("mini process lock failed: {0}")]
    ProcessLock(String),
    #[error("cannot bind the gateway on {addr}: {reason}")]
    Bind { addr: SocketAddr, reason: String },
    /// Mini could not reconcile the turns a previous process left open. Serving
    /// would report `in_progress` for a session no host can execute.
    #[error("cannot settle turns left open by the previous mini host: {0}")]
    StaleTurnSettlement(String),
    #[error("cannot wait for a shutdown signal: {0}")]
    Signal(String),
    #[error("swarm gateway failed: {0}")]
    Gateway(String),
    #[error("rivet registry failed: {0}")]
    Registry(String),
    /// The automation scheduler stopped while the process was still serving.
    #[error("automation scheduler failed: {0}")]
    Scheduler(String),
    #[error("swarm shutdown incomplete: {0}")]
    Shutdown(String),
    #[error("session idle scheduler failed: {0}")]
    SessionIdle(String),
    #[error("cannot close the remote Peri session store: {0}")]
    StoreClose(String),
    #[error("cannot close the swarm state store: {0}")]
    StateStoreClose(String),
    /// Artifact blob backend construction failed (invalid root, staging dir or
    /// backend configuration). Startup fails instead of serving a half-built
    /// artifact store.
    #[error("cannot initialize artifact storage: {0}")]
    Artifacts(String),
}

/// Validated process configuration. Every remote field is mandatory: a
/// partially configured entry is a startup error, not a local deployment.
#[derive(Clone)]
pub struct BootstrapConfig {
    pub bind_addr: SocketAddr,
    pub api_key: DeploymentApiKey,
    pub session_store_locator: PostgresLocator,
    pub state_store_locator: PostgresLocator,
    pub store_engine: String,
    /// Engine endpoint and deployment identity (M1). Holds the token variable
    /// name, never the token value.
    pub rivet: RivetConfig,
    pub machine_id: Uuid,
    pub workspace_root: PathBuf,
    pub model: Option<String>,
    pub settings_json: Option<String>,
    /// Resolved OpenAI-compatible passthrough (opt-in). `None` registers the
    /// two routes but answers `404 passthrough_disabled`.
    pub openai_passthrough: Option<OpenAiPassthrough>,
    pub sse_heartbeat: Duration,
    /// Mini session idle retirement (`PERI_SWARM_SESSION_IDLE_SECS`). `None`
    /// disables it; Cluster ignores it because Rivet owns actor sleep.
    pub session_idle: Option<Duration>,
    /// Periodic runtime snapshot interval (`PERI_SWARM_STATS_INTERVAL_SECS`).
    /// `None` disables the periodic log; the shutdown snapshot still runs.
    pub stats_interval: Option<Duration>,
    /// Explicit Mini-only memory/history pairings. Empty disables all automatic scans.
    pub(crate) dreaming: Vec<crate::memory::Binding>,
    /// Configured Rust sandbox service. `None` means an `openai_hosted`
    /// request fails with a diagnosable "bridge not configured" error; `none`
    /// sessions are unaffected.
    pub sandbox: Option<SandboxClientConfig>,
    pub vaults: crate::config::VaultConfig,
    /// Automations switch and scheduler tuning; parsed once with the rest of
    /// the process configuration so a typo fails startup.
    pub automations: crate::config::AutomationsConfig,
    /// Session artifact blob storage. `None` keeps every artifact route at
    /// `503 storage_unavailable`.
    pub artifacts: Option<crate::config::ArtifactsConfig>,
}

// Provider settings may carry tokens and complete request templates. Keep
// diagnostics opt-in by field so newly added configuration stays private.
impl std::fmt::Debug for BootstrapConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrapConfig")
            .field("bind_addr", &self.bind_addr)
            .field("machine_id", &self.machine_id)
            .field("rivet", &self.rivet)
            .field("settings_configured", &self.settings_json.is_some())
            .field("sandbox_configured", &self.sandbox.is_some())
            .field("vaults", &self.vaults)
            .field("automations", &self.automations)
            .field("artifacts", &self.artifacts)
            .field("session_idle", &self.session_idle)
            .field("stats_interval", &self.stats_interval)
            .finish_non_exhaustive()
    }
}

impl BootstrapConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_map(|name| std::env::var(name).ok())
    }

    /// Mini runs its own local scheduler without a Rivet engine.
    pub fn from_env_for_mini() -> Result<Self, ConfigError> {
        Self::from_env_map_for_mode(|name| std::env::var(name).ok(), true)
    }

    /// Parse from an arbitrary lookup so tests and `from_env` share one path.
    pub fn from_env_map<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::from_env_map_for_mode(lookup, false)
    }

    pub(crate) fn from_env_map_for_mode<F>(lookup: F, mini: bool) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let vaults = crate::config::VaultConfig::from_env_map(&lookup)?;
        // 主密钥目标不能同时充当其他配置值（例如 gateway 或 sandbox bearer）。
        let lookup = |name: &str| {
            if vaults.key_env_name() == Some(name) {
                None
            } else {
                lookup(name)
            }
        };
        let api_key = DeploymentApiKey::new(
            lookup(API_KEY_ENV).ok_or(ConfigError::MissingEnv(API_KEY_ENV))?,
        )?;

        let allow_non_loopback = parse_bind_allow_non_loopback(&lookup)?;
        let bind_value = lookup(BIND_ENV).unwrap_or_else(|| DEFAULT_BOOTSTRAP_BIND.to_owned());
        let bind_addr = parse_bind(&bind_value, BIND_ENV, allow_non_loopback)?;

        let locator_raw =
            lookup(SESSION_STORE_ENV).ok_or(ConfigError::MissingEnv(SESSION_STORE_ENV))?;
        let session_store_locator = PostgresLocator::parse(&locator_raw, SESSION_STORE_ENV)?;

        // The Swarm facts have their own database (S6c1a). Both DSNs are
        // required: a missing state store is a startup error, and pointing both
        // at one database would put the Swarm schema back into the session
        // store, which is exactly what the split avoids. The same PostgreSQL
        // instance is fine; only the database must differ.
        let state_locator_raw =
            lookup(STATE_STORE_ENV).ok_or(ConfigError::MissingEnv(STATE_STORE_ENV))?;
        let state_store_locator = validate_state_store_locator(
            &state_locator_raw,
            STATE_STORE_ENV,
            &session_store_locator,
        )?;
        let store_engine = optional_non_empty(lookup(STORE_ENGINE_ENV), STORE_ENGINE_ENV)?
            .unwrap_or_else(|| DEFAULT_STORE_ENGINE.to_owned());
        if !matches!(store_engine.as_str(), "postgres" | "postgresql") {
            return Err(ConfigError::Invalid {
                variable: STORE_ENGINE_ENV,
                reason: "expected postgres or postgresql".to_owned(),
            });
        }

        let rivet = if mini {
            rivet_config(&|_| None)?
        } else {
            rivet_config(&lookup)?
        };

        let machine_id_raw =
            lookup(MACHINE_ID_ENV).ok_or(ConfigError::MissingEnv(MACHINE_ID_ENV))?;
        let machine_id = Uuid::parse_str(&machine_id_raw).map_err(|_| ConfigError::Invalid {
            variable: MACHINE_ID_ENV,
            reason: "expected a UUID".to_owned(),
        })?;

        // The root rule lives in one place: `RemoteWorkspaceEnvironment` rejects
        // relative and non-normalized roots before any store I/O.
        let workspace_value =
            lookup(WORKSPACE_ROOT_ENV).ok_or(ConfigError::MissingEnv(WORKSPACE_ROOT_ENV))?;
        let workspace_root = PathBuf::from(workspace_value);
        peri_resources::RemoteWorkspaceEnvironment::virtual_workspace(
            &machine_id.to_string(),
            workspace_root.clone(),
        )
        .map_err(|error| ConfigError::Invalid {
            variable: WORKSPACE_ROOT_ENV,
            reason: error.to_string(),
        })?;

        let model = optional_non_empty(lookup(MODEL_ENV), MODEL_ENV)?;
        let automations = crate::config::AutomationsConfig::from_env_map(&lookup)?;
        let artifacts = crate::config::ArtifactsConfig::from_env_map(&lookup)?;

        let settings_json = match lookup(SETTINGS_JSON_ENV) {
            Some(value) => {
                serde_json::from_str::<serde_json::Value>(&value).map_err(|_| {
                    ConfigError::Invalid {
                        variable: SETTINGS_JSON_ENV,
                        reason: "expected a JSON document".to_owned(),
                    }
                })?;
                Some(value)
            }
            None => None,
        };

        // The passthrough is opt-in. When enabled, an incomplete or unreadable
        // settings document is a startup error; it never degrades to "off".
        let openai_passthrough = OpenAiPassthrough::from_env_map(lookup)?;

        // The Rust sandbox service is optional. A hosted environment is
        // rejected at session creation when it is missing, so a `none`
        // deployment keeps working unchanged.
        let sandbox_allow_non_loopback = parse_sandbox_allow_non_loopback(&lookup)?;
        let sandbox_base_url = match lookup(SANDBOX_BASE_URL_ENV) {
            Some(value) => Some(validate_sandbox_url(
                &value,
                SANDBOX_BASE_URL_ENV,
                sandbox_allow_non_loopback,
            )?),
            None => None,
        };
        let sandbox_bearer_env =
            crate::config::optional_env_name(lookup(SANDBOX_BEARER_ENV), SANDBOX_BEARER_ENV)?;
        let direct_sandbox_token =
            optional_non_empty(lookup(SANDBOX_TOKEN_ENV), SANDBOX_TOKEN_ENV)?;
        if direct_sandbox_token.is_some() && sandbox_bearer_env.is_some() {
            return Err(ConfigError::Invalid {
                variable: SANDBOX_TOKEN_ENV,
                reason: format!("must not be combined with {SANDBOX_BEARER_ENV}"),
            });
        }
        let sandbox_token = match (direct_sandbox_token, sandbox_bearer_env.as_deref()) {
            (Some(value), _) => {
                validate_sandbox_token(&value, SANDBOX_TOKEN_ENV)?;
                Some(value)
            }
            (None, Some(name)) => match lookup(name) {
                Some(value) => {
                    validate_sandbox_token(&value, SANDBOX_BEARER_ENV)?;
                    Some(value)
                }
                None => {
                    return Err(ConfigError::Invalid {
                        variable: SANDBOX_BEARER_ENV,
                        reason: format!("{name} is not set"),
                    });
                }
            },
            (None, None) => None,
        };
        if sandbox_token.is_some() && sandbox_base_url.is_none() {
            return Err(ConfigError::Invalid {
                variable: SANDBOX_TOKEN_ENV,
                reason: format!("requires {SANDBOX_BASE_URL_ENV}"),
            });
        }
        // A configured service is never anonymous: the outer Bearer is the
        // only authentication it verifies.
        if sandbox_base_url.is_some() && sandbox_token.is_none() {
            return Err(ConfigError::Invalid {
                variable: SANDBOX_TOKEN_ENV,
                reason: format!(
                    "is required whenever {SANDBOX_BASE_URL_ENV} is set; set \
                     {SANDBOX_TOKEN_ENV} or {SANDBOX_BEARER_ENV}"
                ),
            });
        }
        let sandbox = sandbox_base_url.map(|base_url| SandboxClientConfig {
            base_url,
            token: sandbox_token,
        });

        Ok(Self {
            bind_addr,
            api_key,
            session_store_locator,
            state_store_locator,
            store_engine,
            rivet,
            machine_id,
            workspace_root,
            model,
            settings_json,
            openai_passthrough,
            sse_heartbeat: parse_sse_heartbeat(&lookup)?,
            session_idle: parse_session_idle(&lookup)?,
            dreaming: crate::memory::bindings(lookup(crate::memory::ENV), mini)?,
            stats_interval: parse_stats_interval(&lookup)?,
            sandbox,
            vaults,
            automations,
            artifacts,
        })
    }

    fn session_store_deployment(&self) -> SessionStoreDeployment {
        SessionStoreDeployment::from_locator(self.session_store_locator.as_str())
            .with_engine(self.store_engine.clone())
    }

    fn actor_config(
        &self,
        vaults: crate::actor::vault_mount::VaultRuntimeConfig,
        capability_profile: crate::actor::DeploymentCapabilityProfile,
    ) -> ActorServiceConfig {
        tracing::info!(
            profile = ?capability_profile,
            drive_cron_tick = capability_profile.drive_cron_tick(),
            "selected Swarm host capabilities"
        );
        ActorServiceConfig {
            capability_profile,
            settings_json: self.settings_json.clone(),
            session_store_path: None,
            session_store: Some(self.session_store_deployment()),
            machine_id: Some(self.machine_id),
            workspace_root: Some(self.workspace_root.clone()),
            model: self.model.clone(),
            channel_capacity: ACTOR_CHANNEL_CAPACITY,
            vaults,
            sandbox: self.sandbox.clone().map(crate::sandbox::SandboxClient::new),
            artifacts: None,
            internal_base_url: None,
            artifact_mcp_key: self
                .artifacts
                .as_ref()
                .map(|_| self.api_key.artifact_mcp_key()),
        }
    }

    fn swarm_config(&self) -> SwarmConfig {
        SwarmConfig {
            bind_addr: self.bind_addr,
            api_key: self.api_key.clone(),
            workspace_root: self.workspace_root.clone(),
            session_store: SessionStoreConfig {
                locator: Some(self.session_store_locator.clone()),
                engine: self.store_engine.clone(),
                credential_env: None,
                access: StoreAccess::ReadWrite,
            },
            model: ModelConfig {
                default_model: self.model.clone(),
                credential_env: None,
            },
            sse_heartbeat: self.sse_heartbeat,
            automations: self.automations,
            artifacts: self.artifacts.clone(),
        }
    }
}

/// Parse the engine surface and cross-check it against the endpoint shape.
///
/// Contradictions fail here, at configuration time, instead of surfacing as a
/// confusing connection error later:
///
/// - a non-loopback endpoint must use `never` (this process cannot spawn a
///   local engine for a remote address) and must name its token variable;
/// - the token variable must be a variable name and hold a non-empty value;
/// - the loopback default reuses the local engine's fixed development token.
fn rivet_config<F>(lookup: &F) -> Result<RivetConfig, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let endpoint_value =
        lookup(RIVET_ENDPOINT_ENV).unwrap_or_else(|| DEFAULT_RIVET_ENDPOINT.to_owned());
    let endpoint = validate_rivet_endpoint(&endpoint_value, RIVET_ENDPOINT_ENV)?;
    let loopback = is_loopback_endpoint(&endpoint);

    let engine_spawn = match lookup(RIVET_ENGINE_SPAWN_ENV) {
        Some(value) => RivetEngineSpawn::parse(&value, RIVET_ENGINE_SPAWN_ENV)?,
        None => RivetEngineSpawn::Always,
    };
    if !loopback && engine_spawn.is_local() {
        return Err(ConfigError::Invalid {
            variable: RIVET_ENGINE_SPAWN_ENV,
            reason: format!(
                "must be `never` for the non-loopback engine endpoint {endpoint}; a local \
                 engine is only spawned for a loopback endpoint"
            ),
        });
    }

    let token_env = match lookup(RIVET_TOKEN_ENV) {
        Some(name) => {
            if !is_env_var_name(&name) {
                return Err(ConfigError::Invalid {
                    variable: RIVET_TOKEN_ENV,
                    reason: "expected an environment variable name, not a value".to_owned(),
                });
            }
            match lookup(&name) {
                Some(value) if !value.trim().is_empty() => {}
                Some(_) => {
                    return Err(ConfigError::Invalid {
                        variable: RIVET_TOKEN_ENV,
                        reason: format!("{name} is set but empty"),
                    });
                }
                None => {
                    return Err(ConfigError::Invalid {
                        variable: RIVET_TOKEN_ENV,
                        reason: format!("{name} is not set"),
                    });
                }
            }
            Some(name)
        }
        None => {
            if !loopback {
                return Err(ConfigError::Invalid {
                    variable: RIVET_TOKEN_ENV,
                    reason: format!(
                        "required for the non-loopback engine endpoint {endpoint}; name the \
                         variable that holds the engine token"
                    ),
                });
            }
            None
        }
    };

    let namespace = validate_rivet_identity(
        lookup(RIVET_NAMESPACE_ENV).unwrap_or_else(|| DEFAULT_RIVET_NAMESPACE.to_owned()),
        RIVET_NAMESPACE_ENV,
    )?;
    let pool = validate_rivet_identity(
        lookup(RIVET_POOL_ENV).unwrap_or_else(|| DEFAULT_RIVET_POOL.to_owned()),
        RIVET_POOL_ENV,
    )?;

    Ok(RivetConfig {
        endpoint,
        token_env,
        namespace,
        pool,
        engine_spawn,
    })
}

/// Run the process until shutdown. Errors are startup/runtime failures of this
/// process; none of them is repaired by opening a local store.
///
/// Compatibility wrapper: a `rivet` build serves Cluster without HTTP
/// telemetry, a build without it serves Mini. Telemetry-owning callers use the
/// `*_with_process_telemetry` entries so both modes share one initialization.
pub async fn run(config: BootstrapConfig) -> Result<(), BootstrapError> {
    #[cfg(not(feature = "rivet"))]
    return run_mini(config).await;
    #[cfg(feature = "rivet")]
    run_cluster(config, launch::LaunchEnv::plain()).await
}

#[cfg(feature = "rivet")]
async fn run_cluster(
    config: BootstrapConfig,
    env: launch::LaunchEnv,
) -> Result<(), BootstrapError> {
    let token = config
        .rivet
        .resolve_token(|name| std::env::var(name).ok())?;
    tracing::info!(
        endpoint = %config.rivet.endpoint_string(),
        namespace = %config.rivet.namespace,
        pool = %config.rivet.pool,
        engine_spawn = config.rivet.engine_spawn.as_str(),
        "rivet engine configuration"
    );
    preflight_external_engine(&config.rivet).await?;
    launch::run_process(config, launch::LaunchMode::Cluster { token }, env).await
}

/// Claim the gateway address before any store is opened, so a conflict leaves
/// no session pool, state pool or registry behind. The bound address is
/// returned because port `0` is resolved by the OS.
async fn bind_listener(addr: SocketAddr) -> Result<(TcpListener, SocketAddr), BootstrapError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|error| BootstrapError::Bind {
            addr,
            reason: error.to_string(),
        })?;
    let bound = listener
        .local_addr()
        .map_err(|error| BootstrapError::Bind {
            addr,
            reason: error.to_string(),
        })?;
    Ok((listener, bound))
}

/// Run Cluster and, when configured, observe its HTTP gateway.
///
/// The telemetry handle is the one `telemetry::init` produced; `None` keeps the
/// disabled path (no middleware, no exporters). The guard itself is owned by
/// `main`, not here: its flush must happen after this function returns and the
/// stores are closed.
#[cfg(all(feature = "rivet", feature = "telemetry"))]
pub async fn run_with_telemetry(
    config: BootstrapConfig,
    telemetry: Option<crate::telemetry::HttpTelemetry>,
) -> Result<(), BootstrapError> {
    let env = launch::LaunchEnv::from_process(crate::telemetry::ProcessTelemetry {
        http: telemetry,
        metrics: None,
    });
    run_cluster(config, env).await
}

/// Cluster entry for the process-level handle `main` built once for both modes.
#[cfg(all(feature = "rivet", feature = "telemetry"))]
pub async fn run_with_process_telemetry(
    config: BootstrapConfig,
    telemetry: crate::telemetry::ProcessTelemetry,
) -> Result<(), BootstrapError> {
    run_cluster(config, launch::LaunchEnv::from_process(telemetry)).await
}

/// Mini entry for the same process-level handle; a full build running `--mini`
/// and a telemetry-only build take this path.
#[cfg(feature = "telemetry")]
pub async fn run_mini_with_process_telemetry(
    config: BootstrapConfig,
    telemetry: crate::telemetry::ProcessTelemetry,
) -> Result<(), BootstrapError> {
    launch::run_process(
        config,
        launch::LaunchMode::Mini,
        launch::LaunchEnv::from_process(telemetry),
    )
    .await
}

/// A bounded TCP probe of an engine this process must not spawn.
///
/// It only proves that a listener exists at the configured address; the real
/// handshake still happens in the registry task and reports its own failure.
/// The probe runs before either database is opened so an unreachable
/// engine stops the process without a half-initialized deployment.
#[cfg(feature = "rivet")]
async fn preflight_external_engine(rivet: &RivetConfig) -> Result<(), BootstrapError> {
    if rivet.engine_spawn.is_local() {
        return Ok(());
    }
    let endpoint = rivet.endpoint_string();
    let unreachable = |reason: String| BootstrapError::RivetUnreachable {
        endpoint: endpoint.clone(),
        reason: format!(
            "{reason} (this process does not spawn a local engine; \
             {RIVET_ENGINE_SPAWN_ENV}=never)"
        ),
    };
    let host = rivet
        .endpoint
        .host_str()
        .ok_or_else(|| unreachable("the endpoint has no host".to_owned()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = rivet
        .endpoint
        .port_or_known_default()
        .ok_or_else(|| unreachable("the endpoint has no port".to_owned()))?;

    match tokio::time::timeout(
        RIVET_PREFLIGHT_TIMEOUT,
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await
    {
        Ok(Ok(_stream)) => {
            tracing::info!(endpoint = %endpoint, "external rivet engine accepted a TCP probe");
            Ok(())
        }
        Ok(Err(error)) => Err(unreachable(format!("TCP connect failed: {error}"))),
        Err(_) => Err(unreachable(format!(
            "TCP connect timed out after {} seconds",
            RIVET_PREFLIGHT_TIMEOUT.as_secs()
        ))),
    }
}

/// The sandbox service rejects empty or whitespace-bearing tokens; fail before
/// the first session instead of discovering it on the wire.
fn validate_sandbox_token(value: &str, variable: &'static str) -> Result<(), ConfigError> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(ConfigError::Invalid {
            variable,
            reason: "must be non-empty and contain no whitespace".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "bootstrap_test.rs"]
mod tests;
