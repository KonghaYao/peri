//! 静态诊断：零网络、无子进程、不写 settings（设计 §9.2）。

use std::collections::BTreeMap;

use peri_acp_types::plugin::McpServerConfig;

use super::deps::{
    analyze_dependencies, scope_from_source, EnvPresence, TemplateRefKind,
};
use super::tree::{
    DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticScope, DiagnosticStatus,
};

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// 对给定实例映射做全量静态诊断。
pub fn diagnose_static(
    servers: &BTreeMap<String, McpServerConfig>,
    env: &dyn EnvPresence,
) -> DiagnosticReport {
    let observed_at = now_rfc3339();
    let mut roots = Vec::with_capacity(servers.len());
    for (name, config) in servers {
        roots.push(diagnose_instance_static(name, config, env, &observed_at));
    }
    DiagnosticReport {
        mode: DiagnosticMode::Static,
        observed_at,
        roots,
    }
}

/// 单实例静态诊断树。
pub fn diagnose_instance_static(
    name: &str,
    config: &McpServerConfig,
    env: &dyn EnvPresence,
    observed_at: &str,
) -> DiagnosticNode {
    let scope = scope_from_source(config.source.as_ref());
    let analysis = analyze_dependencies(config, env);
    let mode = DiagnosticMode::Static;

    let mut children = Vec::new();

    // ── 运行环境（npm / npx）──
    if let Some(runtime) = &analysis.runtime {
        let mut runtime_children = Vec::new();
        runtime_children.push(DiagnosticNode::leaf(
            "runtime.node",
            Some(name),
            Some(scope),
            if runtime.node_found {
                DiagnosticStatus::Pass
            } else {
                DiagnosticStatus::Fail
            },
            !runtime.node_found,
            if runtime.node_found {
                "Node.js is discoverable on PATH".to_string()
            } else {
                "Node.js was not found on PATH".to_string()
            },
            (!runtime.node_found).then(|| {
                "Install Node.js on the host that runs Peri, then re-check".to_string()
            }),
            observed_at,
            mode,
        ));
        runtime_children.push(DiagnosticNode::leaf(
            "runtime.npx",
            Some(name),
            Some(scope),
            if runtime.npx_found {
                DiagnosticStatus::Pass
            } else {
                DiagnosticStatus::Fail
            },
            !runtime.npx_found,
            if runtime.npx_found {
                "npx is discoverable on PATH".to_string()
            } else {
                "npx was not found on PATH".to_string()
            },
            (!runtime.npx_found).then(|| {
                "Ensure npm/npx is installed and on PATH for the Peri host".to_string()
            }),
            observed_at,
            mode,
        ));
        if let Some((identifier, version)) = &analysis.npm_install {
            runtime_children.push(DiagnosticNode::leaf(
                "npm.package.lock",
                Some(name),
                Some(scope),
                DiagnosticStatus::Pass,
                false,
                format!("package locked as `{identifier}@{version}`"),
                None,
                observed_at,
                mode,
            ));
            runtime_children.push(DiagnosticNode::leaf(
                "npm.package.download",
                Some(name),
                Some(scope),
                DiagnosticStatus::Unknown,
                false,
                "package downloadability not checked in static mode".to_string(),
                Some("Run deep diagnose on this instance to probe connect/download".to_string()),
                observed_at,
                mode,
            ));
        }
        children.push(DiagnosticNode::group(
            "runtime",
            Some(name),
            Some(scope),
            "runtime environment",
            observed_at,
            mode,
            runtime_children,
        ));
    }

    // ── 环境变量 / 输入 ──
    let mut env_children = Vec::new();
    for dep in &analysis.refs {
        match &dep.kind {
            TemplateRefKind::HostEnv {
                name: var,
                required,
                secret: _,
                target,
                inferred,
            } => {
                let (status, blocking, message, remediation) = if dep.present {
                    (
                        DiagnosticStatus::Pass,
                        false,
                        format!("`{var}` is set (referenced by `{target}`)"),
                        None,
                    )
                } else if *required {
                    let infer_note = if *inferred {
                        " [inferred from template]"
                    } else {
                        ""
                    };
                    (
                        DiagnosticStatus::Fail,
                        true,
                        format!("missing `{var}` required by `{target}`{infer_note}"),
                        Some(format!(
                            "Provide `{var}` in the host environment running Peri, then re-check"
                        )),
                    )
                } else {
                    (
                        DiagnosticStatus::Warn,
                        false,
                        format!("optional `{var}` for `{target}` is not set"),
                        Some(format!(
                            "Optionally set `{var}` if the server needs it; missing optional values do not block start"
                        )),
                    )
                };
                env_children.push(DiagnosticNode::leaf(
                    format!("env.{var}"),
                    Some(name),
                    Some(scope),
                    status,
                    blocking,
                    message,
                    remediation,
                    observed_at,
                    mode,
                ));
            }
            TemplateRefKind::PluginRoot => {
                env_children.push(DiagnosticNode::leaf(
                    "env.plugin_root",
                    Some(name),
                    Some(scope),
                    DiagnosticStatus::Unknown,
                    false,
                    "`CLAUDE_PLUGIN_ROOT` is a plugin placeholder; not checked as host env".to_string(),
                    None,
                    observed_at,
                    mode,
                ));
            }
            TemplateRefKind::PluginData => {
                env_children.push(DiagnosticNode::leaf(
                    "env.plugin_data",
                    Some(name),
                    Some(scope),
                    DiagnosticStatus::Unknown,
                    false,
                    "`CLAUDE_PLUGIN_DATA` is a plugin placeholder; not checked as host env".to_string(),
                    None,
                    observed_at,
                    mode,
                ));
            }
            TemplateRefKind::UserConfig { key } => {
                env_children.push(DiagnosticNode::leaf(
                    format!("env.user_config.{key}"),
                    Some(name),
                    Some(scope),
                    DiagnosticStatus::Unknown,
                    false,
                    format!("`user_config.{key}` is a plugin user_config placeholder"),
                    None,
                    observed_at,
                    mode,
                ));
            }
        }
    }
    if !env_children.is_empty() {
        children.push(DiagnosticNode::group(
            "env",
            Some(name),
            Some(scope),
            "environment inputs",
            observed_at,
            mode,
            env_children,
        ));
    }

    // ── HTTP 结构 ──
    if let Some(http) = &analysis.http {
        let mut http_children = Vec::new();
        http_children.push(DiagnosticNode::leaf(
            "http.url.structure",
            Some(name),
            Some(scope),
            if http.url_ok {
                DiagnosticStatus::Pass
            } else {
                DiagnosticStatus::Fail
            },
            !http.url_ok,
            http.url_message.clone(),
            (!http.url_ok).then(|| "Fix the url template in settings, then re-check".to_string()),
            observed_at,
            mode,
        ));
        for (header, issue) in &http.header_issues {
            http_children.push(DiagnosticNode::leaf(
                format!("http.header.{header}.structure"),
                Some(name),
                Some(scope),
                DiagnosticStatus::Fail,
                true,
                issue.clone(),
                Some(format!("Fix header `{header}` template, then re-check")),
                observed_at,
                mode,
            ));
        }
        if http.header_issues.is_empty() && config.headers.as_ref().is_some_and(|h| !h.is_empty()) {
            http_children.push(DiagnosticNode::leaf(
                "http.headers.structure",
                Some(name),
                Some(scope),
                DiagnosticStatus::Pass,
                false,
                "header templates are structurally valid".to_string(),
                None,
                observed_at,
                mode,
            ));
        }
        children.push(DiagnosticNode::group(
            "http",
            Some(name),
            Some(scope),
            "address and headers",
            observed_at,
            mode,
            http_children,
        ));
    }

    // ── 连接（静态默认跳过）──
    let blocking_deps = analysis.blocking_skip_reason();
    let connection = if config.disabled.unwrap_or(false) {
        DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            "instance is disabled; connection not attempted".to_string(),
            None,
            observed_at,
            mode,
        )
    } else if config.dynamic {
        DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Unknown,
            false,
            "dynamic instance not triggered yet".to_string(),
            Some("Load on demand, or run deep diagnose after enabling".to_string()),
            observed_at,
            mode,
        )
    } else if let Some(reason) = blocking_deps {
        DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            format!("skipped until required dependencies are fixed ({reason})"),
            Some("Fix blocking items above, then re-check and load".to_string()),
            observed_at,
            mode,
        )
    } else {
        DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Unknown,
            false,
            "connection not checked in static mode".to_string(),
            Some("Run deep diagnose on this instance to probe the connection".to_string()),
            observed_at,
            mode,
        )
    };
    children.push(connection);

    let summary = instance_summary(config, scope, &analysis);
    DiagnosticNode::group(
        format!("instance.{name}"),
        Some(name),
        Some(scope),
        summary,
        observed_at,
        mode,
        children,
    )
}

fn instance_summary(
    config: &McpServerConfig,
    scope: DiagnosticScope,
    analysis: &super::deps::DependencyAnalysis,
) -> String {
    let transport = if config.url.is_some() {
        "streamable-http"
    } else if config.command.is_some() {
        "stdio"
    } else {
        "unknown-transport"
    };
    let scope_label = match scope {
        DiagnosticScope::Global => "global",
        DiagnosticScope::Project => "project",
        DiagnosticScope::Plugin => "plugin",
        DiagnosticScope::Builtin => "builtin",
        DiagnosticScope::Acp => "acp",
        DiagnosticScope::WorkspaceRemote => "workspace-remote",
        DiagnosticScope::Unknown => "unknown-scope",
    };
    if let Some(reason) = analysis.blocking_skip_reason() {
        format!("{scope_label} · {transport} · blocked: {reason}")
    } else if config.disabled.unwrap_or(false) {
        format!("{scope_label} · {transport} · disabled")
    } else if config.dynamic {
        format!("{scope_label} · {transport} · dynamic")
    } else {
        format!("{scope_label} · {transport} · dependencies ok (static)")
    }
}
