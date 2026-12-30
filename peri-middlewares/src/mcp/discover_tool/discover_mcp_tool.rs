use peri_acp_types::{builtin_mcp, meta_harness::ExecutionProfile};

use super::{
    async_trait, fmt, json, update_action, Arc, BaseTool, ClientStatus, ConfigSource, Debug,
    Formatter, McpAgentRegistry, McpClientPool, McpSkillRegistry, OAuthStatus, RwLock,
    SharedToolMap, SkillMetadata, SkillOrigin, Tool, ToolContext, Value, Weak,
};

pub(super) const TOOL_NAME: &str = "DiscoverMCP";

pub(super) const DEFAULT_MAX_RESULTS: usize = 5;

pub(super) const MAX_RESULTS_CAP: usize = 20;

// The fallback diagnostic snapshot can outlive the catalog. Apply the same
// inheritance rule there, including when a child has a parent's discovery tool.
fn discoverable_tool(source: Option<&ConfigSource>, name: &str, profile: ExecutionProfile) -> bool {
    let Some(ConfigSource::Builtin { instance }) = source else {
        return true;
    };
    builtin_mcp::capability_of_original_tool(name).is_some_and(|(cap, tool)| {
        (builtin_mcp::is_v5_server_name(instance) || instance == cap.legacy_instance)
            && tool.model_visible
            && cap.inherited_in(profile)
    })
}

fn discoverable_resource(uri: &str, profile: ExecutionProfile) -> bool {
    builtin_mcp::capability_of_resource_uri(uri).map_or(true, |cap| cap.inherited_in(profile))
}

/// MCP 域发现与刷新工具：`search/list/detail` 只读查询 MCP server/tool/resource/skill、
/// 查看服务器连接详情；`update` 按最新磁盘配置刷新当前会话的指定 server。
/// 不提供执行（工具走 ToolInvoke、资源走 mcp_read_resource、技能走 SkillTool）。
pub struct DiscoverMCPTool {
    pub(super) pool: Arc<McpClientPool>,
    pub(super) registry: Option<Arc<McpSkillRegistry>>,
    pub(super) agent_registry: Option<Arc<McpAgentRegistry>>,
    /// 会话 id：发现面按 ACP 连接归属过滤，`None` = 不过滤（print 模式）。
    pub(super) session_id: Option<String>,
    /// 当前会话目录；未发布时仅提供 pool 的诊断快照，不保证可执行。
    /// 弱引用避免目录包含 DiscoverMCP 时形成所有权环；槽由中间件持有。
    pub(super) catalog: Weak<RwLock<Option<SharedToolMap>>>,
}

impl Debug for DiscoverMCPTool {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DiscoverMCPTool")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl DiscoverMCPTool {
    #[must_use]
    pub fn new(pool: Arc<McpClientPool>, registry: Option<Arc<McpSkillRegistry>>) -> Self {
        Self {
            pool,
            registry,
            agent_registry: None,
            session_id: None,
            catalog: Weak::new(),
        }
    }

    /// 注入会话 id：其他会话声明的 ACP server 不出现在搜索 / 清单 / 详情面。
    #[must_use]
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    #[must_use]
    pub fn with_agent_registry(mut self, registry: Arc<McpAgentRegistry>) -> Self {
        self.agent_registry = Some(registry);
        self
    }

    pub(crate) fn with_catalog_slot(
        mut self,
        catalog: &Arc<RwLock<Option<SharedToolMap>>>,
    ) -> Self {
        self.catalog = Arc::downgrade(catalog);
        self
    }

    fn catalog_tools(&self, needle: Option<&str>, profile: ExecutionProfile) -> Option<Vec<Value>> {
        let slot = self.catalog.upgrade()?;
        let catalog = slot.read().clone()?;
        let tools = catalog.read();
        Some(
            tools
                .values()
                .filter_map(|tool| {
                    let server = tool.mcp_server_name()?;
                    if !tool.visible_to_model() {
                        return None;
                    }
                    let original_name = tool.mcp_tool_name()?;
                    if needle.is_some_and(|needle| {
                        ![tool.name(), original_name, tool.description()]
                            .iter()
                            .any(|text| text.to_lowercase().contains(needle))
                    }) {
                        return None;
                    }
                    let handle = self
                        .pool
                        .client_visible_to(server, self.session_id.as_deref());
                    if !discoverable_tool(
                        handle.as_ref().and_then(|h| h.source.as_ref()),
                        original_name,
                        profile,
                    ) {
                        return None;
                    }
                    let raw_tool = handle.as_ref().and_then(|handle| {
                        handle
                            .tools
                            .iter()
                            .find(|raw| raw.name.as_ref() == original_name)
                    });
                    let schema = raw_tool
                        .map(|raw| {
                            serde_json::to_value(raw).unwrap_or_else(|_| manual_tool_json(raw))
                        })
                        .unwrap_or_else(|| {
                            json!({
                                "name": original_name,
                                "description": tool.description(),
                                "inputSchema": tool.parameters(),
                            })
                        });
                    Some(json!({
                        "type": "tool",
                        "execution_name": tool.name(),
                        "original_name": original_name,
                        "server": server,
                        "direct": tool.is_direct(),
                        "tool": schema,
                    }))
                })
                .collect(),
        )
    }

    fn search(&self, params: &Value, profile: ExecutionProfile) -> Value {
        let Some(query) = params.get("query") else {
            return err_obj(-32602, "缺少 query 参数（string）");
        };
        let Some(query) = query.as_str() else {
            return err_obj(-32602, "query must be a string");
        };
        let max_results = match params.get("max_results") {
            None | Some(Value::Null) => DEFAULT_MAX_RESULTS,
            // 负数 / 浮点（as_u64 返回 None）不得静默归零——按参数错误契约返回。
            Some(Value::Number(n)) => match n.as_u64() {
                Some(v) => v as usize,
                None => return err_obj(-32602, "max_results must be a non-negative integer"),
            },
            Some(_) => return err_obj(-32602, "max_results 必须是整数"),
        }
        .min(MAX_RESULTS_CAP);
        let needle = query.to_lowercase();

        let mut results: Vec<Value> = Vec::new();

        // server：全部已配置/已连接服务器（名称匹配）
        {
            let iterated_pool = self
                .pool
                .all_server_infos_visible_to(self.session_id.as_deref());
            for info in iterated_pool {
                if info.name.to_lowercase().contains(&needle) {
                    results.push(json!({
                        "type": "server",
                        "name": info.name,
                        "transport_type": info.transport_type,
                        "status": status_str(&info.status),
                        "tool_count": info.tool_count,
                        "resource_count": info.resource_count,
                        "oauth_status": oauth_status_str(&info.oauth_status),
                        "url": info.url,
                    }));
                }
            }
        }

        let catalog_tools = self.catalog_tools(Some(&needle), profile);
        if let Some(tools) = &catalog_tools {
            results.extend(tools.iter().cloned());
        }

        // 无目录槽时保留原始工具快照，仅供诊断，不是可执行目录。
        // resource 始终来自已连接 server 的缓存快照。
        {
            let iterated_pool = self.pool.clients_visible_to(self.session_id.as_deref());
            for handle in iterated_pool {
                {
                    // 无目录槽时的回退只服务诊断；仍必须服从会话白名单：
                    // 被排除的工具名不得经 `mcp/search` 泄露给模型。
                    let allowlist = self.pool.server_tool_allowlist(&handle.name);
                    let uncatalogued_tools = handle.tools.iter().filter(|tool| {
                        catalog_tools.is_none()
                            && discoverable_tool(handle.source.as_ref(), &tool.name, profile)
                            && allowlist
                                .as_ref()
                                .is_none_or(|policy| policy.admits(tool.name.as_ref()))
                    });
                    for tool in uncatalogued_tools {
                        let name_hit = tool.name.to_lowercase().contains(&needle);
                        let desc_hit = tool
                            .description
                            .as_ref()
                            .map(|d| d.to_lowercase().contains(&needle))
                            .unwrap_or(false);
                        if name_hit || desc_hit {
                            let tool_value = serde_json::to_value(tool)
                                .unwrap_or_else(|_| manual_tool_json(tool));
                            results.push(json!({
                                "type": "tool",
                                "server": handle.name,
                                "tool": tool_value,
                            }));
                        }
                    }
                }
                for resource in &handle.resources {
                    if discoverable_resource(&resource.uri, profile)
                        && resource.uri.to_lowercase().contains(&needle)
                    {
                        results.push(json!({
                            "type": "resource",
                            "server": handle.name,
                            "uri": resource.uri,
                        }));
                    }
                }
            }
        }

        // skill：远端注册表（名称/描述匹配）
        if let Some(registry) = &self.registry {
            for skill in registry.all_skills() {
                let name_hit = skill.name.to_lowercase().contains(&needle);
                let desc_hit = skill.description.to_lowercase().contains(&needle);
                if name_hit || desc_hit {
                    results.push(json!({
                        "type": "skill",
                        "server": skill_server_of(&skill),
                        "name": skill.name,
                        "description": skill.description,
                    }));
                }
            }
        }

        if let Some(registry) = &self.agent_registry {
            for agent in registry.entries() {
                if agent.name.to_lowercase().contains(&needle)
                    || agent.description.to_lowercase().contains(&needle)
                {
                    results.push(json!({
                        "type": "agent",
                        "server": agent.origin,
                        "id": agent.id,
                        "name": agent.name,
                        "description": agent.description,
                        "uri": agent.uri,
                    }));
                }
            }
        }

        // 确定性（ARC-SERIAL-001）：结果来源含 HashMap / 快照迭代，顺序不定——
        // 统一构造排序键消除同 type 并列的跨运行抖动后再截断：
        // tool 条目 (type, server, tool.name)、resource 条目 (type, server, uri)、
        // server/skill 条目 (type, name)。
        results.sort_by_key(sort_key);
        results.truncate(max_results);
        Value::Array(results)
    }

    fn list(&self, params: &Value, profile: ExecutionProfile) -> Value {
        let Some(server) = params.get("server").and_then(Value::as_str) else {
            return err_obj(-32602, "缺少 server 参数（string）");
        };
        let Some(handle) = self
            .pool
            .client_visible_to(server, self.session_id.as_deref())
        else {
            return err_obj(-32000, format!("MCP 服务器 \"{server}\" 不存在"));
        };
        if !matches!(&handle.status, ClientStatus::Connected) {
            return err_obj(
                -32000,
                format!("MCP 服务器 \"{server}\" 未连接 (状态: {:?})", handle.status),
            );
        }
        let domain = match params.get("domain") {
            None | Some(Value::Null) => None,
            Some(Value::String(d)) => Some(d.as_str()),
            Some(_) => return err_obj(-32602, "domain 必须是字符串"),
        };

        let tools: Vec<Value> = match self.catalog_tools(None, profile) {
            Some(entries) => entries
                .into_iter()
                .filter(|entry| entry["server"] == server)
                .collect(),
            None => handle
                .tools
                .iter()
                .filter(|tool| {
                    // 诊断回退同样服从会话白名单（目录分支已天然过滤）。
                    discoverable_tool(handle.source.as_ref(), &tool.name, profile)
                        && self
                            .pool
                            .server_tool_allowlist(server)
                            .is_none_or(|policy| policy.admits(tool.name.as_ref()))
                })
                .map(|t| Value::String(t.name.to_string()))
                .collect(),
        };
        let resources: Vec<String> = handle
            .resources
            .iter()
            .filter(|r| discoverable_resource(&r.uri, profile))
            .map(|r| r.uri.clone())
            .collect();
        let skills: Vec<String> = self.skill_names_of(server);
        let agents: Vec<String> = self
            .agent_registry
            .as_ref()
            .map(|registry| {
                registry
                    .entries()
                    .into_iter()
                    .filter(|entry| entry.origin == server)
                    .map(|entry| entry.id)
                    .collect()
            })
            .unwrap_or_default();

        match domain {
            None => json!({
                "server": server,
                "tools": tools,
                "resources": resources,
                "skills": skills,
                "agents": agents,
            }),
            Some("tools") => Value::Array(tools),
            Some("resources") => Value::Array(resources.into_iter().map(Value::String).collect()),
            Some("skills") => Value::Array(skills.into_iter().map(Value::String).collect()),
            Some("agents") => Value::Array(agents.into_iter().map(Value::String).collect()),
            Some(other) => err_obj(
                -32602,
                format!("未知 domain: {other}（tools/resources/skills/agents）"),
            ),
        }
    }

    pub(super) fn detail(&self, params: &Value) -> Value {
        let Some(server) = params.get("server").and_then(Value::as_str) else {
            return err_obj(-32602, "缺少 server 参数（string）");
        };
        let Some(handle) = self
            .pool
            .client_visible_to(server, self.session_id.as_deref())
        else {
            return err_obj(-32000, format!("MCP 服务器 \"{server}\" 不存在"));
        };
        // detail 只服务已连接 server（spec 错误表：已配置但未连接 → -32000）
        if !matches!(&handle.status, ClientStatus::Connected) {
            return err_obj(
                -32000,
                format!("MCP 服务器 \"{server}\" 未连接 (状态: {:?})", handle.status),
            );
        }

        let mut obj = json!({
            "server": server,
            "status": status_str(&handle.status),
            "oauth_status": oauth_status_str(&handle.oauth_status),
            "source": handle.source.as_ref().map(config_source_str),
            "url": handle.url,
            "tool_count": handle.tools.len(),
            "resource_count": handle.resources.len(),
            "skill_count": self.skill_names_of(server).len(),
        });

        if let Some(peer) = &handle.peer {
            if let Some(info) = peer.peer_info() {
                obj["protocol_version"] =
                    serde_json::to_value(&info.protocol_version).unwrap_or(Value::Null);
                obj["capabilities"] =
                    serde_json::to_value(&info.capabilities).unwrap_or(Value::Null);
            }
        }

        obj
    }

    pub(super) fn skill_names_of(&self, server: &str) -> Vec<String> {
        self.registry
            .as_ref()
            .map(|reg| reg.skills_of(server).into_iter().map(|s| s.name).collect())
            .unwrap_or_default()
    }
}

/// JSON-RPC 风格错误对象（无 id）。
pub(super) fn err_obj(code: i64, message: impl Into<String>) -> Value {
    json!({ "error": { "code": code, "message": message.into() } })
}

/// 统一排序键：tool 条目用 (type, server, tool.name)、resource 条目用
/// (type, server, uri)、server/skill 条目用 (type, name)。用 JSON 值字段拼
/// 键，消除同 type 多条目时 HashMap 迭代顺序带来的跨运行抖动
/// （ARC-SERIAL-001），保证截断子集确定。
pub(super) fn sort_key(v: &Value) -> (String, String, String) {
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match ty.as_str() {
        "tool" => (
            ty,
            v.get("server")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            v.get("tool")
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        "resource" => (
            ty,
            v.get("server")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            v.get("uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        _ => (
            ty,
            String::new(),
            v.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
    }
}

pub(super) fn status_str(status: &ClientStatus) -> &'static str {
    match status {
        ClientStatus::Connected => "connected",
        ClientStatus::Failed(_) => "failed",
        ClientStatus::Disconnected => "disconnected",
        ClientStatus::Disabled => "disabled",
        ClientStatus::Skipped(_) => "skipped",
        ClientStatus::Uninitialized => "uninitialized",
    }
}

pub(super) fn oauth_status_str(status: &OAuthStatus) -> &'static str {
    match status {
        OAuthStatus::None => "none",
        OAuthStatus::Authorized => "authorized",
        OAuthStatus::NeedsAuthorization => "needs_authorization",
    }
}

pub(super) fn config_source_str(source: &ConfigSource) -> &'static str {
    match source {
        ConfigSource::Project(_) => "project",
        ConfigSource::Global(_) => "global",
        ConfigSource::Plugin => "plugin",
        ConfigSource::WorkspaceRemote => "workspace_remote",
        ConfigSource::Acp => "acp",
        ConfigSource::Builtin { .. } => "builtin",
    }
}

/// rmcp Tool 序列化失败的兜底（按字段手工构造，input_schema 完整带上）。
pub(super) fn manual_tool_json(tool: &Tool) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description.as_deref(),
        "input_schema": tool.input_schema.as_ref().clone(),
    })
}

/// skill 所属 server：优先 origin，退化从 `mcp__<server>__<skill>` 全名解析。
pub(super) fn skill_server_of(skill: &SkillMetadata) -> String {
    if let Some(SkillOrigin::Mcp { server, .. }) = &skill.origin {
        return server.clone();
    }
    skill
        .name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__").map(|(s, _)| s.to_string()))
        .unwrap_or_default()
}

#[async_trait]
impl BaseTool for DiscoverMCPTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "MCP 域发现与刷新工具（JSON-RPC 风格，method ∈ search/list/detail/update）：\
         search/list/detail 只读：search 搜索 MCP server/tool/resource/skill/agent，\
         max_results 默认 5、最多 20；list 列出指定服务器四域清单（tools/resources/skills/agents）；\
         detail 查看服务器连接状态/协议版本/capabilities/OAuth。update 只刷新当前会话\
         配置支持的 server（params.server，按最新磁盘配置重启或启动；仅影响当前会话，\
         失败保持失败态、修正后可重试；子会话不可用）。会话目录的 search/list 工具条目\
         包含 execution_name、original_name、server、direct 和保留完整 JSON Schema 的 tool；\
         隐藏工具不会出现。direct 工具按 execution_name 直接调用，deferred 工具经\
         ToolSearch 发现后用 ToolInvoke 调用；本工具自身为 deferred 工具。\
         未装配目录时返回原始诊断快照，不保证名称可执行。\
         search/list/detail 不执行调用；资源读取走 mcp_read_resource，技能加载走 SkillTool。"
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "method": { "type": "string", "enum": ["search"] },
                        "params": {
                            "type": "object",
                            "properties": {
                                "query": { "type": "string" },
                                "max_results": { "type": "integer", "minimum": 0, "maximum": 20, "default": 5 }
                            },
                            "required": ["query"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["method", "params"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "method": { "type": "string", "enum": ["list"] },
                        "params": {
                            "type": "object",
                            "properties": {
                                "server": { "type": "string" },
                                "domain": { "type": "string", "enum": ["tools", "resources", "skills", "agents"] }
                            },
                            "required": ["server"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["method", "params"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "method": { "type": "string", "enum": ["detail"] },
                        "params": {
                            "type": "object",
                            "properties": { "server": { "type": "string" } },
                            "required": ["server"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["method", "params"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "method": { "type": "string", "enum": ["update"] },
                        "params": {
                            "type": "object",
                            "properties": { "server": { "type": "string" } },
                            "required": ["server"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["method", "params"],
                    "additionalProperties": false
                }
            ]
        })
    }

    fn namespace(&self) -> Option<&str> {
        Some("meta")
    }

    // is_direct 不覆写（默认 false = deferred）；timeout 用默认。

    async fn invoke(
        &self,
        input: Value,
        ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        // 错误也走 Ok 返回错误对象（不 Err）——JSON-RPC 错误契约。
        let Some(method) = input.get("method").and_then(Value::as_str) else {
            return Ok(
                err_obj(-32602, "缺少 method 参数（search/list/detail/update）").to_string(),
            );
        };
        let params = match input.get("params") {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(obj @ Value::Object(_)) => obj.clone(),
            Some(_) if method == "update" => {
                return Ok(update_action::invalid_request("params 必须是对象").to_string());
            }
            Some(_) => return Ok(err_obj(-32602, "params 必须是对象").to_string()),
        };

        let profile = if self.session_id == ctx.session_id {
            ExecutionProfile::Main
        } else {
            ExecutionProfile::Child
        };
        let result = match method {
            "search" => self.search(&params, profile),
            "list" => self.list(&params, profile),
            "detail" => self.detail(&params),
            "update" => update_action::handle(self, &params, &ctx, profile).await,
            other => err_obj(-32601, format!("未知 method: {other}")),
        };
        Ok(result.to_string())
    }
}
