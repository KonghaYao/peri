//! ACP request wrappers for capabilities, prompts, configuration, and cancellation.

use peri_acp::host::AttemptResult;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::AcpError;
use peri_acp_types::PeriCaps;
use peri_acp_types::command::command_route::UiCommandSpec;
use peri_acp_types::peri_caps::{PERI_EVENT_SCHEMA, PERI_EVENT_SCHEMA_KEY};
use serde_json::{Value, json};

use super::AcpTuiClient;

/// 配置类 RPC 的本地回执上限；持锁等待无界会连带阻塞后续输入提交。
const CONFIG_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const SESSION_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(test)]
#[path = "cancel_test.rs"]
mod cancel_tests;

#[cfg(test)]
#[path = "requests_caps_test.rs"]
mod caps_tests;

#[cfg(test)]
#[path = "requests_attempt_schema_test.rs"]
mod attempt_schema_tests;

#[cfg(test)]
#[path = "session_request_test.rs"]
mod session_request_tests;

#[cfg(test)]
#[path = "session_request_timeout_test.rs"]
mod session_request_timeout_tests;

#[cfg(test)]
#[path = "steer_config_timeout_test.rs"]
mod steer_config_timeout_tests;

impl AcpTuiClient {
    pub(crate) fn stable_session_identity(&self) -> Option<(String, u64)> {
        self.lifecycle.stable_identity()
    }

    pub(crate) async fn send_session_request(
        &self,
        identity: &(String, u64),
        method: &str,
        params: Value,
    ) -> Result<Value, AcpError> {
        self.send_session_request_with_timeout(identity, method, params, SESSION_REQUEST_TIMEOUT)
            .await
    }

    /// 一个期限覆盖准入等待与回执；operation gate 仅保护发送前的身份校验。
    pub(crate) async fn send_session_request_with_timeout(
        &self,
        identity: &(String, u64),
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, AcpError> {
        peri_time::timeout(timeout, async {
            {
                let _operation = self.lifecycle.operation_gate().lock().await;
                if self.lifecycle.stable_identity().as_ref() != Some(identity)
                    || params.get("sessionId").and_then(Value::as_str) != Some(identity.0.as_str())
                {
                    return Err(AcpError::new(-32602, "session changed before request"));
                }
            }
            self.transport.send_request(method, params).await
        })
        .await
        .map_err(|_| {
            AcpError::new(-32603, "session RPC outcome unknown: timed out")
                .with_data(json!({"kind":"request_timeout"}))
        })?
    }

    /// Send a raw ACP request and return the response.
    /// Used for custom RPC methods like `workflow/list_runs`.
    pub async fn send_raw_request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        self.transport.send_request(method, params).await
    }

    /// Print has no UI, history window or command registry to populate.
    pub async fn initialize_print(&self) -> Result<(), AcpError> {
        let meta = PeriCaps {
            // The ephemeral client follows task-driven attempts via the
            // settled idle update, without opening a new prompt.
            agent_activity: true,
            event_schema: Some(PERI_EVENT_SCHEMA),
            token_stats: true,
            usage_coverage: true,
            ..PeriCaps::default()
        }
        .to_agent_meta();
        self.initialize_v2("peri-print", meta).await.map(|_| ())
    }

    async fn initialize_v2(
        &self,
        name: &str,
        mut meta: serde_json::Map<String, Value>,
    ) -> Result<Value, AcpError> {
        let expects_event_schema = meta.contains_key(PERI_EVENT_SCHEMA_KEY);
        meta.insert("peri.extensions".into(), Value::Bool(true));
        let params = json!({
            "protocolVersion": 2,
            "info": {"name":name,"version":env!("CARGO_PKG_VERSION")},
            "capabilities": {
                // ACP elicitation modes this client can render. Declared independently
                // of the MCP server capability (Peri only renders what the host shows).
                "elicitation": { "form": {}, "url": {} },
                "_meta": meta,
            },
        });
        let result = self.transport.send_request("initialize", params).await?;
        if result.get("protocolVersion").and_then(Value::as_u64) != Some(2) {
            return Err(AcpError::new(-32602, "ACP v2 is required"));
        }
        if expects_event_schema
            && result["capabilities"]["_meta"][PERI_EVENT_SCHEMA_KEY].as_u64()
                != Some(u64::from(PERI_EVENT_SCHEMA))
        {
            return Err(AcpError::new(-32602, "unsupported_peri_event_schema; supported: [2]")
                .with_data(json!({"reason":"unsupported_peri_event_schema", "supported":[PERI_EVENT_SCHEMA]})));
        }
        if result
            .pointer("/capabilities/_meta/peri.extensions")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return Err(AcpError::new(
                -32602,
                "ACP host did not negotiate Peri extensions",
            ));
        }
        Ok(result)
    }

    /// 上送 ui 域命令明细（设计 §88 / Phase 3 caps 通道：`capabilities._meta.
    /// peri.uiCommands` 明细数组）。
    ///
    /// 进程内 MPSC 与 stdio 都先协商 ACP v2。
    /// 本方法以 all_enabled 为基座、关闭 TUI 不消费的 `peri.oauth` 专用通道、
    /// 替换 `ui_commands` 为 TUI 实时明细，经 initialize 请求送达 host
    /// （`handle_request` "initialize" 分支 → `set_pending_caps`
    /// → 首个 session/new 的 `ensure_session_caps` 取协商值 → `send_available_commands_update`
    /// 把明细注册进注册表，投影回推刷新补全缓存）。
    ///
    /// **时序契约**：必须在首个 `session/new` 之前调用（initialize 是进程级
    /// 一次性协商）。协商失败时中止启动。
    ///
    /// `peri.historyWindowV1` 按 TUI 本地 beta 开关声明：host 把该声明当作
    /// 「首屏由窗口 open 交付」的连接契约，声明 true 却因本地开关关闭而不发 open
    /// 会让 `session/resume` 跳过回放、恢复会话首屏缺失。因此本地关闭时必须声明
    /// false，让 host 走原来的历史回放路径。
    pub async fn register_ui_commands(&self, specs: &[UiCommandSpec]) -> Result<(), AcpError> {
        let mut caps = PeriCaps::all_enabled();
        // TUI 的 MCP OAuth 交互走 `peri/agent_event` 通道
        // （OauthNeeded/OauthCompleted…）+ `mcp/oauth_callback` 授权码回传，
        // 不消费专用 `peri/oauth` 通道。声明 oauth=true 会让 host 请求面切到
        // safe 契约：`mcp/oauth_start` 强制要求 flow_id、`mcp/oauth_callback`
        // 直接拒绝授权码——TUI 的 [ 授权 ] 按钮会因缺 flow_id 被拒且无反馈。
        caps.oauth = false;
        // H5a：本地 V2 beta 开启时只声明 `peri.history`，不再声明任何旧私有历史
        // 能力（设计 §4.7：同时声明旧、新能力会被服务端拒绝）。关闭时保持原 V1
        // 声明逐字节不变。
        let history_v2_requested = crate::kit::atoms::HISTORY_V2.get();
        *self.history_v2_enabled.lock().unwrap() = Some(history_v2_requested);
        caps.history_pagination = !history_v2_requested;
        caps.history_window_v1 =
            !history_v2_requested && crate::kit::atoms::HISTORY_WINDOW_V1.get();
        caps.ui_commands = specs.to_vec();
        // 入队契约的独立子能力：旧 Host 不认识该 key 也不会回显，客户端据此保留
        // 草稿与选择，不会先发送再被 deny_unknown_fields 拒绝。
        caps.user_input_queue_plugin_selections = true;
        self.mcp_control
            .store(false, std::sync::atomic::Ordering::Release);
        let mut meta = caps.to_agent_meta();
        if history_v2_requested {
            let capability = peri_acp_types::history_v2::HistoryClientCapability {
                versions: vec![peri_acp_types::history_v2::HISTORY_V2_VERSION],
                requested_profile: peri_acp_types::history_v2::HISTORY_PROFILE_WINDOWED.to_owned(),
            };
            let value =
                serde_json::to_value(capability).expect("HistoryClientCapability 序列化不应失败");
            meta.insert(
                peri_acp_types::history_v2::HISTORY_META_KEY.to_owned(),
                value,
            );
        }
        meta.insert("peri.mcpControlV1".into(), Value::Bool(true));
        let result = self.initialize_v2("peri-tui", meta).await?;
        self.mcp_control.store(
            result
                .pointer("/capabilities/_meta/peri.mcpControlV1")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            std::sync::atomic::Ordering::Release,
        );
        self.session_workspace.store(
            result
                .pointer("/capabilities/_meta/peri.sessionWorkspaceV1")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            std::sync::atomic::Ordering::Release,
        );
        let supported = result
            .pointer("/capabilities/_meta/peri.userInputQueue")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.user_input_queue
            .store(supported, std::sync::atomic::Ordering::Release);
        // 旧 Host 的 enqueue 拒绝未知字段：只有服务端明确回显子能力才允许发送
        // pluginSelections；缺失/非布尔一律 fail-closed。
        let plugin_selections_supported = supported
            && result
                .pointer("/capabilities/_meta/peri.userInputQueue.pluginSelections")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        self.user_input_queue_plugin_selections.store(
            plugin_selections_supported,
            std::sync::atomic::Ordering::Release,
        );
        // fail-closed：只有服务端在 initialize 响应中明确回显 true 才启用。
        // 客户端请求值不是服务端能力事实，缺失/非布尔一律按不支持处理。
        let history_window = result
            .pointer("/capabilities/_meta/peri.historyWindowV1")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        crate::kit::atoms::HISTORY_WINDOW_CAPABLE.set(history_window);

        // History V2 只认服务端明确回显的 version=2 + selectedProfile=windowed。
        // 未请求、未回显或形状不符都保持关闭；本地开关与服务端事实同时为真才启用。
        let negotiated_v2 = crate::kit::history_v2::negotiate_from_initialize_response(&result);
        let was_history_v2_capable = crate::kit::atoms::HISTORY_V2_CAPABLE.get();
        let history_v2 = match negotiated_v2 {
            Ok(Some(capability)) if history_v2_requested => {
                self.set_history_v2_negotiation(true, capability.limits);
                true
            }
            Ok(Some(_)) => {
                tracing::warn!("server selected History V2 without a client request; ignoring");
                self.set_history_v2_negotiation(
                    false,
                    peri_acp_types::history_v2::HistoryLimits::default(),
                );
                false
            }
            Ok(None) => {
                self.set_history_v2_negotiation(
                    false,
                    peri_acp_types::history_v2::HistoryLimits::default(),
                );
                false
            }
            Err(error) => {
                tracing::warn!(%error, "History V2 negotiation response rejected");
                self.set_history_v2_negotiation(
                    false,
                    peri_acp_types::history_v2::HistoryLimits::default(),
                );
                false
            }
        };
        if !history_v2 && was_history_v2_capable {
            crate::kit::history_v2::reset_state();
        }
        if self.projection_mode == super::ClientProjectionMode::Interactive {
            let steers_atom = crate::kit::steer_state::STEERS.state();
            let mut steers = steers_atom.write();
            steers.enabled = supported;
            steers.plugin_selections = plugin_selections_supported;
        }
        Ok(())
    }

    pub(crate) fn supports_mcp_control(&self) -> bool {
        self.mcp_control.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Submit a user message to the current session.
    /// Note: prompt() is called from the spawned async task that already
    /// has a session via new_session(), so current_session_id is guaranteed Some.
    ///
    /// `request_id` 在本轮 idle 更新的 `_meta["peri.requestId"]` 中回传，
    /// 让界面区分当前执行与迟到的旧通知。
    pub async fn prompt(
        &self,
        content: &peri_acp_types::messages::MessageContent,
        request_id: Option<String>,
    ) -> Result<(), AcpError> {
        self.send_prompt(content, request_id, None, &[])
            .await
            .map(|_| ())
    }

    /// 仅在当前 Stable 仍是入队时绑定的会话身份时提交 prompt。
    ///
    /// 身份校验与 Stable 选择在同一 operation gate 内完成；切换会话后迟到的
    /// 排队提交返回 [`crate::acp_client::SESSION_BINDING_CHANGED_CODE`]，由
    /// 调用方显式取消并反馈，绝不改投新会话。
    ///
    /// `plugin_selections` 只含插件 ID；空集合不写 wire 字段，保持旧 Host 形态。
    pub(crate) async fn prompt_in_session(
        &self,
        content: &peri_acp_types::messages::MessageContent,
        request_id: Option<String>,
        expected: &(String, u64),
        plugin_selections: &[peri_acp_types::session::PluginSelection],
    ) -> Result<(), AcpError> {
        self.send_prompt(content, request_id, Some(expected), plugin_selections)
            .await
            .map(|_| ())
    }

    /// Submit a prompt and preserve its typed ACP terminal response.
    pub async fn prompt_with_response(
        &self,
        content: &peri_acp_types::messages::MessageContent,
        request_id: Option<String>,
    ) -> Result<AttemptResult, AcpError> {
        let response = self.send_prompt(content, request_id, None, &[]).await?;
        serde_json::from_value(response).map_err(|error| {
            AcpError::new(-32603, format!("invalid _peri/attempt response: {error}"))
        })
    }

    async fn send_prompt(
        &self,
        content: &peri_acp_types::messages::MessageContent,
        request_id: Option<String>,
        expected: Option<&(String, u64)>,
        plugin_selections: &[peri_acp_types::session::PluginSelection],
    ) -> Result<Value, AcpError> {
        let (session_id, lease) = self
            .open_prompt_after_session_loads(request_id.clone(), expected)
            .await?;
        let mut params = json!({
            "sessionId": session_id,
            "message": { "role": "user", "content": content },
        });
        if let Some(rid) = request_id {
            params["requestId"] = json!(rid);
        }
        if !plugin_selections.is_empty() {
            params["pluginSelections"] = json!(plugin_selections);
        }
        let session_id = params.get("sessionId").cloned();
        let request_id = params.get("requestId").cloned();
        let result = self.transport.send_request("_peri/attempt", params).await;
        if let Err(error) = &result {
            tracing::warn!(session_id = ?session_id, request_id = ?request_id, code = error.code, error = %error.message, data = ?error.data, "_peri/attempt RPC failed");
        }
        let _operation = self.lifecycle.operation_gate().lock().await;
        let claims = lease.finish();
        self.settle_claims_owned(claims).await;
        result
    }

    /// Submit a user message with background task results attached.
    ///
    /// The server-side executor injects the bg_results as `Defer` messages into the
    /// v2 MessageQueue (see `peri-acp/src/session/executor.rs`). Defer is the
    /// correct semantic for async-delayed results: Receive skips them, End drains
    /// and awakens a new turn, and `run_react_loop` writes them to the transcript
    /// wrapped in `<system-reminder>` (see `append_messages_to_transcript`).
    pub async fn prompt_with_bg_results(
        &self,
        content: &peri_acp_types::messages::MessageContent,
        bg_results: Vec<peri_acp_types::event::BackgroundTaskResult>,
        request_id: Option<String>,
    ) -> Result<(), AcpError> {
        let (session_id, lease) = self
            .open_prompt_after_session_loads(request_id.clone(), None)
            .await?;
        let mut params = json!({
            "sessionId": session_id,
            "message": { "role": "user", "content": content },
            "bgResults": bg_results,
        });
        if let Some(rid) = request_id {
            params["requestId"] = json!(rid);
        }
        let session_id = params.get("sessionId").cloned();
        let request_id = params.get("requestId").cloned();
        let result = self.transport.send_request("_peri/attempt", params).await;
        if let Err(error) = &result {
            tracing::warn!(session_id = ?session_id, request_id = ?request_id, code = error.code, error = %error.message, data = ?error.data, "_peri/attempt RPC failed");
        }
        let _operation = self.lifecycle.operation_gate().lock().await;
        let claims = lease.finish();
        self.settle_claims_owned(claims).await;
        result.map(|_| ())
    }

    /// Change the model for the current session.
    pub async fn set_model(&self, alias: &str) -> Result<(), AcpError> {
        let _operation = self.lifecycle.operation_gate().lock().await;
        self.check_restore_error()?;
        let session_id = self
            .lifecycle
            .current_session_id()
            .ok_or_else(|| AcpError::new(-32603, "no active session"))?;
        let params =
            json!({ "sessionId": session_id, "type": "id", "configId": "model", "value": alias });
        peri_time::timeout(
            CONFIG_REQUEST_TIMEOUT,
            self.transport
                .send_request("session/set_config_option", params),
        )
        .await
        .map_err(|_| AcpError::new(-32603, "set model timed out"))??;
        Ok(())
    }

    /// Change the permission mode for the current session.
    pub async fn set_mode(&self, mode: &str) -> Result<(), AcpError> {
        let _operation = self.lifecycle.operation_gate().lock().await;
        self.check_restore_error()?;
        let session_id = self
            .lifecycle
            .current_session_id()
            .ok_or_else(|| AcpError::new(-32603, "no active session"))?;
        let wire_mode = match mode {
            "accept-edit" => "accept_edit",
            "auto-mode" => "auto",
            mode => mode,
        };
        let params =
            json!({ "sessionId": session_id, "type": "id", "configId":"mode", "value": wire_mode });
        peri_time::timeout(
            CONFIG_REQUEST_TIMEOUT,
            self.transport
                .send_request("session/set_config_option", params),
        )
        .await
        .map_err(|_| AcpError::new(-32603, "set mode timed out"))??;
        if self.projection_mode == super::ClientProjectionMode::Interactive {
            crate::kit::atoms::SERVICE_SNAPSHOT
                .state()
                .write()
                .permission_mode = mode.to_string();
        }
        Ok(())
    }

    /// Set a config option (mode/model/thought_level) via the unified config API.
    /// Silently returns Ok if no session exists yet — uses notification to
    /// update ACP server state directly without requiring a session.
    pub async fn set_config_option(&self, config_id: &str, value: &str) -> Result<(), AcpError> {
        let session_id = self.lifecycle.current_session_id();
        match session_id {
            Some(session_id) => {
                let params = json!({ "sessionId": session_id, "type": "id", "configId": config_id, "value": value });
                let _ = self
                    .transport
                    .send_request("session/set_config_option", params)
                    .await?;
            }
            None => {
                // No session yet — send via notification so ACP server updates its
                // peri_config/provider before any session is created.
                let params = json!({ "type": "id", "configId": config_id, "value": value });
                self.transport
                    .send_notification("session/config_update", params)
                    .await?;
            }
        }
        Ok(())
    }

    /// Update the host configuration selected at launch.
    ///
    /// A complete host configuration must never be copied into the active
    /// session's workspace. Session model selection uses `set_model` instead.
    pub async fn update_config(&self, config: &crate::config::PeriConfig) -> Result<(), AcpError> {
        let _ = self
            .transport
            .send_request("session/update_config", json!({"config": config}))
            .await?;
        Ok(())
    }

    /// Settle owned interactions and send cancellation for the current session and managed run.
    ///
    /// Successful delivery does not mean execution has stopped; completion arrives through notifications.
    ///
    /// # Errors
    /// Returns an error when no session is active or the notification cannot be sent.
    pub async fn cancel(&self) -> Result<(), AcpError> {
        let _operation = self.lifecycle.operation_gate().lock().await;
        let session_id = self
            .lifecycle
            .current_session_id()
            .ok_or_else(|| AcpError::new(-32603, "no active session"))?;
        let managed_run = self
            .supports_user_input_queue()
            .then(|| self.lifecycle.active_execution(true))
            .flatten();
        let claims = self.lifecycle.cancel_active_prompt();
        self.settle_claims_owned(claims).await;
        let mut params = json!({ "sessionId": session_id });
        if let Some((_, generation, request_id)) = managed_run {
            params["_meta"] = json!({
                "peri.generation": generation,
                "peri.requestId": request_id,
            });
        }
        self.transport
            .send_notification("session/cancel", params)
            .await
    }

    /// Cancel a specific background task by task_id.
    pub async fn cancel_bg_task(&self, session_id: &str, task_id: &str) -> Result<Value, AcpError> {
        self.send_raw_request(
            "session/cancel-bg-task",
            json!({ "sessionId": session_id, "taskId": task_id }),
        )
        .await
    }

    /// Kill a workflow run by run_id（Workflow 面板 Enter / workflow/kill_run RPC）。
    /// 与 cancel_bg_task 对 Workflow 类型任务等效：走同一 WorkflowTaskRegistry::kill 通道。
    pub async fn kill_workflow_run(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<Value, AcpError> {
        self.send_raw_request(
            "workflow/kill_run",
            json!({ "sessionId": session_id, "runId": run_id }),
        )
        .await
    }
}
