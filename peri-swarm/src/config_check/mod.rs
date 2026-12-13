//! Read-only configuration preflight (`peri-swarm check-config`).
//!
//! The command parses the deployment environment through the same
//! [`BootstrapConfig`] path as serve, reports non-secret facts and, only with
//! `--probe`, observes reachability through [`probe`]. It never opens a
//! migration, creates a session, starts a scheduler, binds a port or renders a
//! credential.

mod probe;
mod report;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use report::{
    compare, load_baseline, render_comparison_text, render_json, render_text, BaselineError,
    BuildReport, CapabilitiesReport, CheckEntry, CheckMode, CheckReport, CheckStatus, Comparison,
    ComparisonEntry, ComparisonKind, ContractReport, FeatureReport, UnverifiedEntry,
    CONFIG_PARSE_ID, REPORT_VERSION,
};

use crate::bootstrap::{
    BootstrapConfig, RivetEngineSpawn, MACHINE_ID_ENV, RIVET_ENDPOINT_ENV, RIVET_ENGINE_SPAWN_ENV,
    RIVET_TOKEN_ENV, SESSION_STORE_ENV, SETTINGS_JSON_ENV, STATE_STORE_ENV, STORE_ENGINE_ENV,
};
use crate::config::{
    ConfigError, API_KEY_ENV, BIND_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_TOKEN_ENV, SETTINGS_PATH_ENV,
    WORKSPACE_ROOT_ENV,
};
use crate::telemetry_env;

/// What to inspect and whether to touch the deployment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckOptions {
    pub mode: CheckMode,
    pub probe: bool,
    pub compare: Option<PathBuf>,
}

/// A report plus optional comparison diagnostics. A baseline failure does not
/// hide the report; it is returned in `comparison_error` and exits 1.
#[derive(Clone, Debug)]
pub struct CheckOutcome {
    pub report: CheckReport,
    pub comparison: Option<Comparison>,
    pub comparison_error: Option<String>,
    pub exit_code: u8,
}

/// An environment snapshot. Tests pass an explicit map; the CLI reads the
/// process environment once, so parsing and probing see the same values.
#[derive(Clone, Default)]
pub struct CheckEnv {
    values: BTreeMap<String, String>,
}

impl std::fmt::Debug for CheckEnv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Values are deployment secrets; only the snapshot size is diagnosable.
        formatter
            .debug_struct("CheckEnv")
            .field("variables", &self.values.len())
            .finish()
    }
}

impl CheckEnv {
    #[must_use]
    pub fn from_process() -> Self {
        // Match `std::env::var`: a non-Unicode name or value is treated as
        // unset instead of panicking the preflight.
        Self {
            values: std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            values: pairs
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        }
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }

    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
}

/// Run against the process environment.
pub async fn run_from_env(options: CheckOptions) -> CheckOutcome {
    run_with_env(options, &CheckEnv::from_process()).await
}

/// Run against an explicit environment snapshot.
pub async fn run_with_env(options: CheckOptions, env: &CheckEnv) -> CheckOutcome {
    let report = run_report(&options, env).await;
    finish(report, options.compare.as_deref())
}

async fn run_report(options: &CheckOptions, env: &CheckEnv) -> CheckReport {
    if options.mode == CheckMode::Cluster && !cfg!(feature = "rivet") {
        return CheckReport::new(
            BuildReport::current(options.mode),
            CapabilitiesReport::default(),
            vec![CheckEntry::new(
                "build.rivet_feature",
                CheckStatus::Invalid,
                true,
                "build",
                "cluster mode requires the `rivet` feature; rebuild with it or run --mini",
            )],
            Vec::new(),
        );
    }
    let config = match BootstrapConfig::from_env_map_for_mode(
        |name| env.get(name),
        options.mode == CheckMode::Mini,
    ) {
        Ok(config) => config,
        Err(error) => return parse_failure_report(options.mode, &error),
    };
    let mut inspection = inspect(&config, options.mode, env, options.probe);
    if options.probe {
        inspection
            .checks
            .extend(probe::run(&config, options.mode, env).await);
    }
    inspection.into_report(options.mode)
}

fn finish(report: CheckReport, baseline: Option<&std::path::Path>) -> CheckOutcome {
    let mut comparison = None;
    let mut comparison_error = None;
    let mut exit_code = u8::from(report.blocks());
    if let Some(path) = baseline {
        match load_baseline(path) {
            Ok(previous) => {
                let result = compare(&previous, &report);
                if result.regressions() > 0 {
                    exit_code = 1;
                }
                comparison = Some(result);
            }
            Err(error) => {
                exit_code = 1;
                comparison_error = Some(error.to_string());
            }
        }
    }
    CheckOutcome {
        report,
        comparison,
        comparison_error,
        exit_code,
    }
}

fn parse_failure_report(mode: CheckMode, error: &ConfigError) -> CheckReport {
    let (source, detail) = match error {
        ConfigError::MissingEnv(variable) => (
            *variable,
            "missing required environment variable".to_owned(),
        ),
        ConfigError::Invalid { variable, reason } => {
            (*variable, safe_parse_reason(variable, reason))
        }
        ConfigError::Io { variable, .. } => {
            (*variable, "cannot read the configured source".to_owned())
        }
    };
    CheckReport::new(
        BuildReport::current(mode),
        CapabilitiesReport::default(),
        vec![CheckEntry::new(
            CONFIG_PARSE_ID,
            CheckStatus::Invalid,
            true,
            source,
            detail,
        )],
        Vec::new(),
    )
}

struct Inspection {
    checks: Vec<CheckEntry>,
    capabilities: CapabilitiesReport,
    unverified: Vec<UnverifiedEntry>,
}

impl Inspection {
    fn into_report(self, mode: CheckMode) -> CheckReport {
        CheckReport::new(
            BuildReport::current(mode),
            self.capabilities,
            self.checks,
            self.unverified,
        )
    }
}

fn inspect(
    config: &BootstrapConfig,
    mode: CheckMode,
    env: &CheckEnv,
    probe_requested: bool,
) -> Inspection {
    let mut checks = Vec::new();
    checks.push(CheckEntry::new(
        "config.api_key",
        CheckStatus::Ok,
        true,
        API_KEY_ENV,
        "deployment bearer key is present",
    ));
    checks.push(CheckEntry::new(
        "config.session_store",
        CheckStatus::Ok,
        true,
        SESSION_STORE_ENV,
        format!(
            "session store target is {}",
            config.session_store_locator.target()
        ),
    ));
    checks.push(CheckEntry::new(
        "config.state_store",
        CheckStatus::Ok,
        true,
        STATE_STORE_ENV,
        format!(
            "state store target is {}",
            config.state_store_locator.target()
        ),
    ));
    checks.push(CheckEntry::new(
        "config.store_separation",
        CheckStatus::Ok,
        true,
        STATE_STORE_ENV,
        "state store names a different database from the session store",
    ));
    checks.push(CheckEntry::new(
        "config.machine_id",
        CheckStatus::Ok,
        true,
        MACHINE_ID_ENV,
        "stable machine UUID is present",
    ));
    checks.push(CheckEntry::new(
        "config.workspace_root",
        CheckStatus::Ok,
        true,
        WORKSPACE_ROOT_ENV,
        "workspace root is absolute and normalized",
    ));
    checks.push(CheckEntry::new(
        "config.bind",
        CheckStatus::Ok,
        false,
        BIND_ENV,
        match mode {
            CheckMode::Mini => format!("gateway bind is {}. Mini enables host files, plugins and local command execution for a single trusted operator", config.bind_addr),
            CheckMode::Cluster => format!("gateway bind is {}", config.bind_addr),
        },
    ));
    checks.push(CheckEntry::new(
        "config.store_engine",
        CheckStatus::Ok,
        false,
        STORE_ENGINE_ENV,
        format!("store engine is {}", config.store_engine),
    ));
    checks.push(CheckEntry::new(
        "config.automations",
        CheckStatus::Ok,
        false,
        "PERI_SWARM_AUTOMATIONS_ENABLED",
        if config.automations.enabled {
            "automations are enabled"
        } else {
            "automations are disabled"
        },
    ));

    checks.extend(sandbox_checks(config));
    checks.extend(vault_checks(config, env));
    let model = model_check(config, env);
    checks.push(model.check.clone());
    checks.extend(telemetry_checks(env));

    let (rivet_checks, rivet_probe) = rivet_checks(config, mode);
    checks.extend(rivet_checks);
    checks.push(CheckEntry::new(
        "build.rivet_feature",
        if mode == CheckMode::Cluster {
            CheckStatus::Ok
        } else {
            CheckStatus::Skipped
        },
        mode == CheckMode::Cluster,
        "build",
        if mode == CheckMode::Cluster {
            "the `rivet` feature is compiled"
        } else {
            "mini does not require the `rivet` feature"
        },
    ));

    let telemetry = telemetry_capability(env);
    let capabilities = CapabilitiesReport {
        scheduler: config.automations.enabled,
        engine: mode == CheckMode::Cluster && cfg!(feature = "rivet"),
        sandbox: config.sandbox.is_some(),
        vault: config.vaults.key().is_some(),
        tls: config.vaults.key().is_some() && vault_tls_valid(config, env),
        telemetry: telemetry.enabled,
        automations: config.automations.enabled,
        passthrough: config.openai_passthrough.is_some(),
        model: model.configured,
        approvals: true,
    };

    let unverified = if probe_requested {
        Vec::new()
    } else {
        let mut unverified = vec![
            UnverifiedEntry {
                id: probe::STATE_STORE_ID.to_owned(),
                source: STATE_STORE_ENV.to_owned(),
            },
            UnverifiedEntry {
                id: probe::SESSION_STORE_ID.to_owned(),
                source: SESSION_STORE_ENV.to_owned(),
            },
        ];
        if config.sandbox.is_some() {
            unverified.push(UnverifiedEntry {
                id: probe::SANDBOX_ID.to_owned(),
                source: SANDBOX_BASE_URL_ENV.to_owned(),
            });
        }
        if config.vaults.key().is_some() {
            unverified.push(UnverifiedEntry {
                id: probe::VAULT_ID.to_owned(),
                source: SANDBOX_TOKEN_ENV.to_owned(),
            });
        }
        if let Some(source) = rivet_probe {
            unverified.push(UnverifiedEntry {
                id: probe::RIVET_ID.to_owned(),
                source: source.to_owned(),
            });
        }
        if let Some(source) = telemetry.probe_source {
            unverified.push(UnverifiedEntry {
                id: probe::TELEMETRY_ID.to_owned(),
                source: source.to_owned(),
            });
        }
        unverified
    };

    Inspection {
        checks,
        capabilities,
        unverified,
    }
}

fn sandbox_checks(config: &BootstrapConfig) -> Vec<CheckEntry> {
    if config.sandbox.is_none() {
        return vec![
            CheckEntry::new(
                "config.sandbox_url",
                CheckStatus::Skipped,
                false,
                SANDBOX_BASE_URL_ENV,
                "sandbox service is not configured",
            ),
            CheckEntry::new(
                "config.sandbox_credential",
                CheckStatus::Skipped,
                false,
                SANDBOX_TOKEN_ENV,
                "sandbox service is not configured",
            ),
        ];
    }
    vec![
        CheckEntry::new(
            "config.sandbox_url",
            CheckStatus::Ok,
            false,
            SANDBOX_BASE_URL_ENV,
            "sandbox service is configured",
        ),
        CheckEntry::new(
            "config.sandbox_credential",
            CheckStatus::Ok,
            true,
            SANDBOX_TOKEN_ENV,
            "sandbox bearer token is configured",
        ),
    ]
}

fn vault_checks(config: &BootstrapConfig, env: &CheckEnv) -> Vec<CheckEntry> {
    let key_source = config
        .vaults
        .key_env_name()
        .unwrap_or("PERI_SWARM_VAULT_KEY_ENV");
    if config.vaults.key().is_none() {
        return vec![
            CheckEntry::new(
                "config.vault_key",
                CheckStatus::Skipped,
                false,
                key_source,
                "vault is disabled",
            ),
            CheckEntry::new(
                "config.vault_tls",
                CheckStatus::Skipped,
                false,
                "PERI_SWARM_VAULT_TLS_CERT_FILE",
                "vault is disabled",
            ),
            CheckEntry::new(
                "config.vault_bridge",
                CheckStatus::Skipped,
                false,
                SANDBOX_TOKEN_ENV,
                "vault is disabled",
            ),
        ];
    }
    let (tls_status, tls_detail) = vault_tls_check(env);
    let bridge_ok = config
        .sandbox
        .as_ref()
        .and_then(|sandbox| sandbox.token.as_deref())
        .is_some();
    vec![
        CheckEntry::new(
            "config.vault_key",
            CheckStatus::Ok,
            true,
            key_source,
            "vault key is configured",
        ),
        CheckEntry::new(
            "config.vault_tls",
            tls_status,
            true,
            "PERI_SWARM_VAULT_TLS_CERT_FILE",
            tls_detail,
        ),
        CheckEntry::new(
            "config.vault_bridge",
            if bridge_ok {
                CheckStatus::Ok
            } else {
                CheckStatus::Missing
            },
            true,
            SANDBOX_TOKEN_ENV,
            if bridge_ok {
                "sandbox bearer token is available for the vault bridge"
            } else {
                "the vault bridge requires the sandbox bearer token"
            },
        ),
    ]
}

fn vault_tls_valid(config: &BootstrapConfig, env: &CheckEnv) -> bool {
    config.vaults.key().is_some() && matches!(vault_tls_check(env).0, CheckStatus::Ok)
}

fn vault_tls_check(env: &CheckEnv) -> (CheckStatus, String) {
    #[cfg(unix)]
    {
        match crate::bootstrap::vaults::validate_tls(|name| env.get(name).map(PathBuf::from)) {
            Ok(()) => (CheckStatus::Ok, "vault TLS material is readable".to_owned()),
            Err(error) => (CheckStatus::Invalid, config_reason(&error)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = env;
        (
            CheckStatus::Invalid,
            "the private vault bridge requires a Unix host".to_owned(),
        )
    }
}

/// Settings documents can hold provider credentials, so their parse errors are
/// reported as one fixed reason instead of echoing the serde text. Other
/// configuration reasons are already built from fixed strings or validated
/// addresses without userinfo.
fn safe_parse_reason(variable: &'static str, reason: &str) -> String {
    if matches!(
        variable,
        SETTINGS_JSON_ENV | SETTINGS_PATH_ENV | crate::http::openai::OPENAI_PASSTHROUGH_ENV
    ) {
        "the settings or passthrough configuration is invalid".to_owned()
    } else {
        reason.to_owned()
    }
}

fn config_reason(error: &ConfigError) -> String {
    match error {
        ConfigError::MissingEnv(variable) => {
            format!("missing required environment variable {variable}")
        }
        ConfigError::Invalid { reason, .. } => reason.clone(),
        ConfigError::Io { .. } => "cannot read the configured source".to_owned(),
    }
}

struct ModelCheck {
    check: CheckEntry,
    configured: bool,
}

fn model_check(config: &BootstrapConfig, env: &CheckEnv) -> ModelCheck {
    let document = if let Some(document) = config.settings_json.as_deref() {
        Some((document.to_owned(), SETTINGS_JSON_ENV))
    } else if config.openai_passthrough.is_some() {
        match env.get(SETTINGS_PATH_ENV) {
            Some(path) => match std::fs::read_to_string(&path) {
                Ok(document) => Some((document, SETTINGS_PATH_ENV)),
                Err(_) => {
                    return ModelCheck {
                        check: CheckEntry::new(
                            "config.model_settings",
                            CheckStatus::Invalid,
                            false,
                            SETTINGS_PATH_ENV,
                            "the settings document could not be read",
                        ),
                        configured: false,
                    };
                }
            },
            None => None,
        }
    } else {
        None
    };
    let Some((document, source)) = document else {
        return ModelCheck {
            check: CheckEntry::new(
                "config.model_settings",
                CheckStatus::Skipped,
                false,
                SETTINGS_JSON_ENV,
                "no model settings document is injected",
            ),
            configured: false,
        };
    };
    match crate::config::parse_settings_profiles(&document) {
        Ok(profiles) => ModelCheck {
            check: CheckEntry::new(
                "config.model_settings",
                CheckStatus::Ok,
                false,
                source,
                format!(
                    "{} profile slot(s) configured, {} unknown slot(s) ignored",
                    profiles.bindings.len(),
                    profiles.unknown_slots.len()
                ),
            ),
            configured: !profiles.bindings.is_empty(),
        },
        Err(_) => ModelCheck {
            check: CheckEntry::new(
                "config.model_settings",
                CheckStatus::Invalid,
                false,
                source,
                "the settings document is not a valid typed settings document",
            ),
            configured: false,
        },
    }
}

struct TelemetryCheck {
    enabled: bool,
    probe_source: Option<&'static str>,
}

fn telemetry_checks(env: &CheckEnv) -> Vec<CheckEntry> {
    let requested = telemetry_env::export_requested(|name| env.get(name));
    let Some(variable) = requested else {
        return vec![
            CheckEntry::new(
                "config.telemetry_endpoint",
                CheckStatus::Skipped,
                false,
                telemetry_env::ENV_ENDPOINT,
                "OTLP export is not requested",
            ),
            CheckEntry::new(
                "build.telemetry_feature",
                CheckStatus::Skipped,
                false,
                "build",
                "OTLP export is not requested",
            ),
        ];
    };
    let feature = if cfg!(feature = "telemetry") {
        CheckEntry::new(
            "build.telemetry_feature",
            CheckStatus::Ok,
            true,
            variable,
            "the `telemetry` feature is compiled",
        )
    } else {
        CheckEntry::new(
            "build.telemetry_feature",
            CheckStatus::Invalid,
            true,
            variable,
            "OTLP export requires the `telemetry` feature",
        )
    };
    #[cfg(feature = "telemetry")]
    let endpoint = {
        let config = crate::telemetry::TelemetryConfig::from_env_map(|name| env.get(name));
        match config.validate() {
            Ok(()) => CheckEntry::new(
                "config.telemetry_endpoint",
                CheckStatus::Ok,
                false,
                variable,
                "OTLP configuration is valid",
            ),
            Err(error) => CheckEntry::new(
                "config.telemetry_endpoint",
                CheckStatus::Invalid,
                false,
                error.variable,
                error.reason,
            ),
        }
    };
    #[cfg(not(feature = "telemetry"))]
    let endpoint = CheckEntry::new(
        "config.telemetry_endpoint",
        CheckStatus::Skipped,
        false,
        variable,
        "this build has no telemetry feature",
    );
    vec![endpoint, feature]
}

fn telemetry_capability(env: &CheckEnv) -> TelemetryCheck {
    let Some(variable) = telemetry_env::export_requested(|name| env.get(name)) else {
        return TelemetryCheck {
            enabled: false,
            probe_source: None,
        };
    };
    #[cfg(feature = "telemetry")]
    {
        let config = crate::telemetry::TelemetryConfig::from_env_map(|name| env.get(name));
        let valid = config.validate().is_ok();
        TelemetryCheck {
            enabled: valid,
            probe_source: valid.then_some(variable),
        }
    }
    #[cfg(not(feature = "telemetry"))]
    {
        let _ = variable;
        TelemetryCheck {
            enabled: false,
            probe_source: None,
        }
    }
}

fn rivet_checks(
    config: &BootstrapConfig,
    mode: CheckMode,
) -> (Vec<CheckEntry>, Option<&'static str>) {
    if mode == CheckMode::Mini {
        return (
            vec![
                CheckEntry::new(
                    "config.rivet_endpoint",
                    CheckStatus::Skipped,
                    false,
                    RIVET_ENDPOINT_ENV,
                    "mini does not use an engine",
                ),
                CheckEntry::new(
                    "config.rivet_engine_spawn",
                    CheckStatus::Skipped,
                    false,
                    RIVET_ENGINE_SPAWN_ENV,
                    "mini does not use an engine",
                ),
                CheckEntry::new(
                    "config.rivet_token",
                    CheckStatus::Skipped,
                    false,
                    RIVET_TOKEN_ENV,
                    "mini does not use an engine",
                ),
            ],
            None,
        );
    }
    let token = if config.rivet.token_env.is_some() {
        "the engine token variable is set"
    } else {
        "the loopback default token is used"
    };
    let probe_source = if matches!(
        config.rivet.engine_spawn,
        RivetEngineSpawn::Always | RivetEngineSpawn::Auto
    ) {
        None
    } else {
        Some(RIVET_ENDPOINT_ENV)
    };
    (
        vec![
            CheckEntry::new(
                "config.rivet_endpoint",
                CheckStatus::Ok,
                true,
                RIVET_ENDPOINT_ENV,
                "engine endpoint is valid",
            ),
            CheckEntry::new(
                "config.rivet_engine_spawn",
                CheckStatus::Ok,
                true,
                RIVET_ENGINE_SPAWN_ENV,
                format!(
                    "engine spawn mode is {}",
                    config.rivet.engine_spawn.as_str()
                ),
            ),
            CheckEntry::new(
                "config.rivet_token",
                CheckStatus::Ok,
                true,
                RIVET_TOKEN_ENV,
                token,
            ),
        ],
        probe_source,
    )
}

#[cfg(test)]
#[path = "../config_check_test.rs"]
mod tests;
