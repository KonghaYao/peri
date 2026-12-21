use super::{Tool, ToolAllowlist};

/// 结构化日志里列出的被排除工具名上限（避免策略噪音无限膨胀）。
pub(super) const TOOL_POLICY_LOG_NAME_LIMIT: usize = 32;

/// 每个带策略的 server 在准入时输出一次 `mcp.tool_policy` 事实。
///
/// 只有“确实收窄了”或“声明的名字本次未命中”才用 `info`，否则 `debug`，
/// 避免 per-reason 目录重建刷屏。**不输出 headers / 凭据**：这里只有工具名。
pub(super) fn log_tool_policy(
    session_id: Option<&str>,
    server: &str,
    policy: &ToolAllowlist,
    discovered_tools: &[Tool],
    admitted: usize,
    excluded: &[String],
) {
    use std::collections::BTreeSet;

    let declared = match policy.declared_names() {
        None => "unrestricted".to_string(),
        Some(names) if names.is_empty() => "deny_all".to_string(),
        Some(names) => format!("names={}", names.len()),
    };
    let discovered_names: BTreeSet<&str> = discovered_tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect();
    let unmatched: Vec<&str> = policy
        .declared_names()
        .map(|names| {
            names
                .iter()
                .map(String::as_str)
                .filter(|name| !discovered_names.contains(name))
                .take(TOOL_POLICY_LOG_NAME_LIMIT)
                .collect()
        })
        .unwrap_or_default();
    let discovered = discovered_tools.len();
    let narrowed = admitted != discovered || !unmatched.is_empty();
    if narrowed {
        tracing::info!(
            target: "mcp.tool_policy",
            session_id = session_id.unwrap_or_default(),
            server = %server,
            declared = %declared,
            discovered,
            admitted,
            excluded = ?excluded,
            unmatched_declared = ?unmatched,
            "session mcp allowed_tools is enforced at bridge construction"
        );
    } else {
        tracing::debug!(
            target: "mcp.tool_policy",
            session_id = session_id.unwrap_or_default(),
            server = %server,
            declared = %declared,
            discovered,
            admitted,
            "session mcp allowed_tools admits every discovered tool"
        );
    }
}
