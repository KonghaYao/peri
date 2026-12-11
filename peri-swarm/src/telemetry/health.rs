//! OTLP export health: process-local counters around the real exporters.
//!
//! The wrappers only observe and forward. They never retry, rewrite an error or
//! hold the request path; the batch processors decide when to export, and a
//! failed attempt is counted before the original result is returned.
//!
//! `Debug` is deliberately shallow: the inner exporter may know the collector
//! endpoint, header values and request bodies.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogBatch, LogExporter};
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::metrics::Temporality;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};
use opentelemetry_sdk::Resource;

/// Signal a counter belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Traces,
    Metrics,
    Logs,
}

impl Signal {
    const fn index(self) -> usize {
        match self {
            Self::Traces => 0,
            Self::Metrics => 1,
            Self::Logs => 2,
        }
    }
}

/// Counters for one signal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalHealth {
    pub attempts: u64,
    pub success: u64,
    /// Exports the collector accepted only partially. The 0.28 OTLP exporter
    /// does not surface a partial result, so this stays zero unless an exporter
    /// calls [`ExportHealth::record_partial`] explicitly.
    pub partial: u64,
    pub failure: u64,
    /// Items the collector reported as rejected in a partial success.
    pub rejected: u64,
}

/// A consistent-enough reading of the three signal counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExportSnapshot {
    pub traces: SignalHealth,
    pub metrics: SignalHealth,
    pub logs: SignalHealth,
}

impl ExportSnapshot {
    #[must_use]
    pub const fn for_signal(&self, signal: Signal) -> SignalHealth {
        match signal {
            Signal::Traces => self.traces,
            Signal::Metrics => self.metrics,
            Signal::Logs => self.logs,
        }
    }
}

#[derive(Debug, Default)]
struct SignalCounters {
    attempts: AtomicU64,
    success: AtomicU64,
    partial: AtomicU64,
    failure: AtomicU64,
    rejected: AtomicU64,
}

impl SignalCounters {
    fn snapshot(&self) -> SignalHealth {
        SignalHealth {
            attempts: self.attempts.load(Ordering::Relaxed),
            success: self.success.load(Ordering::Relaxed),
            partial: self.partial.load(Ordering::Relaxed),
            failure: self.failure.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Default)]
struct ExportCounters {
    signals: [SignalCounters; 3],
}

/// Cloneable handle shared by the guard and the three counting exporters.
#[derive(Clone, Debug, Default)]
pub struct ExportHealth(Arc<ExportCounters>);

impl ExportHealth {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn snapshot(&self) -> ExportSnapshot {
        ExportSnapshot {
            traces: self.0.signals[Signal::Traces.index()].snapshot(),
            metrics: self.0.signals[Signal::Metrics.index()].snapshot(),
            logs: self.0.signals[Signal::Logs.index()].snapshot(),
        }
    }

    /// Record a partial success reported by an exporter that can observe the
    /// rejected item count. The OTLP/HTTP exporter in 0.28 cannot, so this is
    /// exposed for future exporters rather than called by the wrappers here.
    pub fn record_partial(&self, signal: Signal, rejected: u64) {
        let counters = &self.0.signals[signal.index()];
        counters.partial.fetch_add(1, Ordering::Relaxed);
        counters.rejected.fetch_add(rejected, Ordering::Relaxed);
    }

    fn record_attempt(&self, signal: Signal) {
        self.0.signals[signal.index()]
            .attempts
            .fetch_add(1, Ordering::Relaxed);
    }

    fn record_result(&self, signal: Signal, success: bool) {
        let counters = &self.0.signals[signal.index()];
        if success {
            counters.success.fetch_add(1, Ordering::Relaxed);
        } else {
            counters.failure.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Span exporter wrapper; forwards the SDK result unchanged.
pub struct CountingSpanExporter<E> {
    inner: E,
    health: ExportHealth,
}

impl<E> CountingSpanExporter<E> {
    #[must_use]
    pub fn new(inner: E, health: ExportHealth) -> Self {
        Self { inner, health }
    }
}

impl<E: SpanExporter> SpanExporter for CountingSpanExporter<E> {
    fn export(&mut self, batch: Vec<SpanData>) -> BoxFuture<'static, OTelSdkResult> {
        self.health.record_attempt(Signal::Traces);
        let health = self.health.clone();
        let export = self.inner.export(batch);
        Box::pin(async move {
            let result = export.await;
            health.record_result(Signal::Traces, result.is_ok());
            result
        })
    }

    fn shutdown(&mut self) -> OTelSdkResult {
        self.inner.shutdown()
    }

    fn force_flush(&mut self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

impl<E> fmt::Debug for CountingSpanExporter<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingSpanExporter")
            .field("health", &self.health)
            .finish()
    }
}

/// Log exporter wrapper; forwards the SDK result unchanged.
pub struct CountingLogExporter<E> {
    inner: E,
    health: ExportHealth,
}

impl<E> CountingLogExporter<E> {
    #[must_use]
    pub fn new(inner: E, health: ExportHealth) -> Self {
        Self { inner, health }
    }
}

impl<E: LogExporter> LogExporter for CountingLogExporter<E> {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        self.health.record_attempt(Signal::Logs);
        let result = self.inner.export(batch).await;
        self.health.record_result(Signal::Logs, result.is_ok());
        result
    }

    fn shutdown(&mut self) -> OTelSdkResult {
        self.inner.shutdown()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

impl<E> fmt::Debug for CountingLogExporter<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingLogExporter")
            .field("health", &self.health)
            .finish()
    }
}

/// Metric exporter wrapper; forwards the SDK result unchanged.
pub struct CountingMetricExporter<E> {
    inner: E,
    health: ExportHealth,
}

impl<E> CountingMetricExporter<E> {
    #[must_use]
    pub fn new(inner: E, health: ExportHealth) -> Self {
        Self { inner, health }
    }
}

#[async_trait::async_trait]
impl<E: PushMetricExporter> PushMetricExporter for CountingMetricExporter<E> {
    async fn export(&self, metrics: &mut ResourceMetrics) -> OTelSdkResult {
        self.health.record_attempt(Signal::Metrics);
        let result = self.inner.export(metrics).await;
        self.health.record_result(Signal::Metrics, result.is_ok());
        result
    }

    async fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush().await
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.inner.shutdown()
    }

    fn temporality(&self) -> Temporality {
        self.inner.temporality()
    }
}

impl<E> fmt::Debug for CountingMetricExporter<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingMetricExporter")
            .field("health", &self.health)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_sdk::error::OTelSdkError;

    #[derive(Clone, Copy)]
    enum Outcome {
        Success,
        Failure,
    }

    struct FakeSpanExporter {
        outcome: Outcome,
    }

    impl fmt::Debug for FakeSpanExporter {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("OTLP-ENDPOINT-CANARY")
        }
    }

    impl SpanExporter for FakeSpanExporter {
        fn export(&mut self, _batch: Vec<SpanData>) -> BoxFuture<'static, OTelSdkResult> {
            let outcome = self.outcome;
            Box::pin(async move {
                match outcome {
                    Outcome::Success => Ok(()),
                    Outcome::Failure => {
                        Err(OTelSdkError::InternalFailure("exporter failed".to_owned()))
                    }
                }
            })
        }
    }

    fn exporter(outcome: Outcome, health: &ExportHealth) -> CountingSpanExporter<FakeSpanExporter> {
        CountingSpanExporter::new(FakeSpanExporter { outcome }, health.clone())
    }

    #[tokio::test]
    async fn success_and_failure_are_counted_per_attempt() {
        let health = ExportHealth::new();
        exporter(Outcome::Success, &health)
            .export(Vec::new())
            .await
            .expect("successful export");
        let error = exporter(Outcome::Failure, &health)
            .export(Vec::new())
            .await
            .expect_err("failed export");
        assert!(matches!(
            error,
            OTelSdkError::InternalFailure(ref message) if message == "exporter failed"
        ));

        let traces = health.snapshot().traces;
        assert_eq!(traces.attempts, 2);
        assert_eq!(traces.success, 1);
        assert_eq!(traces.failure, 1);
        assert_eq!(health.snapshot().metrics.attempts, 0);
    }

    #[test]
    fn partial_success_keeps_the_rejected_count() {
        let health = ExportHealth::new();
        health.record_partial(Signal::Logs, 7);
        let logs = health.snapshot().logs;
        assert_eq!(logs.partial, 1);
        assert_eq!(logs.rejected, 7);
        assert_eq!(logs.success, 0);
    }

    #[test]
    fn debug_never_renders_the_inner_exporter() {
        let health = ExportHealth::new();
        let wrapper = CountingSpanExporter::new(
            FakeSpanExporter {
                outcome: Outcome::Success,
            },
            health,
        );
        let debug = format!("{wrapper:?}");
        assert!(debug.contains("CountingSpanExporter"));
        assert!(!debug.contains("OTLP-ENDPOINT-CANARY"));
        assert!(!debug.contains("exporter failed"));
    }
}
