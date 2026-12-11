//! OTel 环境变量名与“是否显式请求导出”，**始终编译**。
//!
//! 精简构建（无 `telemetry` feature）没有任何 OTLP 代码，但启动仍要区分两种环境：
//! 完全没配 OTLP 是正常的 no-op；显式配了 endpoint 却没编入导出能力则是配置错误，
//! 必须启动失败而不是静默无遥测。这里只读变量名和非空形状，不解析 URL，也不渲染值。

/// 关闭整个 OTel SDK；为 `true` 时即使配了 endpoint 也不导出。
pub const ENV_SDK_DISABLED: &str = "OTEL_SDK_DISABLED";
/// 三信号共用的 OTLP/HTTP endpoint。
pub const ENV_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
pub const ENV_TRACES_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
pub const ENV_METRICS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT";
pub const ENV_LOGS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";

/// Endpoint variables that count as an explicit export request.
const ENDPOINT_VARIABLES: [&str; 4] = [
    ENV_ENDPOINT,
    ENV_TRACES_ENDPOINT,
    ENV_METRICS_ENDPOINT,
    ENV_LOGS_ENDPOINT,
];

/// The first endpoint variable that explicitly requests export.
///
/// `OTEL_SDK_DISABLED=true` (case-insensitive, trimmed) wins over every
/// endpoint, matching [`crate::telemetry::TelemetryConfig`]'s disabled path.
/// Empty or whitespace-only values do not request anything: the telemetry
/// parser treats them as unset.
#[must_use]
pub fn export_requested<F>(lookup: F) -> Option<&'static str>
where
    F: Fn(&str) -> Option<String>,
{
    let disabled =
        lookup(ENV_SDK_DISABLED).is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
    if disabled {
        return None;
    }
    ENDPOINT_VARIABLES
        .into_iter()
        .find(|name| lookup(name).is_some_and(|value| !value.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn the_first_explicit_endpoint_variable_is_reported() {
        assert_eq!(
            export_requested(lookup(&[(ENV_METRICS_ENDPOINT, "http://collector")])),
            Some(ENV_METRICS_ENDPOINT)
        );
        assert_eq!(
            export_requested(lookup(&[
                (ENV_ENDPOINT, "http://collector"),
                (ENV_TRACES_ENDPOINT, "http://collector/v1/traces"),
            ])),
            Some(ENV_ENDPOINT)
        );
        assert_eq!(export_requested(lookup(&[])), None);
    }

    #[test]
    fn empty_values_do_not_request_export_and_the_sdk_switch_wins() {
        assert_eq!(export_requested(lookup(&[(ENV_ENDPOINT, "  ")])), None);
        assert_eq!(
            export_requested(lookup(&[
                (ENV_ENDPOINT, "http://collector"),
                (ENV_SDK_DISABLED, " TRUE "),
            ])),
            None
        );
        assert_eq!(
            export_requested(lookup(&[
                (ENV_ENDPOINT, "http://collector"),
                (ENV_SDK_DISABLED, "false"),
            ])),
            Some(ENV_ENDPOINT)
        );
    }
}
