//! 连接状态写入、面板快照与初始化/运行中通知投影。

use super::{ClientStatus, McpClientHandle, McpClientPool, OAuthStatus, ServerInfo};
use peri_acp_types::plugin::ConfigSource;
use peri_acp_types::ports::{McpResourceInfo, McpToolInfo};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 传输形态三分类（IF-D11）：builtin 身份来自运行时标记 `source`，其余保持既有推断。
///
/// 三处调用点（`server_infos` / `all_server_infos` 的 handle 行与 config-only 行）共用
/// 本 helper：`Builtin → "builtin"`；非 builtin 时 `url.is_some() → "http"`，否则
/// `"stdio"`——非 builtin 分支与引入本 helper 前**逐位一致**
/// （`tests/mcp_isolation_contract.rs` 的 `"stdio"` 断言不因本改动变化）。
fn transport_type_of(source: Option<&ConfigSource>, url: Option<&str>) -> &'static str {
    match source {
        Some(ConfigSource::Builtin { .. }) => "builtin",
        _ => {
            if url.is_some() {
                "http"
            } else {
                "stdio"
            }
        }
    }
}

pub(super) fn mcp_status_label(status: &ClientStatus) -> &'static str {
    match status {
        ClientStatus::Connected => "connected",
        ClientStatus::Failed(_) => "failed",
        ClientStatus::Disconnected => "disconnected",
        ClientStatus::Disabled => "disabled",
        ClientStatus::Skipped(_) => "skipped",
        ClientStatus::Uninitialized => "uninitialized",
    }
}

pub(super) fn mcp_error_summary(status: &ClientStatus) -> Option<String> {
    let reason = match status {
        ClientStatus::Failed(reason) | ClientStatus::Skipped(reason) => reason.as_str(),
        _ => return None,
    };
    let summary = reason.trim();
    let summary: String = summary.chars().take(160).collect();
    (!summary.is_empty()).then_some(summary)
}

/// 句柄工具 → 面板投影；条目/文本上限在 ACP 端口投影侧统一执行。
fn handle_tool_projection(handle: &McpClientHandle) -> Vec<McpToolInfo> {
    handle
        .tools
        .iter()
        .map(|tool| McpToolInfo {
            name: tool.name.to_string(),
            description: tool
                .description
                .as_ref()
                .map(|description| description.to_string()),
        })
        .collect()
}

/// 句柄资源 → 面板投影；空名称归一为 None。
fn handle_resource_projection(handle: &McpClientHandle) -> Vec<McpResourceInfo> {
    handle
        .resources
        .iter()
        .map(|resource| McpResourceInfo {
            uri: resource.uri.clone(),
            name: (!resource.name.trim().is_empty()).then(|| resource.name.clone()),
            description: resource.description.clone(),
        })
        .collect()
}

/// MCP 状态变化 → 通知文本（每台一行：上线带工具数，失败报名字 + 错误）。
pub(crate) fn status_change_text(name: &str, status: &ClientStatus, tool_count: usize) -> String {
    match status {
        ClientStatus::Connected => {
            format!("MCP: {name} connected ({tool_count} tools)")
        }
        ClientStatus::Failed(reason) => {
            format!("MCP: {name} failed: {reason}")
        }
        ClientStatus::Disconnected => {
            format!("MCP: {name} disconnected")
        }
        ClientStatus::Disabled => {
            format!("MCP: {name} disabled")
        }
        ClientStatus::Skipped(reason) => {
            format!("MCP: {name} skipped: {reason}")
        }
        ClientStatus::Uninitialized => {
            format!("MCP: {name} uninitialized")
        }
    }
}

impl McpClientPool {
    /// 插入因缺必需依赖而跳过启动的普通实例（不改写 `disabled`）。
    pub(crate) fn insert_skipped(pool: &Arc<Self>, name: &str, reason: String) {
        let old_status = {
            let _admission = pool.lifecycle_registration.lock();
            if !pool.is_open()
                || pool
                    .server_slot(name)
                    .stopped
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            let (source, url) = pool
                .configs
                .read()
                .get(name)
                .map(|c| (c.source.clone(), c.url.clone()))
                .unwrap_or((None, None));
            let old_status = pool.clients.read().get(name).map(|c| c.status.clone());
            let handle = Arc::new(McpClientHandle {
                call_gate: Default::default(),
                name: name.to_string(),
                version: None,
                connected_at: None,
                protocol_version: None,
                cache_version: None,
                peer: None,
                tools: vec![],
                resources: vec![],
                status: ClientStatus::Skipped(reason),
                oauth_status: OAuthStatus::default(),
                source,
                url,
                skills_capable: false,
            });
            pool.advance_handle_generation(&handle);
            pool.clients.write().insert(name.to_string(), handle);
            pool.bump_catalog_generation();
            old_status
        };
        pool.system_readiness.clear_evidence(name);
        pool.record_status_change(name, old_status.as_ref());
    }

    pub(crate) fn insert_failed(pool: &Arc<Self>, name: &str, reason: String) {
        let old_status = {
            let _admission = pool.lifecycle_registration.lock();
            // 停止后的迟到失败不得覆盖停止态（迟到结果不能复活 server）。
            if !pool.is_open()
                || pool
                    .server_slot(name)
                    .stopped
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            let (source, url) = pool
                .configs
                .read()
                .get(name)
                .map(|c| (c.source.clone(), c.url.clone()))
                .unwrap_or((None, None));
            let old_status = pool.clients.read().get(name).map(|c| c.status.clone());
            let handle = Arc::new(McpClientHandle {
                call_gate: Default::default(),
                name: name.to_string(),
                version: None,
                connected_at: None,
                protocol_version: None,
                cache_version: None,
                peer: None,
                tools: vec![],
                resources: vec![],
                status: ClientStatus::Failed(reason.clone()),
                oauth_status: OAuthStatus::default(),
                source,
                url,
                skills_capable: false,
            });
            pool.advance_handle_generation(&handle);
            pool.clients.write().insert(name.to_string(), handle);
            pool.bump_catalog_generation();
            old_status
        };
        // 新失败代际取代旧证据：等待方立即重读并得到 ConnectionFailed/ToolDiscoveryFailed。
        pool.system_readiness.clear_evidence(name);
        pool.record_status_change(name, old_status.as_ref());
        peri_agent::metrics::emit(
            "mcp.error",
            serde_json::json!({
                "server": name,
                "tool": "connect",
                "error": reason,
            }),
            None,
            None,
        );
    }

    /// 插入需要 OAuth 授权的服务器（HTTP 传输收到 401/AuthRequired 时使用）
    pub(crate) fn insert_needs_auth(pool: &Arc<Self>, name: &str, reason: String) {
        tracing::info!(server = %name, "HTTP 服务器需要 OAuth 授权，可在 MCP 面板按 r 键触发");
        let old_status = {
            let _admission = pool.lifecycle_registration.lock();
            // 停止后的迟到授权要求同样不得覆盖停止态。
            if !pool.is_open()
                || pool
                    .server_slot(name)
                    .stopped
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            let (source, url) = pool
                .configs
                .read()
                .get(name)
                .map(|c| (c.source.clone(), c.url.clone()))
                .unwrap_or((None, None));
            let old_status = pool.clients.read().get(name).map(|c| c.status.clone());
            let handle = Arc::new(McpClientHandle {
                call_gate: Default::default(),
                name: name.to_string(),
                version: None,
                connected_at: None,
                protocol_version: None,
                cache_version: None,
                peer: None,
                tools: vec![],
                resources: vec![],
                status: ClientStatus::Failed(reason),
                oauth_status: OAuthStatus::NeedsAuthorization,
                source,
                url,
                skills_capable: false,
            });
            pool.advance_handle_generation(&handle);
            pool.clients.write().insert(name.to_string(), handle);
            pool.bump_catalog_generation();
            old_status
        };
        // 需要授权是确定事实，不是「连接中」：本代证据失效并唤醒等待方。
        pool.system_readiness.clear_evidence(name);
        pool.record_status_change(name, old_status.as_ref());
    }

    /// 检测错误是否为 HTTP 401 认证错误
    pub(crate) fn is_auth_required_error(error: &str, transport_is_http: bool) -> bool {
        transport_is_http && (error.contains("Auth required") || error.contains("AuthRequired"))
    }

    #[must_use]
    pub fn server_infos(&self) -> Vec<ServerInfo> {
        let clients = self.clients.read();
        // 订阅项来自配置：与 clients 一样只持一次读锁，避免逐项重复加锁。
        let configs = self.configs.read();
        clients
            .values()
            .map(|h| ServerInfo {
                name: h.name.clone(),
                version: h.version.clone(),
                connected_at: h.connected_at.clone(),
                protocol_version: h.protocol_version.clone(),
                cache_version: h.cache_version.clone(),
                transport_type: transport_type_of(h.source.as_ref(), h.url.as_deref()).to_string(),
                status: h.status.clone(),
                status_label: mcp_status_label(&h.status).to_string(),
                error_summary: mcp_error_summary(&h.status),
                cache_status: self.cache_status_for(&h.name),
                tool_count: h.tools.len(),
                resource_count: h.resources.len(),
                tools: handle_tool_projection(h),
                resources: handle_resource_projection(h),
                subscriptions: configs
                    .get(&h.name)
                    .and_then(|config| config.subscriptions.clone()),
                oauth_status: h.oauth_status.clone(),
                source: h.source.clone(),
                url: h.url.clone(),
                plugin_source: self.plugin_source_of(&h.name),
                x_registry: configs
                    .get(&h.name)
                    .and_then(|config| config.x_registry.clone()),
            })
            .collect()
    }

    /// 返回所有 MCP 服务器信息（合并 configs + clients）
    ///
    /// 尚无连接句柄的配置按控制槽投影：已停止为 Disconnected，其余为 Uninitialized。
    #[must_use]
    pub fn all_server_infos(&self) -> Vec<ServerInfo> {
        let clients = self.clients.read();
        let configs = self.configs.read();

        let mut result: Vec<ServerInfo> = Vec::new();

        // 先遍历 clients 表中的所有条目
        for h in clients.values() {
            result.push(ServerInfo {
                name: h.name.clone(),
                version: h.version.clone(),
                connected_at: h.connected_at.clone(),
                protocol_version: h.protocol_version.clone(),
                cache_version: h.cache_version.clone(),
                transport_type: transport_type_of(h.source.as_ref(), h.url.as_deref()).to_string(),
                status: h.status.clone(),
                status_label: mcp_status_label(&h.status).to_string(),
                error_summary: mcp_error_summary(&h.status),
                cache_status: self.cache_status_for(&h.name),
                tool_count: h.tools.len(),
                resource_count: h.resources.len(),
                tools: handle_tool_projection(h),
                resources: handle_resource_projection(h),
                subscriptions: configs
                    .get(&h.name)
                    .and_then(|config| config.subscriptions.clone()),
                oauth_status: h.oauth_status.clone(),
                source: h.source.clone(),
                url: h.url.clone(),
                plugin_source: self.plugin_source_of(&h.name),
                x_registry: configs
                    .get(&h.name)
                    .and_then(|config| config.x_registry.clone()),
            });
        }

        // 无连接句柄时，停止状态仍以控制槽为准。
        for (name, sc) in configs.iter() {
            if !clients.contains_key(name) {
                let status = if self.server_slot(name).stopped.load(Ordering::Acquire) {
                    ClientStatus::Disconnected
                } else {
                    ClientStatus::Uninitialized
                };
                let status_label = mcp_status_label(&status).to_string();
                result.push(ServerInfo {
                    version: None,
                    connected_at: None,
                    protocol_version: None,
                    cache_version: None,
                    name: name.clone(),
                    transport_type: transport_type_of(sc.source.as_ref(), sc.url.as_deref())
                        .to_string(),
                    status,
                    status_label,
                    error_summary: None,
                    cache_status: self.cache_status_for(name),
                    tool_count: 0,
                    resource_count: 0,
                    tools: Vec::new(),
                    resources: Vec::new(),
                    subscriptions: sc.subscriptions.clone(),
                    oauth_status: OAuthStatus::default(),
                    source: sc.source.clone(),
                    url: sc.url.clone(),
                    plugin_source: self.plugin_source_of(name),
                    x_registry: sc.x_registry.clone(),
                });
            }
        }

        result
    }

    /// 会话可见的服务器清单（[`Self::all_server_infos`] 的 ACP 归属过滤版）。
    ///
    /// 会话内概览 / 发现面必须用它：ACP 连接属于声明它的会话，别的会话既不该
    /// 看见它的工具，也不该看见它的名字与状态。
    #[must_use]
    pub fn all_server_infos_visible_to(&self, session_id: Option<&str>) -> Vec<ServerInfo> {
        let mut infos = self.all_server_infos();
        if let Some(session_id) = session_id {
            infos.retain(|info| self.is_visible_to_session(&info.name, session_id));
        }
        infos
    }

    // ── 状态变化统一出口（上下线通知） ──────────────────────────────────────

    /// 标记初始化完成。此后发生的状态变化才产生上下线通知（初始化期间的
    /// 连接结果由首 turn 概览覆盖，不逐条通知）。
    pub fn mark_initialized(&self) {
        self.initialized
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 标记 System MCP（启动依赖）已处理完。普通 MCP 不参与该判定：会话创建
    /// 只等这个位，避免慢速普通 transport 拖住首个会话。
    pub(crate) fn mark_system_settled(&self) {
        self.system_settled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// System MCP 是否已处理完（含失败与空清单）。
    pub(crate) fn system_settled(&self) -> bool {
        self.system_settled
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 记录一次状态变化（统一出口）。
    ///
    /// `old` 为调用方在修改客户端表**之前**捕获的旧状态；`None` 表示表内
    /// 此前不存在（首次插入/重建，无"变化"语义，不通知）。调用方完成
    /// 状态写入后调用本方法。
    ///
    /// 仅当：初始化已完成 + 表内存在且状态确实变化时，生成一行通知文本
    /// （`status_change_text`）写入 `pending_changes` 缓冲（McpMiddleware
    /// 经 before_model drain 后以 Info 消息推送进模型上下文），并调用
    /// notifier 回调（发布 system-notification 给 TUI 通知面）。
    ///
    /// 会话级 ACP 连接（[`Self::is_visible_to_session`] 的归属条目）不在此列：
    /// 缓冲与 notifier 都是**部署级**的（任一会话 drain 一次即清空），而这类
    /// 连接只属于声明它的会话，名字与状态进入共享面就是跨会话泄漏。其事实由
    /// 归属会话的首 turn 概览与 deferred 发现面呈现。
    pub(crate) fn record_status_change(&self, name: &str, old: Option<&ClientStatus>) {
        if !self.initialized.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if self.acp_owners.read().contains_key(name) {
            return;
        }
        let Some(old) = old else { return };
        let clients = self.clients.read();
        let Some(handle) = clients.get(name) else {
            return;
        };
        if &handle.status == old {
            return;
        }
        let text = status_change_text(name, &handle.status, handle.tools.len());
        self.pending_changes.lock().push(text.clone());
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            notifier(&text);
        }
    }

    /// 注入状态变化通知回调（发布 system-notification 事件；装配时调用）。
    pub fn set_notifier(&self, notifier: Box<dyn Fn(&str) + Send + Sync>) {
        let _admission = self.lifecycle_registration.lock();
        if self.is_open() {
            *self.notifier.write() = Some(Arc::from(notifier));
        }
    }

    /// 初始化收口后补发初始连接通知（仅 notifier 回调，不进
    /// `pending_changes`——初始连接概览由首 turn 的 `first_turn_reminder`
    /// 覆盖，不重复注入模型上下文）。
    ///
    /// 背景：`run_initialize` 直接插入 Connected handle（不经过
    /// [`Self::record_status_change`]），且 `mark_initialized` 在全部连接
    /// 之后才置位——初始化期间的连接事件永远不产生 notifier 调用。
    /// 装配面 / session 预热挂载的连接事件 notifier
    /// （`attach_connection_notifier`）因此收不到初始连接，只有重连 /
    /// OAuth 完成（`mark_initialized` 之后的 `record_status_change`）才能
    /// 触发。本方法在初始化收口时补发一次，使「刚进入、未说话」场景下
    /// 连接完成的 server 也能立即驱动 skill 发现。
    ///
    /// 锁序：先持 clients 读锁收集文本（短临界区），再持 notifier 读锁
    /// 逐条回调。回调可能重入 pool 读锁（`run_ensure_discovery`）——
    /// parking_lot 读锁可重入，与 `record_status_change` 锁内调用先例一致。
    pub fn notify_initial_connections(&self) {
        let texts: Vec<String> = {
            let clients = self.clients.read();
            clients
                .values()
                .filter(|h| matches!(h.status, ClientStatus::Connected))
                .map(|h| status_change_text(&h.name, &h.status, h.tools.len()))
                .collect()
        };
        let notifier = self.notifier.read().clone();
        if let Some(notifier) = notifier {
            for text in texts {
                notifier(&text);
            }
        }
    }

    /// 取出待注入的状态变化文本（McpMiddleware::before_model 调用；恰好一次）。
    pub(crate) fn drain_pending_changes(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending_changes.lock())
    }
}
