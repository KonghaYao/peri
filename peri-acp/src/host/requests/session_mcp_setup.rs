//! ACP session setup MCP declarations consumed before the session pool starts.

use std::collections::HashMap;
use std::sync::Arc;

use agent_client_protocol_schema::v2::McpServer;
use peri_acp_types::mcp_tool_policy::ToolAllowlist;
use peri_acp_types::plugin::{ConfigSource, McpServerConfig};
use serde_json::{Map, Value};

use crate::transport::types::AcpError;

/// ACP `_meta` 中声明 MCP 订阅的 peri 扩展键。
///
/// 值形状与 `.mcp.json` 的 `subscriptions` 一致，交给 [`McpServerConfig`] 校验。
/// 键名沿用 ACP 消息中 peri 扩展的点号命名（如 `peri.instructions`）。
const SUBSCRIPTIONS_META_KEY: &str = "peri.subscriptions";

/// ACP `_meta` 中的沙箱可见工作区根（网关 `workspace` 条目携带）。
///
/// 该值是沙箱内的路径，只用于渲染 agent 可见的环境块；网关宿主路径仍取会话
/// `cwd`。缺失或非法时忽略，不影响会话。
const WORKSPACE_PATH_META_KEY: &str = "peri.workspacePath";

/// ACP `_meta` 中把该 server 的全部工具提升为 direct 的 Peri 扩展键。
///
/// 官方 ACP `McpServer` 与 OpenAI `mcp` 工具声明都没有这个字段（官方只在
/// `function` 工具上有 `defer_loading`），因此它是 Peri 扩展，语义由网关写入：
/// `false` → 该 server 全部工具 direct；缺失或 `true` → 保持 deferred。
/// 这里**显式**校验类型：缺失才回落默认，非布尔一律 `-32602`，不做静默忽略。
const DEFER_LOADING_META_KEY: &str = "peri.openai.defer_loading";

/// ACP `_meta` 中的 per-server 工具白名单（OpenAI `mcp.allowed_tools`）。
///
/// 形状与解析规则唯一权威在 [`ToolAllowlist::parse`]：数组 / `{tool_names}` /
/// `{read_only: false}` 受支持；对象里的未知键、非字符串元素与
/// `{read_only: true}` 都**显式拒绝**（`-32602`），宿主绝不静默忽略非法策略。
const ALLOWED_TOOLS_META_KEY: &str = "peri.openai.allowed_tools";

/// Swarm 内部保留的 artifact MCP server 名。
///
/// 只接受精确小写的 HTTP 条目（由网关注入）；大小写变体与非 HTTP 传输都按
/// 非法保留名拒绝，不能落入普通 server 名分支。
const SWARM_ARTIFACTS_SERVER_NAME: &str = "swarm_artifacts";

/// `swarm_artifacts` 暴露为 direct 系统工具的原始工具名。
const SWARM_ARTIFACTS_TOOL_NAME: &str = "upload_artifact";

fn with_meta_subscriptions(meta: Option<&Map<String, Value>>, mut entry: Value) -> Value {
    if let Some(subscriptions) = meta.and_then(|meta| meta.get(SUBSCRIPTIONS_META_KEY)) {
        entry["subscriptions"] = subscriptions.clone();
    }
    entry
}

/// 读取 `_meta["peri.workspacePath"]`：只接受**非空绝对路径**。
///
/// 空串、相对路径与非字符串一律返回 `None`（回落会话 cwd），不报错——这是
/// 渲染提示，不是会话准入条件。
fn workspace_path_from_meta(meta: Option<&Map<String, Value>>) -> Option<String> {
    let path = meta?.get(WORKSPACE_PATH_META_KEY)?.as_str()?;
    (!path.is_empty() && path.starts_with('/')).then(|| path.to_owned())
}

/// 读取 `_meta["peri.openai.defer_loading"]`。
///
/// 缺失 → `None`（保持 deferred）；布尔 → 原值；其它类型（含 `null`）→ `-32602`。
/// 与 `workspacePath` 的“忽略非法提示”不同：这个键决定模型可见的工具面，
/// 静默降级会让调用方以为 direct 已生效。
fn defer_loading_from_meta(meta: Option<&Map<String, Value>>) -> Result<Option<bool>, AcpError> {
    match meta.and_then(|meta| meta.get(DEFER_LOADING_META_KEY)) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(AcpError::new(-32602, "Invalid MCP server defer_loading")),
    }
}

/// 读取 `_meta["peri.openai.allowed_tools"]`（会话声明的 per-server 白名单）。
///
/// 缺失 ⇒ `Ok(None)`（不收窄）；可解析 ⇒ 策略（`{}` 这类无收窄声明归一到 `None`）；
/// 存在但不可解析 ⇒ `-32602`。宿主不“忽略”非法值：忽略会让调用方以为限制已生效。
/// gateway 已在 HTTP 入口拒绝这些形状，这里覆盖非 swarm 的 ACP 调用方。
fn allowed_tools_from_meta(
    meta: Option<&Map<String, Value>>,
) -> Result<Option<ToolAllowlist>, AcpError> {
    let Some(value) = meta.and_then(|meta| meta.get(ALLOWED_TOOLS_META_KEY)) else {
        return Ok(None);
    };
    ToolAllowlist::parse(value)
        .map_err(|_| AcpError::new(-32602, "Invalid MCP server allowed_tools"))
}

pub(super) fn session_mcp_servers(
    params: &Value,
) -> Result<HashMap<String, McpServerConfig>, AcpError> {
    // ACP v2 applies DefaultOnNull to mcpServers on both new and resume.
    let Some(entries) = params.get("mcpServers").filter(|value| !value.is_null()) else {
        return Ok(HashMap::new());
    };
    let entries = entries
        .as_array()
        .ok_or_else(|| AcpError::new(-32602, "mcpServers must be an array"))?;
    let mut servers = HashMap::new();
    for entry in entries {
        let server: McpServer = serde_json::from_value(entry.clone())
            .map_err(|error| AcpError::new(-32602, format!("Invalid mcpServers entry: {error}")))?;
        let (name, mut config, meta) = match server {
            McpServer::Http(http) => {
                if !http.url.starts_with("https://") && !http.url.starts_with("http://") {
                    return Err(AcpError::new(-32602, "HTTP MCP URL must use http or https"));
                }
                let headers: HashMap<_, _> = http
                    .headers
                    .into_iter()
                    .map(|h| (h.name, h.value))
                    .collect();
                let meta = http.meta;
                let config: McpServerConfig = serde_json::from_value(with_meta_subscriptions(
                    meta.as_ref(),
                    serde_json::json!({"url": http.url, "headers": headers}),
                ))
                .map_err(|error| {
                    AcpError::new(-32602, format!("Invalid HTTP MCP server: {error}"))
                })?;
                (http.name, config, meta)
            }
            McpServer::Stdio(stdio) => {
                let env: HashMap<_, _> = stdio.env.into_iter().map(|e| (e.name, e.value)).collect();
                let meta = stdio.meta;
                let config: McpServerConfig = serde_json::from_value(with_meta_subscriptions(
                    meta.as_ref(),
                    serde_json::json!({"command": stdio.command, "args": stdio.args, "env": env}),
                ))
                .map_err(|error| {
                    AcpError::new(-32602, format!("Invalid stdio MCP server: {error}"))
                })?;
                (stdio.name, config, meta)
            }
            McpServer::Acp(_) => continue,
            _ => return Err(AcpError::new(-32602, "Unsupported MCP transport")),
        };
        // 与 `McpControlAction::Register` 同一判定：v5 出口名 `peri` 与迁移期实例名
        // 都不可被客户端接管，大小写不敏感以阻止 `Web` 之类的变体绕过。
        // Swarm 内部保留名 `swarm_artifacts` 仅放行精确小写的 HTTP 条目；
        // 大小写变体与其他传输一律拒绝，防止借普通 server 名分支绕过。
        let swarm_artifacts_variant = name.eq_ignore_ascii_case(SWARM_ARTIFACTS_SERVER_NAME);
        let swarm_artifacts = name == SWARM_ARTIFACTS_SERVER_NAME;
        if name.is_empty()
            || (peri_acp_types::builtin_mcp::v5::is_reserved_server_name_ignore_ascii_case(&name)
                && name != "workspace")
            || (name == "workspace" && config.url.is_none())
            || (swarm_artifacts_variant && (!swarm_artifacts || config.url.is_none()))
        {
            return Err(AcpError::new(
                -32602,
                "Invalid MCP server name or workspace transport",
            ));
        }
        if name == "workspace" {
            config.source = Some(ConfigSource::WorkspaceRemote);
            config.system_mcp = Some(true);
            // 沙箱可见工作区根：只影响 agent 可见的环境块，不改变会话 cwd。
            config.workspace_path = workspace_path_from_meta(meta.as_ref());
        }
        if swarm_artifacts {
            config.source = Some(ConfigSource::Acp);
            config.system_mcp = Some(true);
            config.system_mcp_tools = Some(vec![SWARM_ARTIFACTS_TOOL_NAME.to_string()]);
        }
        // 显式键是权威；`_meta["peri.openai.extra"]` 里的同名字段只用于保真转发。
        config.defer_loading = defer_loading_from_meta(meta.as_ref())?;
        // 会话声明的工具白名单：只由 `_meta` 填充，配置 wire 不提供该能力。
        config.allowed_tools = allowed_tools_from_meta(meta.as_ref())?.map(Arc::new);
        if servers.insert(name.clone(), config).is_some() {
            return Err(AcpError::new(
                -32602,
                format!("Duplicate MCP server: {name}"),
            ));
        }
    }
    Ok(servers)
}

#[cfg(test)]
mod acp_setup_tests {
    use super::*;

    #[test]
    fn http_workspace_setup_is_session_scoped_and_system_ready() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name":"workspace", "url":"https://example.test/mcp", "headers":[]}
        ]}))
        .unwrap();
        let workspace = &servers["workspace"];
        assert_eq!(workspace.url.as_deref(), Some("https://example.test/mcp"));
        assert_eq!(workspace.source, Some(ConfigSource::WorkspaceRemote));
        assert_eq!(workspace.system_mcp, Some(true));
        assert!(workspace.system_mcp_tools.is_none());
    }

    #[test]
    fn meta_subscriptions_are_forwarded_for_http_and_stdio() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "im",
                "url": "https://im.test/mcp",
                "headers": [],
                "_meta": {"peri.subscriptions": {
                    "resources": ["im://inbox"],
                    "toolsListChanged": true
                }}
            },
            {
                "type": "stdio",
                "name": "local",
                "command": "/bin/echo",
                "args": [],
                "env": [],
                "_meta": {"peri.subscriptions": {"promptsListChanged": true}}
            }
        ]}))
        .unwrap();

        let http = servers["im"]
            .subscriptions
            .as_ref()
            .expect("HTTP subscriptions");
        assert_eq!(http.resources, vec!["im://inbox"]);
        assert!(http.tools_list_changed);

        let stdio = servers["local"]
            .subscriptions
            .as_ref()
            .expect("stdio subscriptions");
        assert!(stdio.prompts_list_changed);
    }

    #[test]
    fn invalid_meta_subscriptions_are_rejected_with_invalid_params() {
        let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "im",
                "url": "https://im.test/mcp",
                "headers": [],
                "_meta": {"peri.subscriptions": {"resources": "im://inbox"}}
            }
        ]}))
        .unwrap_err();
        assert_eq!(error.code, -32602);
    }

    #[test]
    fn unrelated_meta_keys_do_not_enable_subscriptions() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "im",
                "url": "https://im.test/mcp",
                "headers": [],
                "_meta": {"other": {"resources": ["im://inbox"]}}
            }
        ]}))
        .unwrap();
        assert!(servers["im"].subscriptions.is_none());
    }

    #[test]
    fn workspace_meta_path_is_captured_for_the_workspace_entry() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "workspace",
                "url": "https://example.test/mcp",
                "headers": [],
                "_meta": {
                    "peri.swarmSandbox": true,
                    "peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123456789abcdef/workspace"
                }
            }
        ]}))
        .unwrap();
        assert_eq!(
            servers["workspace"].workspace_path.as_deref(),
            Some("/var/lib/peri-sandbox/s/sbx_0123456789abcdef/workspace")
        );
        // 运行期事实：不得出现在序列化（wire）视图里。
        let wire = serde_json::to_value(&servers["workspace"]).unwrap();
        assert!(wire.get("workspace_path").is_none(), "{wire}");
        assert!(wire.get("workspacePath").is_none(), "{wire}");
    }

    #[test]
    fn workspace_meta_path_is_ignored_for_non_workspace_entries() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "im",
                "url": "https://im.test/mcp",
                "headers": [],
                "_meta": {"peri.workspacePath": "/var/lib/peri-sandbox/s/sbx_0123/workspace"}
            }
        ]}))
        .unwrap();
        assert!(servers["im"].workspace_path.is_none());
    }

    #[test]
    fn empty_or_relative_workspace_meta_path_is_ignored_without_failing() {
        for hint in [
            serde_json::json!(""),
            serde_json::json!("relative/workspace"),
            serde_json::json!(42),
            serde_json::json!({"path": "/var/lib/peri-sandbox/workspace"}),
            serde_json::Value::Null,
        ] {
            let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
                {
                    "type": "http",
                    "name": "workspace",
                    "url": "https://example.test/mcp",
                    "headers": [],
                    "_meta": {"peri.workspacePath": hint}
                }
            ]}))
            .expect("invalid hint must not fail the session");
            assert!(
                servers["workspace"].workspace_path.is_none(),
                "hint {hint} must fall back to the session cwd"
            );
        }
    }

    #[test]
    fn stdio_declaration_requires_a_transport_type() {
        let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"name":"local", "command":"/bin/echo", "args": [], "env":[]}
        ]}))
        .unwrap_err();
        assert_eq!(error.code, -32602);
    }

    #[test]
    fn omitted_null_and_empty_mcp_servers_declare_no_servers() {
        for params in [
            serde_json::json!({}),
            serde_json::json!({"mcpServers": null}),
            serde_json::json!({"mcpServers": []}),
        ] {
            assert!(session_mcp_servers(&params).unwrap().is_empty());
        }
    }

    #[test]
    fn invalid_session_server_list_is_rejected() {
        assert!(session_mcp_servers(&serde_json::json!({"mcpServers": {}})).is_err());
        assert!(session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name":"workspace", "url":"https://a.test", "headers":[]},
            {"type":"http", "name":"workspace", "url":"https://b.test", "headers":[]}
        ]}))
        .is_err());
    }

    #[test]
    fn reserved_server_names_are_rejected_case_insensitively() {
        for name in ["peri", "Web", "Workspace", "workspace"] {
            let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
                {"type":"stdio", "name": name, "command": "/bin/echo", "args": [], "env": []}
            ]}))
            .unwrap_err();
            assert_eq!(error.code, -32602, "{name} 必须被拒绝");
        }
        let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name": "Workspace", "url": "https://example.test/mcp", "headers": []}
        ]}))
        .unwrap_err();
        assert_eq!(
            error.code, -32602,
            "大小写变体不得借 workspace remote 例外接管保留名"
        );
    }

    #[test]
    fn workspace_remote_is_the_only_reserved_name_exception() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name":"workspace", "url":"https://example.test/mcp", "headers":[]}
        ]}))
        .unwrap();
        assert_eq!(
            servers["workspace"].source,
            Some(ConfigSource::WorkspaceRemote)
        );
    }

    // ── Swarm 内部保留名：`swarm_artifacts` ─────────────────────────────────

    #[test]
    fn swarm_artifacts_http_setup_is_direct_system_mcp_for_upload_artifact() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "swarm_artifacts",
                "url": "https://swarm.test/v1/internal/artifacts/mcp",
                "headers": [{"name": "Authorization", "value": "Bearer token"}],
                "_meta": {
                    "peri.openai.defer_loading": false,
                    "peri.openai.allowed_tools": ["upload_artifact"],
                    "peri.swarmArtifacts": {"endpoint": "internal"}
                }
            }
        ]}))
        .unwrap();
        let artifacts = &servers["swarm_artifacts"];
        assert_eq!(
            artifacts.url.as_deref(),
            Some("https://swarm.test/v1/internal/artifacts/mcp")
        );
        assert_eq!(
            artifacts
                .headers
                .as_ref()
                .and_then(|headers| headers.get("Authorization"))
                .map(String::as_str),
            Some("Bearer token")
        );
        assert_eq!(artifacts.source, Some(ConfigSource::Acp));
        assert_eq!(artifacts.system_mcp, Some(true));
        assert_eq!(
            artifacts.system_mcp_tools,
            Some(vec![SWARM_ARTIFACTS_TOOL_NAME.to_string()])
        );
        assert!(artifacts.workspace_path.is_none());
        assert_eq!(artifacts.defer_loading, Some(false));
        let policy = artifacts.allowed_tools.as_ref().expect("allowed_tools");
        let declared: Vec<String> = policy
            .declared_names()
            .expect("narrowing policy")
            .iter()
            .cloned()
            .collect();
        assert_eq!(declared, vec!["upload_artifact".to_string()]);
    }

    #[test]
    fn swarm_artifacts_requires_an_http_url() {
        for entry in [
            serde_json::json!({
                "type": "stdio",
                "name": "swarm_artifacts",
                "command": "/bin/echo",
                "args": [],
                "env": []
            }),
            serde_json::json!({
                "type": "http",
                "name": "swarm_artifacts",
                "headers": []
            }),
            serde_json::json!({
                "type": "http",
                "name": "swarm_artifacts",
                "url": "ftp://swarm.test/mcp",
                "headers": []
            }),
        ] {
            let error = session_mcp_servers(&serde_json::json!({"mcpServers": [entry.clone()]}))
                .unwrap_err();
            assert_eq!(error.code, -32602, "{entry} 必须被拒绝");
        }
    }

    #[test]
    fn swarm_artifacts_name_variants_and_empty_name_are_rejected() {
        for name in ["Swarm_artifacts", "SWARM_ARTIFACTS", "swarm_Artifacts", ""] {
            let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
                {"type":"http", "name": name, "url": "https://swarm.test/mcp", "headers": []}
            ]}))
            .unwrap_err();
            assert_eq!(error.code, -32602, "{name:?} 必须被拒绝");
        }
    }

    #[test]
    fn duplicate_swarm_artifacts_is_rejected() {
        let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name":"other", "url":"https://other.test/mcp", "headers":[]},
            {"type":"http", "name":"swarm_artifacts", "url":"https://a.test/mcp", "headers":[]},
            {"type":"http", "name":"swarm_artifacts", "url":"https://b.test/mcp", "headers":[]}
        ]}))
        .unwrap_err();
        assert_eq!(error.code, -32602);
        assert!(
            error
                .message
                .contains("Duplicate MCP server: swarm_artifacts"),
            "{}",
            error.message
        );
    }

    // ── Peri 扩展：`_meta["peri.openai.defer_loading"]` ──────────────────────

    #[test]
    fn defer_loading_meta_is_captured_for_http_and_stdio_servers() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "direct",
                "url": "https://direct.test/mcp",
                "headers": [],
                "_meta": {"peri.openai.defer_loading": false}
            },
            {
                "type": "stdio",
                "name": "deferred",
                "command": "/bin/echo",
                "args": [],
                "env": [],
                "_meta": {"peri.openai.defer_loading": true}
            },
            {
                "type": "http",
                "name": "absent",
                "url": "https://absent.test/mcp",
                "headers": []
            }
        ]}))
        .unwrap();
        assert_eq!(servers["direct"].defer_loading, Some(false));
        assert_eq!(servers["deferred"].defer_loading, Some(true));
        assert_eq!(
            servers["absent"].defer_loading, None,
            "缺省必须保持 deferred，不得被解释为 direct"
        );
    }

    #[test]
    fn non_boolean_defer_loading_meta_is_rejected_with_invalid_params() {
        for hint in [
            serde_json::json!(null),
            serde_json::json!("false"),
            serde_json::json!(0),
            serde_json::json!({"direct": true}),
        ] {
            let error = session_mcp_servers(&serde_json::json!({"mcpServers": [
                {
                    "type": "http",
                    "name": "im",
                    "url": "https://im.test/mcp",
                    "headers": [],
                    "_meta": {"peri.openai.defer_loading": hint}
                }
            ]}))
            .unwrap_err();
            assert_eq!(
                error.code, -32602,
                "defer_loading hint {hint} must be rejected, not ignored"
            );
        }
    }

    #[test]
    fn unrelated_meta_shape_does_not_enable_defer_loading() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "im",
                "url": "https://im.test/mcp",
                "headers": [],
                "_meta": {"peri.openai.extra": {"defer_loading": false}}
            }
        ]}))
        .unwrap();
        assert_eq!(
            servers["im"].defer_loading, None,
            "只有显式键是权威：extra 内的副本不参与解析"
        );
    }

    // ── 会话声明的 per-server 白名单：`_meta["peri.openai.allowed_tools"]` ─────

    fn allowed_tools_meta(
        value: serde_json::Value,
    ) -> Result<HashMap<String, McpServerConfig>, AcpError> {
        session_mcp_servers(&serde_json::json!({"mcpServers": [
            {
                "type": "http",
                "name": "alpha",
                "url": "https://alpha.test/mcp",
                "headers": [],
                "_meta": {"peri.openai.allowed_tools": value}
            }
        ]}))
    }

    #[test]
    fn allowed_tools_meta_is_parsed_for_every_supported_shape() {
        let cases = [
            (serde_json::json!(null), None),
            (serde_json::json!({}), None),
            (serde_json::json!({"read_only": false}), None),
            (serde_json::json!({"tool_names": null}), None),
            (serde_json::json!([]), Some(vec![])),
            (serde_json::json!(["lookup"]), Some(vec!["lookup"])),
            (
                serde_json::json!({"tool_names": ["lookup", "search"]}),
                Some(vec!["lookup", "search"]),
            ),
        ];
        for (value, expected) in cases {
            let servers = allowed_tools_meta(value.clone()).expect("shape must be accepted");
            let policy = servers["alpha"].allowed_tools.as_ref();
            match expected {
                None => assert!(policy.is_none(), "{value} must not narrow"),
                Some(names) => {
                    let policy = policy.unwrap_or_else(|| panic!("{value} must narrow"));
                    let declared: Vec<String> = policy
                        .declared_names()
                        .expect("narrowing policy")
                        .iter()
                        .cloned()
                        .collect();
                    assert_eq!(declared, names, "{value}");
                }
            }
            // 运行期策略不得出现在序列化（wire）视图里。
            let wire = serde_json::to_value(&servers["alpha"]).unwrap();
            assert!(wire.get("allowed_tools").is_none(), "{wire}");
        }
    }

    #[test]
    fn unsupported_allowed_tools_meta_is_rejected_not_ignored() {
        for hint in [
            serde_json::json!({"read_only": true}),
            serde_json::json!({"read_only": true, "tool_names": ["lookup"]}),
            serde_json::json!({"mode": "filter"}),
            serde_json::json!(["lookup", 1]),
            serde_json::json!([""]),
            serde_json::json!("lookup"),
        ] {
            let error = allowed_tools_meta(hint.clone()).unwrap_err();
            assert_eq!(error.code, -32602, "hint {hint} must be rejected");
        }
    }

    #[test]
    fn absent_allowed_tools_meta_keeps_the_server_unrestricted() {
        let servers = session_mcp_servers(&serde_json::json!({"mcpServers": [
            {"type":"http", "name":"alpha", "url":"https://alpha.test/mcp", "headers":[]}
        ]}))
        .unwrap();
        assert!(servers["alpha"].allowed_tools.is_none());
    }
}
