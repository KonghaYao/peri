//! OpenTelemetry traces, metrics and logs for the gateway (OTLP/HTTP).
//!
//! The gateway follows the standard OTel environment surface
//! (`OTEL_EXPORTER_OTLP_*`, `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`,
//! `OTEL_TRACES_SAMPLER`). Export is **off by default**: with no endpoint (or
//! `OTEL_SDK_DISABLED=true`) [`init`] returns a no-op guard that builds no
//! provider, opens no connection and starts no background task.
//!
//! Providers are local to this process and handed to the `tracing` layer
//! explicitly; the OTel global tracer/meter providers are never installed, so
//! a second telemetry stack cannot observe the gateway by accident. The guard
//! owns the three providers and flushes them on drop with a bounded wait;
//! `main` keeps it alive until the selected entry has drained the gateway and
//! closed both stores, for Mini and Cluster alike.
//!
//! Access logs are emitted directly through the local OTel logger (see
//! [`HttpTelemetry::log_access`]); the `tracing` layer only carries spans from
//! the `peri_swarm::telemetry` target, so unrelated `tracing` events never
//! become OTel log records.
//!
//! The 0.28 logs SDK is used as-is. It is marked experimental in the upstream
//! specification, but its batch log processor is complete enough here and
//! keeps the OTLP protobuf wire format shared with traces and metrics; the
//! alternative JSON sender was therefore not needed.
//!
//! Environment parsing lives in the `config` submodule and exporter
//! construction in `export`; this module owns the guard and the recording
//! handles.

mod config;
mod export;
mod health;
mod runtime;

pub use config::{
    SamplerConfig, SignalConfig, TelemetryConfig, TelemetryConfigError, DEFAULT_SERVICE_NAME,
    ENV_BLRP_MAX_EXPORT_BATCH_SIZE, ENV_BLRP_MAX_QUEUE_SIZE, ENV_BLRP_SCHEDULE_DELAY,
    ENV_BSP_MAX_CONCURRENT_EXPORTS, ENV_BSP_MAX_EXPORT_BATCH_SIZE, ENV_BSP_MAX_QUEUE_SIZE,
    ENV_BSP_SCHEDULE_DELAY, ENV_ENDPOINT, ENV_HEADERS, ENV_HOSTNAME, ENV_LOGS_ENDPOINT,
    ENV_LOGS_HEADERS, ENV_METRICS_ENDPOINT, ENV_METRICS_HEADERS, ENV_METRIC_EXPORT_INTERVAL,
    ENV_RESOURCE_ATTRIBUTES, ENV_SDK_DISABLED, ENV_SERVICE_NAME, ENV_TRACES_ENDPOINT,
    ENV_TRACES_HEADERS, ENV_TRACES_SAMPLER, ENV_TRACES_SAMPLER_ARG,
};
pub use health::{
    CountingLogExporter, CountingMetricExporter, CountingSpanExporter, ExportHealth,
    ExportSnapshot, Signal, SignalHealth,
};
pub use runtime::RuntimeMetrics;

use std::sync::Arc;
use std::time::Duration;

use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry::metrics::{Counter, Histogram, Meter, MeterProvider};
use opentelemetry::trace::{Span as _, SpanContext, SpanKind, Tracer as _, TracerProvider as _};
use opentelemetry::{Context, KeyValue};
use opentelemetry_sdk::logs::{SdkLogger, SdkLoggerProvider};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};

use export::{build_logger_provider, build_meter_provider, build_tracer_provider};

/// Default `RUST_LOG` filter, unchanged from the pre-telemetry entry point.
pub const DEFAULT_LOG_FILTER: &str = "peri_swarm=info,warn";
/// Targets that may become OTel spans through the `tracing` layer.
pub const TELEMETRY_TARGET_PREFIX: &str = "peri_swarm::telemetry";
/// Target used by the optional turn span.
pub const TURN_SPAN_TARGET: &str = "peri_swarm::telemetry::turn";
/// Access-log event name and record target.
pub const ACCESS_LOG_EVENT: &str = "peri_swarm.http.access";
pub const ACCESS_LOG_TARGET: &str = "peri_swarm.access";
/// Metric names exported for HTTP server traffic.
pub const HTTP_REQUESTS_METRIC: &str = "peri_swarm.http.server.requests";
pub const HTTP_DURATION_METRIC: &str = "peri_swarm.http.server.duration";

/// Explicit bucket boundaries in seconds for [`HTTP_DURATION_METRIC`].
///
/// The SDK default boundaries are the OpenTelemetry millisecond defaults
/// (`0, 5, 10, 25, ...`). Recording seconds into them puts every sub-5-second
/// request into one bucket, so a p95 computed from the histogram is meaningless.
/// These Prometheus-style second boundaries keep sub-second resolution.
pub const HTTP_DURATION_BOUNDARIES_SECONDS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const INSTRUMENTATION_SCOPE: &str = "peri-swarm";

/// Which launch mode the process telemetry belongs to.
///
/// `full` 构建的 `--mini` 与 `telemetry`-only 构建都走同一套初始化；mode 只用于
/// 日志归属，不改变 exporter、resource 或采样。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelemetryMode {
    Mini,
    Cluster,
}

impl TelemetryMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Cluster => "cluster",
        }
    }
}

/// Process-level telemetry handed from `main` to both launch entries.
///
/// The HTTP handle is shared with the launch path; the runtime gauges are built
/// once here and handed to the maintenance task, so no second meter exists.
#[derive(Clone, Default)]
pub struct ProcessTelemetry {
    /// HTTP middleware handle; `None` keeps the telemetry-free router.
    pub http: Option<HttpTelemetry>,
    /// `peri_swarm.runtime.*` gauges; `None` when no metrics exporter exists.
    pub metrics: Option<RuntimeMetrics>,
}

/// Owns the three local providers and flushes them on drop.
pub struct TelemetryGuard {
    inner: Option<TelemetryInner>,
    health: ExportHealth,
    runtime_metrics: Option<RuntimeMetrics>,
    warnings: Vec<String>,
}

struct TelemetryInner {
    tracer: Option<SdkTracer>,
    tracer_provider: Option<Arc<SdkTracerProvider>>,
    meter_provider: Option<Arc<SdkMeterProvider>>,
    logger_provider: Option<Arc<SdkLoggerProvider>>,
    http: Option<HttpTelemetry>,
}

impl TelemetryGuard {
    /// Build providers from an explicit configuration. Must run inside a Tokio
    /// runtime: the async-runtime processors spawn their workers there.
    #[must_use]
    pub fn start(config: TelemetryConfig) -> Self {
        if !config.is_enabled() {
            return Self {
                inner: None,
                health: ExportHealth::new(),
                runtime_metrics: None,
                warnings: Vec::new(),
            };
        }

        let resource = config.resource();
        let health = ExportHealth::new();
        let mut warnings = Vec::new();

        let mut tracer = None;
        let mut tracer_provider = None;
        if let Some(endpoint) = config.traces.endpoint.as_deref() {
            match build_tracer_provider(&config, endpoint, &resource, &health) {
                Ok(provider) => {
                    tracer = Some(provider.tracer(INSTRUMENTATION_SCOPE));
                    tracer_provider = Some(Arc::new(provider));
                }
                Err(()) => warnings.push(
                    "traces export disabled: the OTLP trace exporter could not be initialized"
                        .to_owned(),
                ),
            }
        }

        let mut meter = None;
        let mut meter_provider = None;
        let mut runtime_metrics = None;
        if let Some(endpoint) = config.metrics.endpoint.as_deref() {
            match build_meter_provider(&config, endpoint, &resource, &health) {
                Ok(provider) => {
                    let process_meter = provider.meter(INSTRUMENTATION_SCOPE);
                    // Built once for the process; the maintenance task records
                    // into these handles instead of creating a second meter.
                    runtime_metrics = Some(RuntimeMetrics::new(&process_meter));
                    meter = Some(process_meter);
                    meter_provider = Some(Arc::new(provider));
                }
                Err(()) => warnings.push(
                    "metrics export disabled: the OTLP metric exporter could not be initialized"
                        .to_owned(),
                ),
            }
        }

        let mut logger = None;
        let mut logger_provider = None;
        if let Some(endpoint) = config.logs.endpoint.as_deref() {
            match build_logger_provider(&config, endpoint, &resource, &health) {
                Ok(provider) => {
                    logger = Some(provider.logger(INSTRUMENTATION_SCOPE));
                    logger_provider = Some(Arc::new(provider));
                }
                Err(()) => warnings.push(
                    "logs export disabled: the OTLP log exporter could not be initialized"
                        .to_owned(),
                ),
            }
        }

        let http = HttpTelemetry::new(tracer.clone(), meter, logger);
        let inner =
            if tracer_provider.is_some() || meter_provider.is_some() || logger_provider.is_some() {
                Some(TelemetryInner {
                    tracer,
                    tracer_provider,
                    meter_provider,
                    logger_provider,
                    http,
                })
            } else {
                None
            };
        Self {
            inner,
            health,
            runtime_metrics,
            warnings,
        }
    }

    /// Process-local export counters. The handle stays valid after the guard is
    /// dropped; it only reads what the wrappers already recorded.
    #[must_use]
    pub fn export_health(&self) -> ExportHealth {
        self.health.clone()
    }

    /// Runtime gauges, present only when the metrics exporter was built.
    #[must_use]
    pub fn runtime_metrics(&self) -> Option<RuntimeMetrics> {
        self.runtime_metrics.clone()
    }

    /// Span tracer for the `tracing` layer, when trace export is enabled.
    #[must_use]
    pub fn tracer(&self) -> Option<SdkTracer> {
        self.inner.as_ref()?.tracer.clone()
    }

    /// Handle used by the HTTP middleware.
    #[must_use]
    pub fn http_telemetry(&self) -> Option<HttpTelemetry> {
        self.inner.as_ref()?.http.clone()
    }

    /// The handle set both launch entries receive from `main`.
    #[must_use]
    pub fn process_telemetry(&self) -> ProcessTelemetry {
        ProcessTelemetry {
            http: self.http_telemetry(),
            metrics: self.runtime_metrics(),
        }
    }

    /// Flush all providers, waiting at most [`SHUTDOWN_TIMEOUT`]. Best effort:
    /// exporter errors are not logged (their text may contain the collector URL
    /// or response body), and a stuck collector keeps flushing in the
    /// background instead of blocking the caller.
    pub fn force_flush(&self) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let tracer_provider = inner.tracer_provider.clone();
        let meter_provider = inner.meter_provider.clone();
        let logger_provider = inner.logger_provider.clone();
        run_bounded("otel-flush", move || {
            if let Some(provider) = tracer_provider.as_ref() {
                let _ = provider.force_flush();
            }
            if let Some(provider) = meter_provider.as_ref() {
                let _ = provider.force_flush();
            }
            if let Some(provider) = logger_provider.as_ref() {
                let _ = provider.force_flush();
            }
        });
    }

    /// Non-secret build warnings (for example an invalid endpoint).
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Print non-secret build warnings through `tracing` (after the subscriber
    /// exists, so a bad endpoint is still diagnosable).
    pub fn emit_warnings(&self) {
        for warning in &self.warnings {
            tracing::warn!(target: TELEMETRY_TARGET_PREFIX, "{warning}");
        }
    }
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        // Provider shutdown blocks on the exporter; run it off the async thread
        // and bound the wait so a dead collector cannot hold the process open.
        run_bounded("otel-shutdown", move || inner.shutdown());
    }
}

/// Run a blocking provider operation on its own thread and wait at most
/// [`SHUTDOWN_TIMEOUT`]. The operation owns cloned provider handles, so a timed
/// out flush cannot keep the guard alive.
fn run_bounded(name: &str, task: impl FnOnce() + Send + 'static) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            task();
            let _ = sender.send(());
        });
    if spawned.is_ok() {
        let _ = receiver.recv_timeout(SHUTDOWN_TIMEOUT);
    }
}

impl TelemetryInner {
    fn shutdown(self) {
        // Order is not significant; each provider flushes its pending batch.
        if let Some(provider) = self.tracer_provider {
            let _ = provider.shutdown();
        }
        if let Some(provider) = self.meter_provider {
            let _ = provider.shutdown();
        }
        if let Some(provider) = self.logger_provider {
            let _ = provider.shutdown();
        }
    }
}

/// Validate the process environment before [`init`] builds any provider.
///
/// `main` calls this once; a process without OTLP endpoints stays a valid no-op.
pub fn validate_from_env() -> Result<(), TelemetryConfigError> {
    TelemetryConfig::from_env().validate()
}

/// Install the process subscriber. With telemetry enabled the `tracing` OTel
/// layer only sees spans under [`TELEMETRY_TARGET_PREFIX`]; the fmt layer keeps
/// the existing `EnvFilter` behaviour. With telemetry disabled the exact
/// pre-stage-3 `fmt` subscriber is installed.
///
/// `main` calls this once for both entries, so a full build running `--mini`
/// and a telemetry-only build share this initialization. Configuration errors
/// are rejected by [`validate_from_env`] first; this function only builds
/// providers (and keeps the existing per-signal warning fallback for build
/// failures).
pub fn init(mode: TelemetryMode) -> TelemetryGuard {
    let guard = TelemetryGuard::start(TelemetryConfig::from_env());
    init_subscriber(guard.tracer());
    guard.emit_warnings();
    tracing::debug!(
        target: TELEMETRY_TARGET_PREFIX,
        mode = mode.as_str(),
        "process telemetry initialized"
    );
    guard
}

fn init_subscriber(tracer: Option<SdkTracer>) {
    use tracing_subscriber::filter::filter_fn;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::Layer;

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER));
    match tracer {
        Some(tracer) => {
            let fmt_layer = tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_filter(filter);
            let telemetry_layer = tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_filter(filter_fn(|metadata| {
                    metadata.target().starts_with(TELEMETRY_TARGET_PREFIX)
                }));
            let _ = tracing_subscriber::registry()
                .with(fmt_layer)
                .with(telemetry_layer)
                .try_init();
        }
        None => {
            let _ = console_subscriber(filter).try_init();
        }
    }
}

fn console_subscriber(
    filter: tracing_subscriber::EnvFilter,
) -> impl tracing::Subscriber + Send + Sync {
    use tracing_subscriber::layer::SubscriberExt;

    // With a single output the filter belongs to the entire subscriber.
    // Otherwise a rejected log::log_enabled! probe (e.g. a PostgreSQL NOTICE)
    // can leave a per-layer disabled bit for the next event on this thread.
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(filter)
}

/// Recording handle for the HTTP middleware. Construction is cheap; a no-op
/// build yields `None` and the router never installs the middleware.
#[derive(Clone)]
pub struct HttpTelemetry {
    inner: Arc<HttpTelemetryInner>,
}

struct HttpTelemetryInner {
    tracer: Option<SdkTracer>,
    requests: Option<Counter<u64>>,
    duration: Option<Histogram<f64>>,
    logger: Option<SdkLogger>,
}

impl HttpTelemetry {
    fn new(
        tracer: Option<SdkTracer>,
        meter: Option<Meter>,
        logger: Option<SdkLogger>,
    ) -> Option<Self> {
        let (requests, duration) = match meter {
            Some(meter) => (
                Some(
                    meter
                        .u64_counter(HTTP_REQUESTS_METRIC)
                        .with_unit("{request}")
                        .with_description("HTTP server requests handled by the gateway")
                        .build(),
                ),
                Some(
                    meter
                        .f64_histogram(HTTP_DURATION_METRIC)
                        .with_unit("s")
                        .with_description("HTTP server request duration in seconds")
                        .with_boundaries(HTTP_DURATION_BOUNDARIES_SECONDS.to_vec())
                        .build(),
                ),
            ),
            None => (None, None),
        };
        if tracer.is_none() && requests.is_none() && logger.is_none() {
            return None;
        }
        Some(Self {
            inner: Arc::new(HttpTelemetryInner {
                tracer,
                requests,
                duration,
                logger,
            }),
        })
    }

    pub(crate) fn start_span(
        &self,
        method: &str,
        route: &str,
        session_id: Option<&str>,
    ) -> Option<HttpSpan> {
        let tracer = self.inner.tracer.as_ref()?;
        let mut attributes = vec![
            KeyValue::new("http.request.method", method.to_owned()),
            KeyValue::new("http.route", route.to_owned()),
        ];
        if let Some(session_id) = session_id {
            attributes.push(KeyValue::new("session.id", session_id.to_owned()));
        }
        let builder = tracer
            .span_builder(format!("{method} {route}"))
            .with_kind(SpanKind::Server)
            .with_attributes(attributes);
        let span = tracer.build_with_context(builder, &Context::new());
        if !span.span_context().is_valid() {
            return None;
        }
        Some(HttpSpan {
            context: span.span_context().clone(),
            span,
        })
    }

    pub(crate) fn record_request(
        &self,
        method: &str,
        route: &str,
        status: u16,
        elapsed: Duration,
        record_duration: bool,
    ) {
        let attributes = [
            KeyValue::new("method", method.to_owned()),
            KeyValue::new("route", route.to_owned()),
            KeyValue::new("status", i64::from(status)),
        ];
        if let Some(counter) = self.inner.requests.as_ref() {
            counter.add(1, &attributes);
        }
        if record_duration {
            if let Some(histogram) = self.inner.duration.as_ref() {
                histogram.record(elapsed.as_secs_f64(), &attributes);
            }
        }
    }

    pub(crate) fn log_access(&self, entry: &AccessLog<'_>, trace: Option<&SpanContext>) {
        let Some(logger) = self.inner.logger.as_ref() else {
            return;
        };
        let mut record = logger.create_log_record();
        record.set_event_name(ACCESS_LOG_EVENT);
        record.set_target(ACCESS_LOG_TARGET);
        record.set_severity_number(Severity::Info);
        record.set_severity_text("INFO");
        record.set_body(AnyValue::String("http request completed".into()));
        record.add_attribute("method", entry.method.to_owned());
        record.add_attribute("route", entry.route.to_owned());
        record.add_attribute("status", i64::from(entry.status));
        record.add_attribute(
            "duration_ms",
            i64::try_from(entry.duration_ms).unwrap_or(i64::MAX),
        );
        if let Some(session_id) = entry.session_id {
            record.add_attribute("session_id", session_id.to_owned());
        }
        record.add_attribute("request_id", entry.request_id.to_owned());
        if let Some(trace) = trace {
            record.set_trace_context(trace.trace_id(), trace.span_id(), Some(trace.trace_flags()));
        }
        logger.emit(record);
    }
}

/// Span plus its context; the middleware ends it once response headers exist.
pub(crate) struct HttpSpan {
    span: opentelemetry_sdk::trace::Span,
    context: SpanContext,
}

impl HttpSpan {
    pub(crate) fn context(&self) -> &SpanContext {
        &self.context
    }

    pub(crate) fn end(mut self, status: u16) {
        self.span.set_attribute(KeyValue::new(
            "http.response.status_code",
            i64::from(status),
        ));
        self.span.end();
    }
}

/// One access-log line. Only these fields are recorded: no headers, query
/// strings, bodies, authorization, cookies or idempotency keys.
pub(crate) struct AccessLog<'a> {
    pub method: &'a str,
    pub route: &'a str,
    pub status: u16,
    pub duration_ms: u64,
    pub session_id: Option<&'a str>,
    pub request_id: &'a str,
}

#[cfg(test)]
#[path = "telemetry_test.rs"]
mod tests;
