//! OTLP/HTTP 导出器构建：traces / metrics / logs 三个 provider 与共用的 HTTP 客户端。

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue};
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::logs::log_processor_with_async_runtime::BatchLogProcessor;
use opentelemetry_sdk::logs::{BatchConfigBuilder, SdkLoggerProvider};
use opentelemetry_sdk::metrics::periodic_reader_with_async_runtime::PeriodicReader;
use opentelemetry_sdk::metrics::{SdkMeterProvider, Temporality};
use opentelemetry_sdk::resource::Resource;
use opentelemetry_sdk::runtime::Tokio;
use opentelemetry_sdk::trace::span_processor_with_async_runtime::BatchSpanProcessor;
use opentelemetry_sdk::trace::SdkTracerProvider;

use super::TelemetryConfig;

const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn build_tracer_provider(
    config: &TelemetryConfig,
    endpoint: &str,
    resource: &Resource,
) -> Result<SdkTracerProvider, ()> {
    let endpoint = validate_endpoint(endpoint)?;
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(TelemetryHttpClient::new(&config.traces.headers))
        .with_endpoint(endpoint)
        .with_timeout(EXPORT_TIMEOUT)
        .build()
        .map_err(|_| ())?;
    let batch = BatchSpanProcessor::builder(exporter, Tokio)
        .with_batch_config(
            opentelemetry_sdk::trace::BatchConfigBuilder::default()
                .with_scheduled_delay(config.trace_batch_delay)
                .build(),
        )
        .build();
    Ok(SdkTracerProvider::builder()
        .with_resource(resource.clone())
        .with_sampler(config.sampler.to_sdk())
        .with_span_processor(batch)
        .build())
}

pub(super) fn build_meter_provider(
    config: &TelemetryConfig,
    endpoint: &str,
    resource: &Resource,
) -> Result<SdkMeterProvider, ()> {
    let endpoint = validate_endpoint(endpoint)?;
    let exporter = opentelemetry_otlp::MetricExporter::builder()
        .with_http()
        .with_http_client(TelemetryHttpClient::new(&config.metrics.headers))
        .with_temporality(Temporality::Cumulative)
        .with_endpoint(endpoint)
        .with_timeout(EXPORT_TIMEOUT)
        .build()
        .map_err(|_| ())?;
    let reader = PeriodicReader::builder(exporter, Tokio)
        .with_interval(config.metric_export_interval)
        .build();
    Ok(SdkMeterProvider::builder()
        .with_resource(resource.clone())
        .with_reader(reader)
        .build())
}

pub(super) fn build_logger_provider(
    config: &TelemetryConfig,
    endpoint: &str,
    resource: &Resource,
) -> Result<SdkLoggerProvider, ()> {
    let endpoint = validate_endpoint(endpoint)?;
    let exporter = opentelemetry_otlp::LogExporter::builder()
        .with_http()
        .with_http_client(TelemetryHttpClient::new(&config.logs.headers))
        .with_endpoint(endpoint)
        .with_timeout(EXPORT_TIMEOUT)
        .build()
        .map_err(|_| ())?;
    let batch = BatchLogProcessor::builder(exporter, Tokio)
        .with_batch_config(
            BatchConfigBuilder::default()
                .with_scheduled_delay(config.log_batch_delay)
                .build(),
        )
        .build();
    Ok(SdkLoggerProvider::builder()
        .with_resource(resource.clone())
        .with_log_processor(batch)
        .build())
}

/// Async HTTP client shared by the three exporters.
///
/// A custom client is passed explicitly for two reasons: (1) 0.28's built-in
/// selection compiles neither the async nor the blocking branch when another
/// crate in the build enables `reqwest-blocking-client` alongside
/// `reqwest-client`; (2) its `with_headers` applies only the first explicit
/// header, so the parsed header list is injected on every request here instead.
/// Invalid header names/values are dropped, never rendered.
#[derive(Clone, Debug)]
struct TelemetryHttpClient {
    client: reqwest::Client,
    headers: Arc<[(HeaderName, HeaderValue)]>,
}

impl TelemetryHttpClient {
    fn new(headers: &[(String, String)]) -> Self {
        let headers: Vec<(HeaderName, HeaderValue)> = headers
            .iter()
            .filter_map(|(name, value)| {
                Some((
                    name.parse::<HeaderName>().ok()?,
                    value.parse::<HeaderValue>().ok()?,
                ))
            })
            .collect();
        Self {
            client: reqwest::Client::builder()
                .timeout(EXPORT_TIMEOUT)
                .build()
                .unwrap_or_default(),
            headers: Arc::from(headers),
        }
    }
}

#[async_trait::async_trait]
impl opentelemetry_http::HttpClient for TelemetryHttpClient {
    async fn send_bytes(
        &self,
        mut request: opentelemetry_http::Request<opentelemetry_http::Bytes>,
    ) -> Result<
        opentelemetry_http::Response<opentelemetry_http::Bytes>,
        opentelemetry_http::HttpError,
    > {
        for (name, value) in self.headers.iter() {
            request.headers_mut().insert(name.clone(), value.clone());
        }
        let mut response = self
            .client
            .execute(request.try_into()?)
            .await?
            .error_for_status()?;
        let headers = std::mem::take(response.headers_mut());
        let mut http_response = opentelemetry_http::Response::builder()
            .status(response.status())
            .body(response.bytes().await?)?;
        *http_response.headers_mut() = headers;
        Ok(http_response)
    }
}

/// Only plain HTTP(S) origins with a host. Userinfo is allowed (some
/// collectors use basic auth) but is never logged.
pub(super) fn validate_endpoint(raw: &str) -> Result<String, ()> {
    let url = url::Url::parse(raw).map_err(|_| ())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(());
    }
    Ok(raw.to_owned())
}
