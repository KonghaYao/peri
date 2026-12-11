//! The stable `check-config` report schema and its baseline comparison.
//!
//! `report_version = 1` fixes every key and its order. Values are selected
//! from non-secret facts only: variable names, booleans, enum spellings, store
//! `target()` (host/port/database) and fixed reasons. The report never carries
//! an API key, DSN credential, sandbox/vault token, settings secret or session
//! identity, so there is no runtime redaction layer (`ARC-SECRET-001`).

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const REPORT_VERSION: u32 = 1;
pub const CONFIG_PARSE_ID: &str = "config.parse";

/// One of the two deployment modes `check-config` can inspect.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckMode {
    Mini,
    Cluster,
}

impl CheckMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Cluster => "cluster",
        }
    }

    #[must_use]
    pub const fn default_for_build() -> Self {
        if cfg!(feature = "rivet") {
            Self::Cluster
        } else {
            Self::Mini
        }
    }
}

impl fmt::Display for CheckMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Check outcome (§2.6). Only `missing`, `invalid` and `failed` make the
/// command exit non-zero; `unverified` and `skipped` are informational.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Missing,
    Invalid,
    Failed,
    Unverified,
    Skipped,
}

impl CheckStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Invalid => "invalid",
            Self::Failed => "failed",
            Self::Unverified => "unverified",
            Self::Skipped => "skipped",
        }
    }

    #[must_use]
    pub const fn blocks(self) -> bool {
        matches!(self, Self::Missing | Self::Invalid | Self::Failed)
    }
}

impl fmt::Display for CheckStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One check. `source` is an environment variable name, a build fact name or
/// `-`; `detail` is a fixed reason, never a parsed value.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckEntry {
    pub id: String,
    pub status: CheckStatus,
    pub required: bool,
    pub source: String,
    pub detail: String,
}

impl CheckEntry {
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        status: CheckStatus,
        required: bool,
        source: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            status,
            required,
            source: source.into(),
            detail: detail.into(),
        }
    }
}

/// A probe this invocation did not run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnverifiedEntry {
    pub id: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContractReport {
    pub version: String,
    pub state_schema_version: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct FeatureReport {
    pub rivet: bool,
    pub telemetry: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct BuildReport {
    pub features: FeatureReport,
    pub default_mode: CheckMode,
    pub requested_mode: CheckMode,
}

impl BuildReport {
    #[must_use]
    pub fn current(requested_mode: CheckMode) -> Self {
        Self {
            features: FeatureReport {
                rivet: cfg!(feature = "rivet"),
                telemetry: cfg!(feature = "telemetry"),
            },
            default_mode: CheckMode::default_for_build(),
            requested_mode,
        }
    }
}

/// Deployment capabilities, independent of reachability. A `false` value can be
/// a compile-time omission, an off switch or a missing optional configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CapabilitiesReport {
    pub scheduler: bool,
    pub engine: bool,
    pub sandbox: bool,
    pub vault: bool,
    pub tls: bool,
    pub telemetry: bool,
    pub automations: bool,
    pub passthrough: bool,
    pub model: bool,
    pub approvals: bool,
}

impl CapabilitiesReport {
    /// Fixed capability order used by text and comparison output.
    #[must_use]
    pub const fn entries(&self) -> [(&'static str, bool); 10] {
        [
            ("scheduler", self.scheduler),
            ("engine", self.engine),
            ("sandbox", self.sandbox),
            ("vault", self.vault),
            ("tls", self.tls),
            ("telemetry", self.telemetry),
            ("automations", self.automations),
            ("passthrough", self.passthrough),
            ("model", self.model),
            ("approvals", self.approvals),
        ]
    }
}

/// One complete preflight observation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckReport {
    pub report_version: u32,
    pub contract: ContractReport,
    pub build: BuildReport,
    pub capabilities: CapabilitiesReport,
    pub checks: Vec<CheckEntry>,
    pub unverified: Vec<UnverifiedEntry>,
}

impl CheckReport {
    #[must_use]
    pub fn new(
        build: BuildReport,
        capabilities: CapabilitiesReport,
        checks: Vec<CheckEntry>,
        unverified: Vec<UnverifiedEntry>,
    ) -> Self {
        Self {
            report_version: REPORT_VERSION,
            contract: ContractReport {
                version: crate::http::CONTRACT_VERSION.to_owned(),
                state_schema_version: crate::store::SWARM_STATE_SCHEMA_VERSION,
            },
            build,
            capabilities,
            checks,
            unverified,
        }
    }

    /// Whether any check forbids starting this deployment.
    #[must_use]
    pub fn blocks(&self) -> bool {
        self.checks.iter().any(|check| check.status.blocks())
    }

    #[must_use]
    pub fn check(&self, id: &str) -> Option<&CheckEntry> {
        self.checks.iter().find(|check| check.id == id)
    }
}

/// Render one line per item. Details are JSON-quoted so a reason containing a
/// newline cannot break the one-line-per-item contract.
#[must_use]
pub fn render_text(report: &CheckReport) -> String {
    let mut text = String::new();
    text.push_str(&format!("report_version={}\n", report.report_version));
    text.push_str(&format!(
        "contract version={} state_schema_version={}\n",
        report.contract.version, report.contract.state_schema_version
    ));
    text.push_str(&format!(
        "build features.rivet={} features.telemetry={} default_mode={} requested_mode={}\n",
        report.build.features.rivet,
        report.build.features.telemetry,
        report.build.default_mode,
        report.build.requested_mode
    ));
    for (name, value) in report.capabilities.entries() {
        text.push_str(&format!("capability {name}={value}\n"));
    }
    for check in &report.checks {
        text.push_str(&format!(
            "check {} status={} required={} source={} detail={}\n",
            check.id,
            check.status,
            check.required,
            check.source,
            quote(&check.detail)
        ));
    }
    for unverified in &report.unverified {
        text.push_str(&format!(
            "unverified {} source={}\n",
            unverified.id, unverified.source
        ));
    }
    text
}

/// Stable JSON. `serde_json` preserves struct field order, so two runs with the
/// same facts are byte-identical.
#[must_use]
pub fn render_json(report: &CheckReport) -> String {
    serde_json::to_string_pretty(report).expect("a CheckReport is always serializable")
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// One difference between a baseline and the current report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComparisonEntry {
    pub kind: ComparisonKind,
    pub subject: String,
    pub baseline: String,
    pub current: String,
    pub regression: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComparisonKind {
    Mode,
    Feature,
    Capability,
    Check,
}

impl ComparisonKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Feature => "feature",
            Self::Capability => "capability",
            Self::Check => "check",
        }
    }
}

/// Every difference, in a fixed order: mode, features, capabilities, checks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Comparison {
    pub entries: Vec<ComparisonEntry>,
}

impl Comparison {
    #[must_use]
    pub fn regressions(&self) -> usize {
        self.entries.iter().filter(|entry| entry.regression).count()
    }

    #[must_use]
    pub fn changed(&self) -> usize {
        self.entries.len() - self.regressions()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Compare only check ids/statuses and capabilities (plus mode/features, which
/// change the meaning of both). Address and credential differences never enter
/// a report, so they cannot become a regression.
#[must_use]
pub fn compare(baseline: &CheckReport, current: &CheckReport) -> Comparison {
    let mut entries = Vec::new();
    if baseline.build.requested_mode != current.build.requested_mode {
        entries.push(ComparisonEntry {
            kind: ComparisonKind::Mode,
            subject: "requested_mode".to_owned(),
            baseline: baseline.build.requested_mode.to_string(),
            current: current.build.requested_mode.to_string(),
            regression: false,
        });
    }
    for (name, before, after) in [
        (
            "rivet",
            baseline.build.features.rivet,
            current.build.features.rivet,
        ),
        (
            "telemetry",
            baseline.build.features.telemetry,
            current.build.features.telemetry,
        ),
    ] {
        if before != after {
            entries.push(ComparisonEntry {
                kind: ComparisonKind::Feature,
                subject: name.to_owned(),
                baseline: before.to_string(),
                current: after.to_string(),
                regression: false,
            });
        }
    }

    // A mode or feature difference explains capability differences; comparing
    // Mini with Cluster must report them as changed, not as a lost capability.
    let build_changed = baseline.build.requested_mode != current.build.requested_mode
        || baseline.build.features.rivet != current.build.features.rivet
        || baseline.build.features.telemetry != current.build.features.telemetry;
    let baseline_capabilities = baseline.capabilities.entries();
    for (name, after) in current.capabilities.entries() {
        let before = baseline_capabilities
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, value)| *value)
            .unwrap_or(false);
        if before != after {
            entries.push(ComparisonEntry {
                kind: ComparisonKind::Capability,
                subject: name.to_owned(),
                baseline: before.to_string(),
                current: after.to_string(),
                regression: before && !after && !build_changed,
            });
        }
    }

    for check in &current.checks {
        match baseline.check(&check.id) {
            Some(previous) if previous.status != check.status => {
                entries.push(ComparisonEntry {
                    kind: ComparisonKind::Check,
                    subject: check.id.clone(),
                    baseline: previous.status.to_string(),
                    current: check.status.to_string(),
                    regression: previous.status == CheckStatus::Ok && check.status.blocks(),
                });
            }
            Some(_) => {}
            None => entries.push(ComparisonEntry {
                kind: ComparisonKind::Check,
                subject: check.id.clone(),
                baseline: "absent".to_owned(),
                current: check.status.to_string(),
                regression: false,
            }),
        }
    }
    for previous in &baseline.checks {
        if current.check(&previous.id).is_none() {
            entries.push(ComparisonEntry {
                kind: ComparisonKind::Check,
                subject: previous.id.clone(),
                baseline: previous.status.to_string(),
                current: "absent".to_owned(),
                regression: false,
            });
        }
    }
    Comparison { entries }
}

#[must_use]
pub fn render_comparison_text(comparison: &Comparison) -> String {
    let mut text = String::new();
    for entry in &comparison.entries {
        text.push_str(&format!(
            "comparison kind={} subject={} baseline={} current={} result={}\n",
            entry.kind.as_str(),
            entry.subject,
            entry.baseline,
            entry.current,
            if entry.regression {
                "regression"
            } else {
                "changed"
            }
        ));
    }
    text.push_str(&format!(
        "comparison summary changed={} regression={}\n",
        comparison.changed(),
        comparison.regressions()
    ));
    text
}

/// Why a baseline could not be used. Messages carry a path or a version, never
/// a configuration value.
#[derive(Debug, thiserror::Error)]
pub enum BaselineError {
    #[error("cannot read the baseline report {path}: {reason}")]
    Read { path: String, reason: String },
    #[error("baseline report {path} is not valid JSON: {reason}")]
    Json { path: String, reason: String },
    #[error(
        "baseline report {path} has report_version {found}; this build writes report_version {expected}"
    )]
    Version {
        path: String,
        found: u32,
        expected: u32,
    },
}

/// Read a baseline previously written by `check-config --json`.
pub fn load_baseline(path: &Path) -> Result<CheckReport, BaselineError> {
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|error| BaselineError::Read {
        path: shown.clone(),
        reason: error.to_string(),
    })?;
    let report: CheckReport = serde_json::from_str(&text).map_err(|error| BaselineError::Json {
        path: shown.clone(),
        reason: error.to_string(),
    })?;
    if report.report_version != REPORT_VERSION {
        return Err(BaselineError::Version {
            path: shown,
            found: report.report_version,
            expected: REPORT_VERSION,
        });
    }
    Ok(report)
}
