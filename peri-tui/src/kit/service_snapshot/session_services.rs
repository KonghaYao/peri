//! 会话服务协调器：查询 Plugin、MCP 和 Cron，并隔离各服务的本次错误。
//!
//! 同一 session-generation 保留 last-good；代次变化由 reset_services 清理缓存。
//! 无可查询会话时只允许带启动提示的静态 hooks/plugins，不直接发布任何 atom。
//!
//! 每个来源的失败只写回自己的字段：`plugin/list` 失败不证明 `cron/list` 失败，
//! 反之亦然。Cron 另有读取阶段——空列表只有在成功快照里才表示「零项」。

use serde::Deserialize;
use serde_json::json;

use crate::acp_client::AcpTuiClient;

pub(super) struct SessionServices {
    pub hooks: Vec<HookSummary>,
    pub plugins: Vec<PluginSummary>,
    pub mcp_servers: Vec<McpServerSummary>,
    pub mcp: McpStatusSnapshot,
    pub cron: CronObservation,
}

/// Cron 计划快照的本来源观察值。
///
/// `jobs` 只在同一实例内保留：作用域变化（会话、客户端代次、前端重置）会整体
/// 重建本结构，上一实例的列表不会成为新实例的 last-good。
pub(super) struct CronObservation {
    pub phase: CronProjectionPhase,
    pub jobs: Vec<CronJobSummary>,
    pub error: Option<String>,
}

impl Default for CronObservation {
    fn default() -> Self {
        Self {
            phase: CronProjectionPhase::Unavailable,
            jobs: Vec::new(),
            error: None,
        }
    }
}

impl Default for SessionServices {
    fn default() -> Self {
        Self {
            hooks: Vec::new(),
            plugins: Vec::new(),
            mcp_servers: Vec::new(),
            mcp: McpStatusSnapshot {
                init_phase: McpInitPhase::Failed,
                ..Default::default()
            },
            cron: CronObservation::default(),
        }
    }
}

pub(super) struct ServiceObservation {
    pub hooks: Vec<HookSummary>,
    pub plugins: Vec<PluginSummary>,
    /// 会话不可用（启动、无客户端或切换中）——服务级状态，不属于任何单一来源。
    pub error: Option<String>,
    /// `plugin/list` 本来源失败。
    pub plugin_error: Option<String>,
    /// `mcp/list` 本来源失败。
    pub mcp_error: Option<String>,
}

/// 单次采样里各查询来源的失败摘要。
#[derive(Default)]
pub(super) struct SourceErrors {
    pub plugin: Option<String>,
    pub mcp: Option<String>,
}

impl SessionServices {
    pub(super) async fn refresh(
        &mut self,
        source: &super::SnapshotSource,
        session_id: &str,
        identity: Option<&(String, u64)>,
    ) -> ServiceObservation {
        if let Some(client) = &source.client
            && !session_id.is_empty()
            && identity.is_some_and(|owner| owner.0 == session_id)
        {
            // 本实例首次进入可查询状态：先标 Loading，空列表不能顶替「读取中」。
            if self.cron.phase == CronProjectionPhase::Unavailable {
                self.cron.phase = CronProjectionPhase::Loading;
                self.cron.error = None;
            }
            let errors = query(client, session_id, self).await;
            return ServiceObservation {
                hooks: self.hooks.clone(),
                plugins: self.plugins.clone(),
                error: None,
                plugin_error: errors.plugin,
                mcp_error: errors.mcp,
            };
        }
        *self = Self::default();
        let error = Some(crate::i18n::tr(if session_id.is_empty() {
            "service-projection-startup"
        } else if source.client.is_none() {
            "service-projection-no-client"
        } else {
            "service-projection-session-unavailable"
        }));
        let (hooks, plugins) = if session_id.is_empty() {
            (source.hooks.clone(), source.plugins.clone())
        } else {
            (Vec::new(), Vec::new())
        };
        ServiceObservation {
            hooks,
            plugins,
            error,
            plugin_error: None,
            mcp_error: None,
        }
    }
}

#[derive(Deserialize)]
struct Plugins {
    hooks: Vec<HookSummary>,
    plugins: Vec<PluginSummary>,
}

#[derive(Deserialize)]
struct McpServers {
    servers: Vec<McpServer>,
}

#[derive(Deserialize)]
struct CronJobs {
    jobs: Vec<peri_acp_types::cron::CronTaskInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpServer {
    name: String,
    transport: String,
    connection_status: String,
    oauth_status: String,
    tools_count: usize,
    #[serde(default)]
    control: crate::kit::atoms::McpControlSummary,
    /// 工具有界投影；旧 host 不返回时为空（计数仍由 toolsCount 承载）。
    #[serde(default)]
    tools: Vec<McpToolWire>,
    /// 资源有界投影；旧 host 不返回时为空。
    #[serde(default)]
    resources: Vec<McpResourceWire>,
    /// 资源全量计数；旧 host 缺省为 0。
    #[serde(default)]
    resources_count: usize,
    /// 订阅配置；旧 host 不返回时为 None。
    #[serde(default)]
    subscriptions: Option<McpSubscriptionsWire>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    connected_at: Option<String>,
    #[serde(default)]
    protocol_version: Option<String>,
    /// failed 状态的一行安全失败摘要（`mcp/list` 有界投影）；详情视图展示。
    #[serde(default)]
    error_summary: Option<String>,
    /// 服务器 URL（HTTP 传输）；详情视图展示。
    #[serde(default)]
    url: Option<String>,
    /// Registry 受管安装摘要；手写项缺省为 None。
    #[serde(default)]
    registry: Option<crate::kit::atoms::McpRegistrySummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpToolWire {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpResourceWire {
    uri: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpSubscriptionsWire {
    #[serde(default)]
    resources: Vec<String>,
    #[serde(default)]
    tools_list_changed: bool,
    #[serde(default)]
    prompts_list_changed: bool,
    #[serde(default)]
    resources_list_changed: bool,
}

pub(super) async fn query(
    client: &AcpTuiClient,
    session_id: &str,
    result: &mut SessionServices,
) -> SourceErrors {
    let params = json!({"sessionId":session_id});
    let (plugins, mcp, cron) = tokio::join!(
        request(client, "plugin/list", params.clone()),
        request(client, "mcp/list", params.clone()),
        request(client, "cron/list", params),
    );
    let mut errors = SourceErrors::default();
    match plugins.and_then(|value| {
        serde_json::from_value::<Plugins>(value)
            .map_err(|error| peri_acp::transport::types::AcpError::new(-32603, error.to_string()))
    }) {
        Ok(plugins) => {
            result.plugins = plugins.plugins;
            result.hooks = plugins
                .hooks
                .into_iter()
                .map(|mut hook| {
                    hook.event.make_ascii_lowercase();
                    hook
                })
                .collect();
        }
        Err(error) => errors.plugin = Some(format!("plugin/list: {error}")),
    }
    match mcp.and_then(|value| decode_mcp(value, client.supports_mcp_control())) {
        Ok((mcp, servers)) => {
            result.mcp = mcp;
            result.mcp_servers = servers;
        }
        Err(error) => {
            result.mcp.init_phase = McpInitPhase::Failed;
            errors.mcp = Some(format!("mcp/list: {error}"));
        }
    }
    match cron.and_then(decode_cron) {
        Ok(jobs) => {
            result.cron.jobs = jobs;
            result.cron.phase = CronProjectionPhase::Ready;
            result.cron.error = None;
        }
        Err(error) => {
            // 同一实例内的暂时失败保留上次成功值并要求标记过期；从未成功过则是失败。
            result.cron.phase = if result.cron.has_success_value() {
                CronProjectionPhase::Stale
            } else {
                CronProjectionPhase::Failed
            };
            result.cron.error = Some(format!("cron/list: {error}"));
        }
    }
    if errors.plugin.is_some() || errors.mcp.is_some() {
        tracing::warn!(
            session_id,
            plugin = ?errors.plugin,
            mcp = ?errors.mcp,
            "session service projection source failed; other sources keep their own values"
        );
    }
    errors
}

/// 周期采样失败时，优先采用同作用域最近一次可读发布值。
///
/// 按需重读（`refresh_cron_projection`）写到 atom 的列表（成功为 `Ready`，
/// 失败但保留只读值为 `Stale`）可能比周期采样缓存更新；若直接按旧缓存发布
/// 「过期只读值」，界面会回退到更旧的列表。可读发布值不早于周期缓存，采用它
/// 并保持/降级为 `Stale`。
pub(super) fn merge_published_cron(
    observation: &mut CronObservation,
    published: &crate::kit::atoms::CronProjection,
    published_jobs: &[CronJobSummary],
    session_id: &str,
    bridge_reset: u64,
) {
    if observation.phase == CronProjectionPhase::Ready {
        return;
    }
    if !published.has_readable_jobs() || !published.matches_scope(session_id, bridge_reset) {
        return;
    }
    observation.jobs = published_jobs.to_vec();
    observation.phase = CronProjectionPhase::Stale;
}

impl CronObservation {
    /// 本次失败前是否已有同一实例的成功列表（决定保留只读值还是直接报失败）。
    fn has_success_value(&self) -> bool {
        matches!(
            self.phase,
            CronProjectionPhase::Ready | CronProjectionPhase::Stale
        )
    }
}

/// 解码 `cron/list` 的计划列表；采样与按需重读共用同一份投影。
pub(super) fn decode_cron(
    value: serde_json::Value,
) -> Result<Vec<CronJobSummary>, peri_acp::transport::types::AcpError> {
    let jobs = serde_json::from_value::<CronJobs>(value)
        .map_err(|error| peri_acp::transport::types::AcpError::new(-32603, error.to_string()))?;
    Ok(jobs
        .jobs
        .into_iter()
        .map(|job| CronJobSummary {
            id: job.id,
            expression: job.expression,
            prompt: job.prompt,
            enabled: job.enabled,
            next_fire: job.next_fire,
        })
        .collect())
}

pub(super) fn decode_mcp(
    value: serde_json::Value,
    control_supported: bool,
) -> Result<(McpStatusSnapshot, Vec<McpServerSummary>), peri_acp::transport::types::AcpError> {
    let servers = serde_json::from_value::<McpServers>(value)
        .map_err(|error| peri_acp::transport::types::AcpError::new(-32603, error.to_string()))?;

    let mcp = McpStatusSnapshot {
        total: servers.servers.len(),
        connected: servers
            .servers
            .iter()
            .filter(|server| server.connection_status == "connected")
            .count(),
        init_phase: McpInitPhase::Ready,
    };
    let mcp_servers = servers
        .servers
        .into_iter()
        .map(|server| McpServerSummary {
            control: if control_supported {
                server.control
            } else {
                crate::kit::atoms::McpControlSummary {
                    unavailable_reason: Some("capability_not_negotiated".into()),
                    ..Default::default()
                }
            },
            name: server.name,
            version: server.version,
            connected_at: server.connected_at,
            protocol_version: server.protocol_version,
            transport: server.transport,
            status: server.connection_status,
            needs_auth: server.oauth_status == "needs_authorization",
            tools_count: server.tools_count,
            tools: server
                .tools
                .into_iter()
                .map(|tool| crate::kit::atoms::McpToolSummary {
                    name: tool.name,
                    description: tool.description,
                })
                .collect(),
            resources: server
                .resources
                .into_iter()
                .map(|resource| crate::kit::atoms::McpResourceSummary {
                    uri: resource.uri,
                    name: resource.name,
                    description: resource.description,
                })
                .collect(),
            resources_count: server.resources_count,
            subscriptions: server.subscriptions.map(|subscriptions| {
                crate::kit::atoms::McpSubscriptionsSummary {
                    resources: subscriptions.resources,
                    tools_list_changed: subscriptions.tools_list_changed,
                    prompts_list_changed: subscriptions.prompts_list_changed,
                    resources_list_changed: subscriptions.resources_list_changed,
                }
            }),
            error_summary: server.error_summary,
            url: server.url,
            registry: server.registry,
            ..McpServerSummary::default()
        })
        .collect();
    Ok((mcp, mcp_servers))
}

async fn request(
    client: &AcpTuiClient,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, peri_acp::transport::types::AcpError> {
    peri_time::timeout(
        std::time::Duration::from_secs(10),
        client.send_raw_request(method, params),
    )
    .await
    .map_err(|_| {
        peri_acp::transport::types::AcpError::new(-32603, "service projection request timed out")
    })?
}

#[cfg(test)]
#[path = "session_services_test.rs"]
mod tests;

use crate::kit::atoms::CronJobSummary;

use crate::kit::atoms::CronProjectionPhase;

use crate::kit::atoms::HookSummary;

use crate::kit::atoms::McpInitPhase;

use crate::kit::atoms::McpServerSummary;

use crate::kit::atoms::McpStatusSnapshot;

use crate::kit::atoms::PluginSummary;
