//! OTLP/HTTP 配置面：环境变量解析、三信号配置、采样器与资源。
//!
//! 只解析进程环境，不构建导出器；构建在 [`super::export`]，生命周期在
//! [`super::TelemetryGuard`]。

use std::fmt;
use std::time::Duration;

use axum::http::HeaderName;
use opentelemetry::KeyValue;
use opentelemetry_sdk::resource::Resource;

/// Default `service.name` when neither `OTEL_SERVICE_NAME` nor a resource
/// attribute names one.
pub const DEFAULT_SERVICE_NAME: &str = "peri-swarm";

// Endpoint/disable names are the single authority in `telemetry_env`: the
// no-telemetry build reads them without compiling this module.
pub use crate::telemetry_env::{
    ENV_ENDPOINT, ENV_LOGS_ENDPOINT, ENV_METRICS_ENDPOINT, ENV_SDK_DISABLED, ENV_TRACES_ENDPOINT,
};

pub const ENV_HEADERS: &str = "OTEL_EXPORTER_OTLP_HEADERS";
pub const ENV_TRACES_HEADERS: &str = "OTEL_EXPORTER_OTLP_TRACES_HEADERS";
pub const ENV_METRICS_HEADERS: &str = "OTEL_EXPORTER_OTLP_METRICS_HEADERS";
pub const ENV_LOGS_HEADERS: &str = "OTEL_EXPORTER_OTLP_LOGS_HEADERS";
pub const ENV_SERVICE_NAME: &str = "OTEL_SERVICE_NAME";
pub const ENV_RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
pub const ENV_TRACES_SAMPLER: &str = "OTEL_TRACES_SAMPLER";
pub const ENV_TRACES_SAMPLER_ARG: &str = "OTEL_TRACES_SAMPLER_ARG";
pub const ENV_BSP_SCHEDULE_DELAY: &str = "OTEL_BSP_SCHEDULE_DELAY";
pub const ENV_BLRP_SCHEDULE_DELAY: &str = "OTEL_BLRP_SCHEDULE_DELAY";
pub const ENV_METRIC_EXPORT_INTERVAL: &str = "OTEL_METRIC_EXPORT_INTERVAL";
pub const ENV_BSP_MAX_QUEUE_SIZE: &str = "OTEL_BSP_MAX_QUEUE_SIZE";
pub const ENV_BLRP_MAX_QUEUE_SIZE: &str = "OTEL_BLRP_MAX_QUEUE_SIZE";
pub const ENV_BSP_MAX_EXPORT_BATCH_SIZE: &str = "OTEL_BSP_MAX_EXPORT_BATCH_SIZE";
pub const ENV_BLRP_MAX_EXPORT_BATCH_SIZE: &str = "OTEL_BLRP_MAX_EXPORT_BATCH_SIZE";
pub const ENV_BSP_MAX_CONCURRENT_EXPORTS: &str = "OTEL_BSP_MAX_CONCURRENT_EXPORTS";
/// Not an OTel variable: the machine host name is used only for the local
/// `service.instance.id`. `PERI_SWARM_MACHINE_ID` is deliberately never read:
/// both gateway replicas share it, so it cannot identify one process.
pub const ENV_HOSTNAME: &str = "HOSTNAME";

const DEFAULT_BATCH_DELAY: Duration = Duration::from_secs(5);
const DEFAULT_METRIC_INTERVAL: Duration = Duration::from_secs(60);

// Local guards, not OTel-spec limits: an explicit value outside these bounds is
// more likely a typo (or a zero that would spin the batch processor) than a
// deliberate deployment choice. Values are kept below `usize::MAX` so the SDK
// can still allocate its queue.
const MAX_BATCH_DELAY: Duration = Duration::from_secs(600);
const MAX_METRIC_INTERVAL: Duration = Duration::from_secs(3600);
const MAX_QUEUE_SIZE: usize = 1_048_576;
const MAX_EXPORT_BATCH_SIZE: usize = 1_048_576;
const MAX_CONCURRENT_EXPORTS: usize = 64;

const REASON_ENDPOINT: &str = "must be an http(s) URL with a host and without a query or fragment";
const REASON_INTERVAL: &str = "must be a positive duration within the supported range";
const REASON_LIMIT: &str = "must be within the supported range";
const REASON_SAMPLER_RATIO: &str = "must be a number between 0.0 and 1.0";
const REASON_HEADER_NAME: &str = "must be a valid HTTP header name";

/// A configuration problem that can be reported without rendering the value.
///
/// The endpoint may carry userinfo and header values are credentials, so the
/// error carries only the variable and a fixed reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TelemetryConfigError {
    pub variable: &'static str,
    pub reason: &'static str,
}

impl TelemetryConfigError {
    const fn new(variable: &'static str, reason: &'static str) -> Self {
        Self { variable, reason }
    }
}

impl fmt::Display for TelemetryConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid value for {}: {}",
            self.variable, self.reason
        )
    }
}

impl std::error::Error for TelemetryConfigError {}

/// One signal's OTLP/HTTP destination.
#[derive(Clone, Default)]
pub struct SignalConfig {
    /// Full OTLP/HTTP URL including the signal path for a generic endpoint, or
    /// exactly the signal-specific endpoint when one was configured.
    pub endpoint: Option<String>,
    pub headers: Vec<(String, String)>,
    /// Variable that supplied `endpoint`, set by the environment parser so a
    /// validation error can name it without rendering the URL.
    pub endpoint_variable: Option<&'static str>,
    /// Variable whose header list contains an invalid name, when known.
    pub headers_variable: Option<&'static str>,
}

impl std::fmt::Debug for SignalConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Endpoints may carry userinfo and header values are credentials.
        formatter
            .debug_struct("SignalConfig")
            .field("configured", &self.endpoint.is_some())
            .field("header_count", &self.headers.len())
            .finish()
    }
}

/// Trace sampler selected by `OTEL_TRACES_SAMPLER`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SamplerConfig {
    #[default]
    ParentBasedAlwaysOn,
    ParentBasedAlwaysOff,
    AlwaysOn,
    AlwaysOff,
    TraceIdRatio(f64),
    ParentBasedTraceIdRatio(f64),
}

/// Parsed telemetry configuration. Values are resolved once at process start;
/// the exporter builders are then given explicit endpoints so tests can inject
/// a local collector without mutating the process environment.
#[derive(Clone)]
pub struct TelemetryConfig {
    pub disabled: bool,
    /// `OTEL_SERVICE_NAME`; resource attributes are the fallback.
    pub service_name: Option<String>,
    pub resource_attributes: Vec<(String, String)>,
    pub traces: SignalConfig,
    pub metrics: SignalConfig,
    pub logs: SignalConfig,
    pub sampler: SamplerConfig,
    pub trace_batch_delay: Duration,
    pub log_batch_delay: Duration,
    pub metric_export_interval: Duration,
    /// `OTEL_BSP_MAX_QUEUE_SIZE`; `None` keeps the SDK default (2048).
    pub trace_max_queue_size: Option<usize>,
    /// `OTEL_BLRP_MAX_QUEUE_SIZE`; `None` keeps the SDK default (2048).
    pub log_max_queue_size: Option<usize>,
    /// `OTEL_BSP_MAX_EXPORT_BATCH_SIZE`; `None` keeps the SDK default (512).
    pub max_export_batch_size: Option<usize>,
    /// `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE`; `None` keeps the SDK default (512).
    pub log_max_export_batch_size: Option<usize>,
    /// `OTEL_BSP_MAX_CONCURRENT_EXPORTS`; `None` keeps the SDK default (1).
    /// The 0.28 log batch processor has no equivalent knob.
    pub max_concurrent_exports: Option<usize>,
    /// Host component of `service.instance.id`; `None` renders `unknown`.
    pub hostname: Option<String>,
    /// Process component of `service.instance.id`.
    pub pid: u32,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            disabled: false,
            service_name: None,
            resource_attributes: Vec::new(),
            traces: SignalConfig::default(),
            metrics: SignalConfig::default(),
            logs: SignalConfig::default(),
            sampler: SamplerConfig::default(),
            trace_batch_delay: DEFAULT_BATCH_DELAY,
            log_batch_delay: DEFAULT_BATCH_DELAY,
            metric_export_interval: DEFAULT_METRIC_INTERVAL,
            trace_max_queue_size: None,
            log_max_queue_size: None,
            max_export_batch_size: None,
            log_max_export_batch_size: None,
            max_concurrent_exports: None,
            hostname: std::env::var(ENV_HOSTNAME)
                .ok()
                .filter(|value| !value.trim().is_empty()),
            pid: std::process::id(),
        }
    }
}

impl std::fmt::Debug for TelemetryConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TelemetryConfig")
            .field("disabled", &self.disabled)
            .field("service_name_configured", &self.service_name.is_some())
            .field("resource_attribute_count", &self.resource_attributes.len())
            .field("traces", &self.traces)
            .field("metrics", &self.metrics)
            .field("logs", &self.logs)
            .field("sampler", &self.sampler)
            .field("trace_batch_delay", &self.trace_batch_delay)
            .field("log_batch_delay", &self.log_batch_delay)
            .field("metric_export_interval", &self.metric_export_interval)
            .field("trace_max_queue_size", &self.trace_max_queue_size)
            .field("log_max_queue_size", &self.log_max_queue_size)
            .field("max_export_batch_size", &self.max_export_batch_size)
            .field("log_max_export_batch_size", &self.log_max_export_batch_size)
            .field("max_concurrent_exports", &self.max_concurrent_exports)
            .field("hostname_configured", &self.hostname.is_some())
            .finish()
    }
}

impl TelemetryConfig {
    /// Parse the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_env_map(|name| std::env::var(name).ok())
    }

    /// Parse from an arbitrary lookup so tests and CLI overrides share one
    /// path. An empty value is treated as unset.
    #[must_use]
    pub fn from_env_map<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let disabled =
            lookup(ENV_SDK_DISABLED).is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
        let service_name = non_empty(lookup(ENV_SERVICE_NAME));
        let resource_attributes = parse_key_value_list(lookup(ENV_RESOURCE_ATTRIBUTES).as_deref());
        let sampler = parse_sampler(
            lookup(ENV_TRACES_SAMPLER).as_deref(),
            lookup(ENV_TRACES_SAMPLER_ARG).as_deref(),
        );
        let trace_batch_delay = parse_millis(
            lookup(ENV_BSP_SCHEDULE_DELAY).as_deref(),
            DEFAULT_BATCH_DELAY,
        );
        let log_batch_delay = parse_millis(
            lookup(ENV_BLRP_SCHEDULE_DELAY).as_deref(),
            DEFAULT_BATCH_DELAY,
        );
        let metric_export_interval = parse_millis(
            lookup(ENV_METRIC_EXPORT_INTERVAL).as_deref(),
            DEFAULT_METRIC_INTERVAL,
        );
        let trace_max_queue_size = parse_limit(lookup(ENV_BSP_MAX_QUEUE_SIZE));
        let log_max_queue_size = parse_limit(lookup(ENV_BLRP_MAX_QUEUE_SIZE));
        let max_export_batch_size = parse_limit(lookup(ENV_BSP_MAX_EXPORT_BATCH_SIZE));
        let log_max_export_batch_size = parse_limit(lookup(ENV_BLRP_MAX_EXPORT_BATCH_SIZE));
        let max_concurrent_exports = parse_limit(lookup(ENV_BSP_MAX_CONCURRENT_EXPORTS));

        let (traces, metrics, logs) = if disabled {
            // Disabled means disabled: never build an exporter from the rest
            // of the environment.
            (
                SignalConfig::default(),
                SignalConfig::default(),
                SignalConfig::default(),
            )
        } else {
            let endpoint = non_empty(lookup(ENV_ENDPOINT));
            let headers = parse_key_value_list(lookup(ENV_HEADERS).as_deref());
            (
                signal_config(
                    endpoint.as_deref(),
                    lookup(ENV_TRACES_ENDPOINT).as_deref(),
                    ENV_TRACES_ENDPOINT,
                    "traces",
                    &headers,
                    lookup(ENV_TRACES_HEADERS).as_deref(),
                    ENV_TRACES_HEADERS,
                ),
                signal_config(
                    endpoint.as_deref(),
                    lookup(ENV_METRICS_ENDPOINT).as_deref(),
                    ENV_METRICS_ENDPOINT,
                    "metrics",
                    &headers,
                    lookup(ENV_METRICS_HEADERS).as_deref(),
                    ENV_METRICS_HEADERS,
                ),
                signal_config(
                    endpoint.as_deref(),
                    lookup(ENV_LOGS_ENDPOINT).as_deref(),
                    ENV_LOGS_ENDPOINT,
                    "logs",
                    &headers,
                    lookup(ENV_LOGS_HEADERS).as_deref(),
                    ENV_LOGS_HEADERS,
                ),
            )
        };
        Self {
            disabled,
            service_name,
            resource_attributes,
            traces,
            metrics,
            logs,
            sampler,
            trace_batch_delay,
            log_batch_delay,
            metric_export_interval,
            trace_max_queue_size,
            log_max_queue_size,
            max_export_batch_size,
            log_max_export_batch_size,
            max_concurrent_exports,
            hostname: lookup(ENV_HOSTNAME).filter(|value| !value.trim().is_empty()),
            pid: std::process::id(),
        }
    }

    /// True when at least one signal has an export endpoint.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !self.disabled
            && (self.traces.endpoint.is_some()
                || self.metrics.endpoint.is_some()
                || self.logs.endpoint.is_some())
    }

    /// Reject explicitly configured values that would misroute export or spin a
    /// batch processor.
    ///
    /// A process without an OTLP endpoint is a supported local mode, so an
    /// unconfigured or `OTEL_SDK_DISABLED=true` configuration always passes:
    /// unused settings cannot break startup. Errors never include the value.
    pub fn validate(&self) -> Result<(), TelemetryConfigError> {
        if !self.is_enabled() {
            return Ok(());
        }
        if self.traces.endpoint.is_some() {
            validate_signal_config(&self.traces)?;
            validate_delay(
                self.trace_batch_delay,
                ENV_BSP_SCHEDULE_DELAY,
                MAX_BATCH_DELAY,
            )?;
            validate_limit(
                self.trace_max_queue_size,
                ENV_BSP_MAX_QUEUE_SIZE,
                MAX_QUEUE_SIZE,
            )?;
            validate_limit(
                self.max_export_batch_size,
                ENV_BSP_MAX_EXPORT_BATCH_SIZE,
                MAX_EXPORT_BATCH_SIZE,
            )?;
            validate_limit(
                self.max_concurrent_exports,
                ENV_BSP_MAX_CONCURRENT_EXPORTS,
                MAX_CONCURRENT_EXPORTS,
            )?;
            validate_sampler(self.sampler)?;
        }
        if self.metrics.endpoint.is_some() {
            validate_signal_config(&self.metrics)?;
            validate_delay(
                self.metric_export_interval,
                ENV_METRIC_EXPORT_INTERVAL,
                MAX_METRIC_INTERVAL,
            )?;
        }
        if self.logs.endpoint.is_some() {
            validate_signal_config(&self.logs)?;
            validate_delay(
                self.log_batch_delay,
                ENV_BLRP_SCHEDULE_DELAY,
                MAX_BATCH_DELAY,
            )?;
            validate_limit(
                self.log_max_queue_size,
                ENV_BLRP_MAX_QUEUE_SIZE,
                MAX_QUEUE_SIZE,
            )?;
            validate_limit(
                self.log_max_export_batch_size,
                ENV_BLRP_MAX_EXPORT_BATCH_SIZE,
                MAX_EXPORT_BATCH_SIZE,
            )?;
        }
        Ok(())
    }

    /// Build the resource shared by all three providers.
    ///
    /// `service.instance.id` is always `HOSTNAME:pid` (host name `unknown`
    /// when unset). A machine-wide deployment id is never used: two replicas of
    /// the gateway share it and would be indistinguishable.
    #[must_use]
    pub fn resource(&self) -> Resource {
        let mut service_name = None;
        let mut service_version = None;
        let mut attributes = Vec::new();
        for (key, value) in &self.resource_attributes {
            match key.as_str() {
                "service.name" => service_name = Some(value.clone()),
                "service.version" => service_version = Some(value.clone()),
                // Always local; ignore a shared value from the environment.
                "service.instance.id" => {}
                _ => attributes.push(KeyValue::new(key.clone(), value.clone())),
            }
        }
        let service_name = self
            .service_name
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or(service_name)
            .unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_owned());
        let service_version =
            service_version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        let hostname = self
            .hostname
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("unknown");
        Resource::builder_empty()
            .with_attributes(attributes)
            .with_service_name(service_name)
            .with_attribute(KeyValue::new("service.version", service_version))
            .with_attribute(KeyValue::new(
                "service.instance.id",
                format!("{hostname}:{}", self.pid),
            ))
            .build()
    }
}

impl SamplerConfig {
    pub(super) fn to_sdk(self) -> opentelemetry_sdk::trace::Sampler {
        use opentelemetry_sdk::trace::Sampler;
        match self {
            Self::ParentBasedAlwaysOn => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
            Self::ParentBasedAlwaysOff => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
            Self::AlwaysOn => Sampler::AlwaysOn,
            Self::AlwaysOff => Sampler::AlwaysOff,
            Self::TraceIdRatio(ratio) => Sampler::TraceIdRatioBased(ratio),
            Self::ParentBasedTraceIdRatio(ratio) => {
                Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio)))
            }
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// Parse a millisecond variable. An unset or empty value keeps the SDK
/// default; an explicit value that is not a positive integer becomes zero so
/// [`TelemetryConfig::validate`] can name the variable instead of silently
/// replacing it.
fn parse_millis(value: Option<&str>, fallback: Duration) -> Duration {
    match value.map(str::trim) {
        None | Some("") => fallback,
        Some(value) => value
            .parse::<u64>()
            .map(Duration::from_millis)
            .unwrap_or(Duration::ZERO),
    }
}

/// Parse a queue/batch limit. An explicit non-numeric value becomes zero for
/// the same reason as [`parse_millis`].
fn parse_limit(value: Option<String>) -> Option<usize> {
    let value = non_empty(value)?;
    Some(value.trim().parse::<usize>().unwrap_or(0))
}

/// Only plain HTTP(S) URLs with a host. Userinfo is allowed (some collectors
/// use basic auth) but is never logged.
pub(super) fn validate_endpoint(raw: &str) -> Result<(), &'static str> {
    let url = url::Url::parse(raw).map_err(|_| REASON_ENDPOINT)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(REASON_ENDPOINT);
    }
    Ok(())
}

fn validate_signal_config(signal: &SignalConfig) -> Result<(), TelemetryConfigError> {
    if let Some(endpoint) = signal.endpoint.as_deref() {
        validate_endpoint(endpoint).map_err(|reason| {
            TelemetryConfigError::new(signal.endpoint_variable.unwrap_or(ENV_ENDPOINT), reason)
        })?;
    }
    if signal
        .headers
        .iter()
        .any(|(name, _)| !valid_header_name(name))
    {
        return Err(TelemetryConfigError::new(
            signal.headers_variable.unwrap_or(ENV_HEADERS),
            REASON_HEADER_NAME,
        ));
    }
    Ok(())
}

fn validate_delay(
    value: Duration,
    variable: &'static str,
    max: Duration,
) -> Result<(), TelemetryConfigError> {
    if value.is_zero() || value > max {
        return Err(TelemetryConfigError::new(variable, REASON_INTERVAL));
    }
    Ok(())
}

fn validate_limit(
    value: Option<usize>,
    variable: &'static str,
    max: usize,
) -> Result<(), TelemetryConfigError> {
    if value.is_some_and(|value| value == 0 || value > max) {
        return Err(TelemetryConfigError::new(variable, REASON_LIMIT));
    }
    Ok(())
}

fn validate_sampler(sampler: SamplerConfig) -> Result<(), TelemetryConfigError> {
    let ratio = match sampler {
        SamplerConfig::TraceIdRatio(ratio) | SamplerConfig::ParentBasedTraceIdRatio(ratio) => ratio,
        _ => return Ok(()),
    };
    if !(0.0..=1.0).contains(&ratio) {
        return Err(TelemetryConfigError::new(
            ENV_TRACES_SAMPLER_ARG,
            REASON_SAMPLER_RATIO,
        ));
    }
    Ok(())
}

fn valid_header_name(name: &str) -> bool {
    HeaderName::from_bytes(name.as_bytes()).is_ok()
}

fn parse_sampler(name: Option<&str>, argument: Option<&str>) -> SamplerConfig {
    // Keep an out-of-range ratio so `validate` can reject it; a missing ratio
    // means 1.0, matching the SDK default.
    let ratio = argument
        .and_then(|value| value.trim().parse::<f64>().ok())
        .unwrap_or(1.0);
    match name.map(str::trim) {
        Some("always_on") => SamplerConfig::AlwaysOn,
        Some("always_off") => SamplerConfig::AlwaysOff,
        Some("traceidratio") => SamplerConfig::TraceIdRatio(ratio),
        Some("parentbased_always_off") => SamplerConfig::ParentBasedAlwaysOff,
        Some("parentbased_traceidratio") => SamplerConfig::ParentBasedTraceIdRatio(ratio),
        // Unset or an unsupported sampler keeps the SDK default.
        _ => SamplerConfig::ParentBasedAlwaysOn,
    }
}

fn signal_config(
    generic_endpoint: Option<&str>,
    specific_endpoint: Option<&str>,
    specific_endpoint_variable: &'static str,
    signal_path: &str,
    generic_headers: &[(String, String)],
    specific_headers: Option<&str>,
    specific_headers_variable: &'static str,
) -> SignalConfig {
    let specific = non_empty(specific_endpoint.map(str::to_owned));
    let (endpoint, endpoint_variable) = match specific {
        Some(endpoint) => (Some(endpoint), Some(specific_endpoint_variable)),
        None => (
            generic_endpoint
                .map(|endpoint| format!("{}/v1/{signal_path}", endpoint.trim_end_matches('/'))),
            generic_endpoint.map(|_| ENV_ENDPOINT),
        ),
    };
    let mut headers = generic_headers.to_vec();
    let extra = parse_key_value_list(specific_headers);
    // Attribute an invalid name to the list that introduced it, so the startup
    // error names the variable instead of rendering the header value.
    let generic_invalid = headers.iter().any(|(name, _)| !valid_header_name(name));
    let extra_invalid = extra.iter().any(|(name, _)| !valid_header_name(name));
    let headers_variable = if generic_invalid {
        Some(ENV_HEADERS)
    } else if extra_invalid {
        Some(specific_headers_variable)
    } else if extra.is_empty() {
        Some(ENV_HEADERS)
    } else {
        Some(specific_headers_variable)
    };
    merge_headers(&mut headers, extra);
    SignalConfig {
        endpoint,
        headers,
        endpoint_variable,
        headers_variable,
    }
}

fn merge_headers(headers: &mut Vec<(String, String)>, extra: Vec<(String, String)>) {
    for (key, value) in extra {
        if let Some(existing) = headers
            .iter_mut()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(&key))
        {
            existing.1 = value;
        } else {
            headers.push((key, value));
        }
    }
}

/// Parse an OTel `key=value,key=value` list. Values are percent-decoded, as the
/// specification requires; an entry without `=` or with an empty key/value is
/// ignored.
pub(super) fn parse_key_value_list(value: Option<&str>) -> Vec<(String, String)> {
    let Some(value) = value else {
        return Vec::new();
    };
    value
        .split(',')
        .filter_map(|entry| {
            let (key, value) = entry.split_once('=')?;
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() || value.is_empty() {
                return None;
            }
            Some((key.to_owned(), percent_decode(value)))
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| value.to_owned())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
