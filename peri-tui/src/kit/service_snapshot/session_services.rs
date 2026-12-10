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
    /// 宿主明确回答「本会话没有 Cron 能力」（JSON-RPC `-32601`）。
    ///
    /// 这是稳定的能力事实，不是暂时失败：同一实例内不再重发 `cron/list`，也不再
    /// 提供重试入口；实例重建（切会话、重连、前端重置）后重新判定。
    pub capability_unsupported: bool,
}

impl Default for CronObservation {
    fn default() -> Self {
        Self {
            phase: CronProjectionPhase::Unavailable,
            jobs: Vec::new(),
            error: None,
            capability_unsupported: false,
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

/// 已确认「本会话实例没有 Cron 能力」的事实。
///
/// 按需重读与周期采样是两条独立路径：重读收到 `-32601` 后若只改已发布 atom，
/// 周期采样仍会重发 `cron/list`，下一次超时又会把「不可用」翻成「读取失败」。
/// 事实按 ACP 稳定会话实例记录：实例变化后不再匹配，会话边界同步清除。
///
/// 记录同时带上「观察它的查询发起时的起始序号」：它只在写下这条否决的批次通过
/// 发布门时才存在，因此已发布序号必然 ≥ 它。之后只有起始序号不小于它的**成功**
/// 结果才能清除；更早发起的成功根本过不了发布门。
static CRON_CAPABILITY_DENIED: std::sync::Mutex<Option<CapabilityDenial>> =
    std::sync::Mutex::new(None);

/// 一条能力否定记录：来源实例与观察时的 Cron 查询起始序号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CapabilityDenial {
    session_id: String,
    generation: u64,
    bridge_reset: u64,
    /// 记录该事实的查询开始时领取的起始序号。
    query_seq: u64,
}

pub(super) fn mark_cron_capability_denied(
    identity: &(String, u64),
    bridge_reset: u64,
    query_seq: u64,
) {
    *CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(CapabilityDenial {
        session_id: identity.0.clone(),
        generation: identity.1,
        bridge_reset,
        query_seq,
    });
}

/// 无条件清除：只用于会话边界（整条事实都属于上一实例）。
pub(crate) fn clear_cron_capability_denied() {
    *CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// 用一次成功观察清除记录：只有记录不比这次观察更新时才清除。
///
/// `query_seq` 是该成功查询开始时的起始序号。检查与清除在同一次加锁内完成，
/// 与 [`mark_cron_capability_denied`] 互斥——期间刚写入的更新记录不会被旧成功清掉。
/// 返回是否真的清除了记录。
pub(crate) fn clear_cron_capability_denied_up_to(query_seq: u64) -> bool {
    let mut denied = CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match denied.as_ref() {
        Some(record) if record.query_seq > query_seq => false,
        Some(_) => {
            *denied = None;
            true
        }
        None => true,
    }
}

pub(super) fn cron_capability_denied(identity: &(String, u64), bridge_reset: u64) -> bool {
    CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|record| {
            record.session_id == identity.0
                && record.generation == identity.1
                && record.bridge_reset == bridge_reset
        })
}

/// 测试夹具的原始能力事实快照（恢复用，不参与生产逻辑）。
#[cfg(test)]
pub(super) fn snapshot_cron_capability_denied() -> Option<CapabilityDenial> {
    CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 恢复 [`snapshot_cron_capability_denied`] 取得的记录。
#[cfg(test)]
pub(super) fn restore_cron_capability_denied(record: Option<CapabilityDenial>) {
    *CRON_CAPABILITY_DENIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = record;
}

impl SessionServices {
    pub(super) async fn refresh(
        &mut self,
        source: &super::SnapshotSource,
        session_id: &str,
        identity: Option<&(String, u64)>,
        bridge_reset: u64,
    ) -> ServiceObservation {
        if let Some(client) = &source.client
            && !session_id.is_empty()
            && let Some(identity) = identity
            && identity.0 == session_id
        {
            if cron_capability_denied(identity, bridge_reset) {
                // 另一条读取路径已确认能力关闭：本实例不再重发查询，也不把
                // 「不可用」降级成「读取失败」。
                self.cron.phase = CronProjectionPhase::Unavailable;
                self.cron.jobs.clear();
                self.cron.error = None;
                self.cron.capability_unsupported = true;
            } else if self.cron.phase == CronProjectionPhase::Unavailable
                && !self.cron.capability_unsupported
            {
                // 本实例首次进入可查询状态：先标 Loading，空列表不能顶替「读取中」。
                // 已判定的能力缺失不再回到 Loading——它不表示「这次正在读」。
                self.cron.phase = CronProjectionPhase::Loading;
                self.cron.error = None;
            }
            let errors = query(client, session_id, self).await;
            // 能力事实的清除不在这里做：本批可能随后被提交门拒绝，而「更新时间」
            // 只能由发布决定（`commit_projection` 在成功批次通过门后按本批起始序号清除）。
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

/// 宿主在会话没有装配 Cron 能力时返回的 JSON-RPC「方法不存在」码。
///
/// `cron/list` 的错误码只来自宿主准入检查（`session cron capability unsupported`），
/// 因此在这里表示「本会话没有 Cron」，而不是读取失败。
pub(super) const CRON_CAPABILITY_UNSUPPORTED: i64 = -32601;

/// 错误是否表示「Cron 能力关闭/失权」。
#[must_use]
pub(super) fn cron_capability_unsupported(error: &peri_acp::transport::types::AcpError) -> bool {
    error.code == CRON_CAPABILITY_UNSUPPORTED
}

pub(super) async fn query(
    client: &AcpTuiClient,
    session_id: &str,
    result: &mut SessionServices,
) -> SourceErrors {
    let params = json!({"sessionId":session_id});
    let cron_enabled = !result.cron.capability_unsupported;
    let (plugins, mcp, cron) = tokio::join!(
        request(client, "plugin/list", params.clone()),
        request(client, "mcp/list", params.clone()),
        async {
            if cron_enabled {
                Some(request(client, "cron/list", params).await)
            } else {
                None
            }
        },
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
    // 能力关闭后不再发起本来源查询；缺失的响应不等于空快照。
    if let Some(cron) = cron {
        match cron.and_then(decode_cron) {
            Ok(jobs) => {
                result.cron.jobs = jobs;
                result.cron.phase = CronProjectionPhase::Ready;
                result.cron.error = None;
                result.cron.capability_unsupported = false;
            }
            Err(error) if cron_capability_unsupported(&error) => {
                // 能力关闭/失权：撤下旧值与操作，进入「不可用」而不是「读取失败」；
                // 同一实例内不再重发查询，也不显示重试。
                result.cron.phase = CronProjectionPhase::Unavailable;
                result.cron.jobs.clear();
                result.cron.error = None;
                result.cron.capability_unsupported = true;
                tracing::debug!(
                    session_id,
                    "cron capability unsupported for this session; projection withdrawn"
                );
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
/// 采用方向是单向的：
/// - 本批失败可采用最近的可读发布列表，但必须标为 `Stale` 并带**本批**原因；
/// - `Unavailable`（没有可查询实例）与 `Loading` 观察值不参与合并，避免产出
///   「过期但没有失败原因」的状态。
///
/// 更早开始的周期批不会走到可发布状态：提交门按修订号整批拒绝它。能通过门的
/// 失败批至少与最近一次重读同样新，因此它必须把视图标为过期并报告本次失败，
/// 而不是沿用重读的 `Ready` 把失败藏起来。
pub(super) fn merge_published_cron(
    observation: &mut CronObservation,
    published: &crate::kit::atoms::CronProjection,
    published_jobs: &[CronJobSummary],
    session_id: &str,
    bridge_reset: u64,
) {
    use crate::kit::atoms::CronProjectionPhase as Phase;

    if observation.phase == Phase::Ready {
        return;
    }
    // 不可用/加载中没有失败可合并；只有失败与过期需要采纳发布值。
    if !matches!(observation.phase, Phase::Stale | Phase::Failed) {
        return;
    }
    if !published.matches_scope(session_id, bridge_reset) {
        return;
    }
    if published.has_readable_jobs() {
        // 本批失败更新：采用最近的可读列表，但必须带本批原因并标为过期。
        observation.jobs = published_jobs.to_vec();
        observation.phase = Phase::Stale;
        observation.error = observation
            .error
            .clone()
            .or_else(|| published.error.clone())
            .or_else(stale_reason);
    }
}

/// 过期只读值的固定说明：`Stale` 必须带原因，不能渲染成空的「读取失败：」。
fn stale_reason() -> Option<String> {
    Some(format!(
        "cron/list: {}",
        crate::i18n::tr("bg-task-cron-stale-reason")
    ))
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
