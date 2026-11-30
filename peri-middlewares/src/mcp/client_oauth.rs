use std::sync::Arc;

use super::auth_store;
use super::client;
use super::client::ClientStatus;
use super::client::McpClientHandle;
use super::client::McpClientPool;
use super::client::McpPoolError;
use super::client::McpServiceWrapper;
use super::client::NotificationTap;
use super::client::OAuthStartDisposition;
use super::client::OAuthStatus;
use super::client::PeriClientHandler;
use super::client::HTTP_CONNECT_TIMEOUT;
use super::client::SHUTDOWN_TIMEOUT;
use super::initialize;
use super::oauth_flow::OAuthFailureKind;
use super::oauth_flow::OAuthFlowEvent;
use super::oauth_flow::OAuthFlowManager;

impl McpClientPool {
    /// 异步触发 OAuth 授权流程（不阻塞调用方）。
    ///
    /// 授权任务独立 spawn：服务器先标记 `NeedsAuthorization`，`run_oauth_flow`
    /// 期间的事件（`AuthorizationNeeded` / `Completed` / `Failed`）经装配面
    /// 注入的 `oauth_event_callback` 转发给 TUI；授权成功后自动用
    /// `AuthorizationManager` 重建认证传输层并连接。
    ///
    /// 无 `oauth_event_callback` 的部署只尝试恢复存储凭证，不启动完整授权。
    /// 凭据缺失/失效时保持 `NeedsAuthorization`，由客户端显式请求 OAuth 授权。
    pub fn spawn_oauth_flow(self: &Arc<Self>, server_name: &str) {
        let flow_id = uuid::Uuid::now_v7().to_string();
        let _ = self.spawn_oauth_flow_with_id(server_name, &flow_id);
    }

    /// 以稳定 identity 启动授权。reservation 在 spawn 前完成，保证同一
    /// server 不会因 Ack 重试并发启动两个 provider flow。
    #[must_use]
    pub fn spawn_oauth_flow_with_id(
        self: &Arc<Self>,
        server_name: &str,
        flow_id: &str,
    ) -> OAuthStartDisposition {
        let disposition = self.reserve_oauth_flow(server_name, flow_id);
        if disposition != OAuthStartDisposition::Started {
            return disposition;
        }
        let _admission = self.lifecycle_registration.lock();
        if !self.is_open()
            || self
                .server_slot(server_name)
                .control_operation
                .try_lock()
                .is_err()
            || self
                .server_slot(server_name)
                .stopped
                .load(std::sync::atomic::Ordering::Acquire)
            || self.active_oauth_flow(server_name).as_deref() != Some(flow_id)
        {
            self.release_oauth_flow(server_name, flow_id);
            return OAuthStartDisposition::Conflict {
                active_flow_id: "pool-closing".to_string(),
            };
        }
        let pool = self.clone();
        let server_name = server_name.to_string();
        let flow_id = flow_id.to_string();
        let rollback_server = server_name.clone();
        let rollback_flow = flow_id.clone();
        let key = super::task_scope::McpTaskKey::OAuth(flow_id.clone());
        let spawn = self.task_spawner.spawn(key, async move {
            if pool.oauth_event_callback().is_none() {
                let _ = pool.start_oauth_flow(&flow_id, &server_name, true).await;
                pool.release_oauth_flow(&server_name, &flow_id);
                return;
            }
            let _ = pool.start_oauth_flow(&flow_id, &server_name, false).await;
            pool.release_oauth_flow(&server_name, &flow_id);
        });
        if spawn.is_err() {
            self.release_oauth_flow(&rollback_server, &rollback_flow);
            return OAuthStartDisposition::Conflict {
                active_flow_id: "task-owner-closing".to_string(),
            };
        }
        disposition
    }

    /// 执行 OAuth 授权流程（异步，两轮尝试）。
    ///
    /// `quick_only=true`：只恢复存储凭证并连接；不清除失效凭据，也不启动授权。
    /// `quick_only=false`：显式 OAuth 授权可在凭据失效后清除凭据，重新完成
    /// DCR、PKCE 与 `AuthorizationNeeded` 回调。
    pub async fn start_oauth_flow(
        self: &Arc<Self>,
        flow_id: &str,
        server_name: &str,
        quick_only: bool,
    ) -> Result<(), McpPoolError> {
        let slot = self.server_slot(server_name);
        let control_admission =
            slot.control_operation
                .try_lock()
                .map_err(|_| McpPoolError::NotConnected {
                    server: server_name.into(),
                    status: ClientStatus::Disconnected,
                })?;
        if self.active_oauth_flow(server_name).as_deref() != Some(flow_id) {
            return Err(McpPoolError::NotConnected {
                server: server_name.into(),
                status: ClientStatus::Disconnected,
            });
        }
        let _operation = slot.operation.clone().try_lock_owned().map_err(|_| {
            McpPoolError::ConnectionFailed {
                server: server_name.into(),
                reason: "MCP server is busy".into(),
            }
        })?;
        if slot.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(McpPoolError::NotConnected {
                server: server_name.into(),
                status: ClientStatus::Disconnected,
            });
        }
        self.close_server_connection(server_name, false)
            .await
            .map_err(|e| McpPoolError::ConnectionFailed {
                server: server_name.into(),
                reason: e.to_string(),
            })?;
        slot.stopped
            .store(false, std::sync::atomic::Ordering::Release);
        drop(control_admission);
        let cfg = match self.configs.read().get(server_name).cloned() {
            Some(config) => config,
            None => {
                let error = McpPoolError::NotConnected {
                    server: server_name.to_string(),
                    status: ClientStatus::Disconnected,
                };
                self.emit_oauth_failure(flow_id, server_name, OAuthFailureKind::Internal, &error);
                return Err(error);
            }
        };
        let url = cfg.url.as_deref().unwrap_or("").to_string();
        // 使用显式 OAuth 配置，或对 HTTP 服务器回退到默认配置（启用 DCR 自动发现）
        let oauth_cfg = match cfg.oauth.as_ref().filter(|o| o.is_enabled()) {
            Some(explicit) => explicit.clone(),
            None => {
                if cfg.url.is_none() {
                    let error = McpPoolError::ConnectionFailed {
                        server: server_name.to_string(),
                        reason: "仅 HTTP 传输支持 OAuth".to_string(),
                    };
                    self.emit_oauth_failure(
                        flow_id,
                        server_name,
                        OAuthFailureKind::Internal,
                        &error,
                    );
                    return Err(error);
                }
                super::config::OAuthConfig::default()
            }
        };
        let ts = self.oauth_credentials().map_err(|error| {
            let error = McpPoolError::ConnectionFailed {
                server: server_name.to_string(),
                reason: error.to_string(),
            };
            self.emit_oauth_failure(flow_id, server_name, OAuthFailureKind::Internal, &error);
            error
        })?;
        let credential_key = auth_store::static_credential_key(server_name, &url, &oauth_cfg);
        let event_cb = self
            .oauth_event_callback()
            .unwrap_or_else(|| Arc::new(|_| {}) as Arc<dyn Fn(OAuthFlowEvent) + Send + Sync>);

        // 两轮尝试：第一轮优先恢复存储凭证（可能已过期/被 revoke）；恢复后
        // 连接仍要求授权（401）时清除失效凭证，第二轮走完整授权流程（弹
        // popup 让用户重新授权）。第二轮再失败直接返回错误。
        // quick_only 只跑凭据恢复：401 时不清除凭据、不启动完整授权。
        let rounds: u8 = if quick_only { 1 } else { 2 };
        for attempt in 0..rounds {
            let mut mgr = OAuthFlowManager::new_with_arc(ts.clone(), event_cb.clone());
            let authorization = if quick_only {
                mgr.restore_oauth_flow_with_id(flow_id, server_name, &url, &oauth_cfg)
                    .await
            } else {
                mgr.run_oauth_flow_with_id(flow_id, server_name, &url, &oauth_cfg)
                    .await
            };
            authorization.map_err(|e| McpPoolError::ConnectionFailed {
                server: server_name.to_string(),
                reason: format!("OAuth 授权失败: {e}"),
            })?;

            // 从 OAuth 流程中提取 AuthorizationManager，用于构建认证传输层
            let auth_manager = match mgr.authorization_manager(server_name) {
                Some(manager) => manager,
                None => {
                    let error = McpPoolError::ConnectionFailed {
                        server: server_name.to_string(),
                        reason: "OAuth 授权完成但无法提取 AuthorizationManager".to_string(),
                    };
                    self.emit_oauth_failure(
                        flow_id,
                        server_name,
                        OAuthFailureKind::Internal,
                        &error,
                    );
                    return Err(error);
                }
            };

            // 关闭旧连接
            let previous_service = { self.services.lock().remove(server_name) };
            if let Some(mut svc) = previous_service {
                let _ = svc.close_with_timeout(SHUTDOWN_TIMEOUT).await;
            }
            let old_status = self
                .clients
                .read()
                .get(server_name)
                .map(|c| c.status.clone());
            self.clients.write().remove(server_name);
            // 本次发现尝试开始：旧代证据立即作废，等待方按「仍在进行」重新判定。
            self.clear_discovery_evidence(server_name);

            // 使用认证传输层重新连接
            let headers = cfg.headers.clone().unwrap_or_default();
            let result = peri_time::timeout(
                HTTP_CONNECT_TIMEOUT,
                rmcp::service::serve_client(
                    PeriClientHandler::new(
                        super::client::mcpp_client_info_for_profile(&self.capability_profile),
                        Some(Arc::new(NotificationTap::new(self, server_name))),
                        // Streamable HTTP 不装配 events 路由：v1 不在 HTTP 上启用
                        // events（规范要求的 `Mcp-Name` 头 vendored rmcp 不发）。
                        None,
                    ),
                    client::build_authed_transport(&url, &headers, auth_manager),
                ),
            )
            .await;

            match result {
                Ok(Ok(rs)) => {
                    let service =
                        self.track_server_service(server_name, McpServiceWrapper::Default(rs));
                    let rs = &service;
                    let peer = rs.peer().clone();
                    self.configure_peer_cache(&peer).await;
                    let cache_version = self.install_peer_cache_version(server_name, &peer);
                    // 严格发现：`tools/list` 的 `Err` 不是「没有工具」。System MCP 走
                    // 本次 live round-trip（不用历史缓存代替健康证据），失败即
                    // ToolDiscoveryFailed，不提交 Connected。
                    let tools =
                        match initialize::list_discovered_tools(self, server_name, &peer, &cfg)
                            .await
                        {
                            Ok(tools) => tools,
                            Err(source) => {
                                // 授权成功但 live `tools/list` 失败：不留下「无句柄」的
                                // 模糊状态，显式记为 Failed + 本代 tools_list_ok = false，
                                // System 等待方据此立即判定，而不是等满 deadline。
                                initialize::fail_tool_discovery(
                                    self,
                                    server_name,
                                    &source.to_string(),
                                );
                                let error = McpPoolError::ToolDiscoveryFailed {
                                    server: server_name.to_string(),
                                    reason: source.to_string(),
                                };
                                self.emit_oauth_failure(
                                    flow_id,
                                    server_name,
                                    OAuthFailureKind::ConnectionFailed,
                                    &error,
                                );
                                return Err(error);
                            }
                        };
                    let resources = match self.list_all_resources_cached(server_name, &peer).await {
                        Ok(resources) => resources,
                        Err(error) => {
                            if matches!(
                                cfg.source,
                                Some(super::config::ConfigSource::WorkspaceRemote)
                            ) {
                                let mut service = service;
                                let _ = service.close_with_timeout(SHUTDOWN_TIMEOUT).await;
                                initialize::fail_workspace_resource_discovery(
                                    self,
                                    server_name,
                                    &error.to_string(),
                                );
                                let error = McpPoolError::ResourceDiscoveryFailed {
                                    server: server_name.to_string(),
                                    reason: error.to_string(),
                                };
                                self.emit_oauth_failure(
                                    flow_id,
                                    server_name,
                                    OAuthFailureKind::ConnectionFailed,
                                    &error,
                                );
                                return Err(error);
                            }
                            initialize::downgrade_resource_listing(server_name, &error.to_string());
                            Vec::new()
                        }
                    };
                    let skills_capable = super::client::peer_declares_skills(&peer);
                    let handle = Arc::new(McpClientHandle {
                        call_gate: Default::default(),
                        name: server_name.to_string(),
                        version: peer.peer_info().and_then(|info| {
                            info.server_info.as_ref().map(|si| si.version.clone())
                        }),
                        cache_version: cache_version.clone(),
                        connected_at: Some(peri_time::now_utc_rfc3339()),
                        protocol_version: peer
                            .peer_info()
                            .map(|info| info.protocol_version.as_str().to_string()),
                        peer: Some(peer),
                        tools,
                        resources,
                        status: ClientStatus::Connected,
                        oauth_status: OAuthStatus::Authorized,
                        source: cfg.source.clone(),
                        url: cfg.url.clone(),
                        skills_capable,
                    });
                    let committed = Arc::clone(&handle);
                    if let Err(mut service) =
                        self.try_commit_connection(server_name.to_string(), handle, service)
                    {
                        let _ = service.close_with_timeout(SHUTDOWN_TIMEOUT).await;
                        // 提交被拒（pool 关闭）：不留任何可被读成成功的证据。
                        self.clear_discovery_evidence(server_name);
                        return Err(McpPoolError::ConnectionFailed {
                            server: server_name.to_string(),
                            reason: "MCP pool is closing".to_string(),
                        });
                    }
                    self.record_status_change(server_name, old_status.as_ref());
                    // 唯一能提交本代发现证据的位置：live `tools/list` 已成功且句柄已登记代际。
                    initialize::commit_discovery_success(self, server_name, &committed);
                    return Ok(());
                }
                Ok(Err(e)) => {
                    let err_str = e.to_string();
                    if Self::is_auth_required_error(&err_str, true) {
                        if attempt == 0 && !quick_only {
                            // 存储凭证已失效（过期/被服务端 revoke）：清除后
                            // 第二轮走完整授权（弹 popup），保证用户可重新授权。
                            tracing::info!(server = %server_name, "恢复的 OAuth 凭证已失效，清除并重新授权");
                            ts.clear_server(&credential_key).await.map_err(|error| {
                                let error = McpPoolError::ConnectionFailed {
                                    server: server_name.to_string(),
                                    reason: error.to_string(),
                                };
                                self.emit_oauth_failure(
                                    flow_id,
                                    server_name,
                                    OAuthFailureKind::Internal,
                                    &error,
                                );
                                error
                            })?;
                            continue;
                        }
                        Self::insert_needs_auth(self, server_name, err_str.clone());
                    } else {
                        Self::insert_failed(self, server_name, err_str.clone());
                    }
                    initialize::commit_discovery_failure(self, server_name, false);
                    let error = McpPoolError::ConnectionFailed {
                        server: server_name.to_string(),
                        reason: err_str,
                    };
                    self.emit_oauth_failure(
                        flow_id,
                        server_name,
                        OAuthFailureKind::ConnectionFailed,
                        &error,
                    );
                    return Err(error);
                }
                Err(_) => {
                    let msg = "连接超时".to_string();
                    Self::insert_failed(self, server_name, msg.clone());
                    initialize::commit_discovery_failure(self, server_name, false);
                    let error = McpPoolError::ConnectionFailed {
                        server: server_name.to_string(),
                        reason: msg,
                    };
                    self.emit_oauth_failure(
                        flow_id,
                        server_name,
                        OAuthFailureKind::ConnectionFailed,
                        &error,
                    );
                    return Err(error);
                }
            }
        }
        unreachable!("start_oauth_flow 循环内必返回")
    }

    fn emit_oauth_failure(
        &self,
        flow_id: &str,
        server_name: &str,
        failure_kind: OAuthFailureKind,
        error: &McpPoolError,
    ) {
        if let Some(callback) = self.oauth_event_callback() {
            callback(OAuthFlowEvent::AuthorizationFailed {
                flow_id: flow_id.to_string(),
                server_name: server_name.to_string(),
                failure_kind,
                error: error.to_string(),
            });
        }
    }

    /// 清除指定服务器的 OAuth 凭证并断开连接
    pub async fn clear_oauth(self: &Arc<Self>, server_name: &str) -> Result<(), McpPoolError> {
        let cfg = self
            .configs
            .read()
            .get(server_name)
            .cloned()
            .ok_or_else(|| McpPoolError::NotConnected {
                server: server_name.to_string(),
                status: ClientStatus::Disconnected,
            })?;
        let oauth = cfg
            .oauth
            .filter(|oauth| oauth.is_enabled())
            .unwrap_or_default();
        let credential_key = auth_store::static_credential_key(
            server_name,
            cfg.url.as_deref().unwrap_or(""),
            &oauth,
        );
        let store = self
            .oauth_credentials()
            .map_err(|error| McpPoolError::ConnectionFailed {
                server: server_name.to_string(),
                reason: error.to_string(),
            })?;
        store.clear_server(&credential_key).await.map_err(|error| {
            McpPoolError::ConnectionFailed {
                server: server_name.to_string(),
                reason: error.to_string(),
            }
        })?;

        // 2. 关闭连接
        let service = { self.services.lock().remove(server_name) };
        if let Some(mut svc) = service {
            let _ = svc.close_with_timeout(SHUTDOWN_TIMEOUT).await;
        }

        // 3. 更新 handle 为 NeedsAuthorization
        let old_status = self
            .clients
            .read()
            .get(server_name)
            .map(|c| c.status.clone());
        let (source, url) = self
            .configs
            .read()
            .get(server_name)
            .map(|c| (c.source.clone(), c.url.clone()))
            .unwrap_or((None, None));
        self.clients.write().insert(
            server_name.to_string(),
            Arc::new(McpClientHandle {
                call_gate: Default::default(),
                name: server_name.to_string(),
                version: None,
                connected_at: None,
                protocol_version: None,
                cache_version: None,
                peer: None,
                tools: vec![],
                resources: vec![],
                status: ClientStatus::Failed("OAuth credentials cleared".to_string()),
                oauth_status: OAuthStatus::NeedsAuthorization,
                source,
                url,
                skills_capable: false,
            }),
        );
        self.record_status_change(server_name, old_status.as_ref());

        Ok(())
    }
}
