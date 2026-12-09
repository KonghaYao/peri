//! OTLP/HTTP 配置面：环境变量解析、三信号配置、采样器与资源。
//!
//! 只解析进程环境，不构建导出器；构建在 [`super::export`]，生命周期在
//! [`super::TelemetryGuard`]。

use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry_sdk::resource::Resource;

/// Default `service.name` when neither `OTEL_SERVICE_NAME` nor a resource
/// attribute names one.
pub const DEFAULT_SERVICE_NAME: &str = "peri-swarm";

pub const ENV_SDK_DISABLED: &str = "OTEL_SDK_DISABLED";
pub const ENV_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
pub const ENV_HEADERS: &str = "OTEL_EXPORTER_OTLP_HEADERS";
pub const ENV_TRACES_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
pub const ENV_TRACES_HEADERS: &str = "OTEL_EXPORTER_OTLP_TRACES_HEADERS";
pub const ENV_METRICS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT";
pub const ENV_METRICS_HEADERS: &str = "OTEL_EXPORTER_OTLP_METRICS_HEADERS";
pub const ENV_LOGS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";
pub const ENV_LOGS_HEADERS: &str = "OTEL_EXPORTER_OTLP_LOGS_HEADERS";
pub const ENV_SERVICE_NAME: &str = "OTEL_SERVICE_NAME";
pub const ENV_RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
pub const ENV_TRACES_SAMPLER: &str = "OTEL_TRACES_SAMPLER";
pub const ENV_TRACES_SAMPLER_ARG: &str = "OTEL_TRACES_SAMPLER_ARG";
pub const ENV_BSP_SCHEDULE_DELAY: &str = "OTEL_BSP_SCHEDULE_DELAY";
pub const ENV_BLRP_SCHEDULE_DELAY: &str = "OTEL_BLRP_SCHEDULE_DELAY";
pub const ENV_METRIC_EXPORT_INTERVAL: &str = "OTEL_METRIC_EXPORT_INTERVAL";
/// Not an OTel variable: the machine host name is used only for the local
/// `service.instance.id`. `PERI_SWARM_MACHINE_ID` is deliberately never read:
/// both gateway replicas share it, so it cannot identify one process.
pub const ENV_HOSTNAME: &str = "HOSTNAME";

const DEFAULT_BATCH_DELAY: Duration = Duration::from_secs(5);
const DEFAULT_METRIC_INTERVAL: Duration = Duration::from_secs(60);

/// One signal's OTLP/HTTP destination.
#[derive(Clone, Default)]
pub struct SignalConfig {
    /// Full OTLP/HTTP URL including the signal path for a generic endpoint, or
    /// exactly the signal-specific endpoint when one was configured.
    pub endpoint: Option<String>,
    pub headers: Vec<(String, String)>,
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
                    "traces",
                    &headers,
                    lookup(ENV_TRACES_HEADERS).as_deref(),
                ),
                signal_config(
                    endpoint.as_deref(),
                    lookup(ENV_METRICS_ENDPOINT).as_deref(),
                    "metrics",
                    &headers,
                    lookup(ENV_METRICS_HEADERS).as_deref(),
                ),
                signal_config(
                    endpoint.as_deref(),
                    lookup(ENV_LOGS_ENDPOINT).as_deref(),
                    "logs",
                    &headers,
                    lookup(ENV_LOGS_HEADERS).as_deref(),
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

fn parse_millis(value: Option<&str>, fallback: Duration) -> Duration {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map(Duration::from_millis)
        .unwrap_or(fallback)
}

fn parse_sampler(name: Option<&str>, argument: Option<&str>) -> SamplerConfig {
    let ratio = argument
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| (0.0..=1.0).contains(value))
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
    signal_path: &str,
    generic_headers: &[(String, String)],
    specific_headers: Option<&str>,
) -> SignalConfig {
    let endpoint = non_empty(specific_endpoint.map(str::to_owned)).or_else(|| {
        generic_endpoint
            .map(|endpoint| format!("{}/v1/{signal_path}", endpoint.trim_end_matches('/')))
    });
    let mut headers = generic_headers.to_vec();
    merge_headers(&mut headers, parse_key_value_list(specific_headers));
    SignalConfig { endpoint, headers }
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
