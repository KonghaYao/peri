use peri_acp_types::configuration::ConfigurationErrorKind;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Default)]
struct WarnCounter(Arc<AtomicUsize>);

impl WarnCounter {
    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl tracing::Subscriber for WarnCounter {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn configuration_failure_preserves_classification_and_content() {
    let diagnostic = "denied /tmp/fixture https://fixture.invalid?token=synthetic";
    let failure =
        crate::server::failure(io::Error::new(io::ErrorKind::PermissionDenied, diagnostic));
    assert!(matches!(
        failure.kind,
        ConfigurationErrorKind::PermissionDenied
    ));
    assert_eq!(failure.message, diagnostic);
}

/// 可选配置文件缺失是正常读取结果：保留 NotFound 分类与内容，但不产生 WARN。
#[test]
fn missing_configuration_file_is_classified_without_warning() {
    let diagnostic = "No such file or directory (os error 2)";
    let warnings = WarnCounter::default();
    let failure = tracing::subscriber::with_default(warnings.clone(), || {
        crate::server::failure(io::Error::new(io::ErrorKind::NotFound, diagnostic))
    });
    assert!(matches!(failure.kind, ConfigurationErrorKind::NotFound));
    assert_eq!(failure.message, diagnostic);
    assert_eq!(warnings.count(), 0, "缺失文件不得产生 WARN");
}

/// 真实读取/权限失败仍保留 WARN 诊断，不被缺失路径的静默规则吞掉。
#[test]
fn real_configuration_read_failure_still_warns() {
    let warnings = WarnCounter::default();
    let failure = tracing::subscriber::with_default(warnings.clone(), || {
        crate::server::failure(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Permission denied (os error 13)",
        ))
    });
    assert!(matches!(
        failure.kind,
        ConfigurationErrorKind::PermissionDenied
    ));
    assert_eq!(warnings.count(), 1, "真实失败必须保留 WARN 诊断");
}
