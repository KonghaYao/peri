//! Implementation of the APIs re-exported by the parent module.

use crate::host::history_v2_load;

use super::{
    history_page, history_window, requests, session_endpoint, AcpError, AcpServerConfig, Arc,
    CancellationToken, ConnectionContext, IncomingMessage, PromptLocks, RequestId,
    ResponseDiagnostics, SharedSessions, Value,
};

pub(in crate::host) fn cleanup_incomplete_session_id(
    result: &Result<Value, AcpError>,
) -> Option<&str> {
    result
        .as_ref()
        .err()
        .and_then(cleanup_incomplete_error_session_id)
}

/// `-32010` 的 cleanup-incomplete 分类：host 在冷恢复回滚排不空会话时保留
/// reservation，并把 `data.reason = "session_cleanup_incomplete"` 与 `data.sessionId`
/// 一起带回。返回被保留的会话 id；这是该 reason 的唯一判定处。
pub(in crate::host) fn cleanup_incomplete_error_session_id(error: &AcpError) -> Option<&str> {
    if error.code != -32010 {
        return None;
    }
    let data = error.data.as_ref()?;
    if data.get("reason").and_then(Value::as_str) != Some("session_cleanup_incomplete") {
        return None;
    }
    data.get("sessionId")
        .and_then(Value::as_str)
        .filter(|session_id| !session_id.is_empty())
}

/// 关闭成功后回收 per-session prompt 锁。
///
/// 只有映射里这一份 Arc 时才能移除：仍有等待者持有时必须复用同一把锁，
/// 同 ID 重开才能与旧等待者继续互斥（#465 验收）。没有等待者的成功关闭
/// 若不移除，同连接轮换 ID 会让锁表只增不减。
async fn retire_prompt_lock_if_idle(prompt_locks: &PromptLocks, session_id: &str) {
    let mut locks = prompt_locks.lock().await;
    if locks
        .get(session_id)
        .is_some_and(|lock| Arc::strong_count(lock) == 1)
    {
        locks.remove(session_id);
    }
}

pub(in super::super) struct ServerLoop<'host> {
    pub(in super::super) transport: &'host Arc<dyn crate::transport::AcpTransport>,
    pub(in super::super) cfg: &'host Arc<AcpServerConfig>,
    pub(in super::super) sessions: &'host SharedSessions,
    pub(in super::super) prompt_locks: &'host PromptLocks,
    pub(in super::super) cont_tx: &'host Arc<
        tokio::sync::mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>,
    >,
    pub(in super::super) connection: &'host Arc<tokio::sync::Mutex<ConnectionContext>>,
    pub(in super::super) connection_cancellation: &'host CancellationToken,
    /// 进入会话时的恢复协调（设计 §3/§4）：只由 setup 请求触发，启动延后到响应之后。
    pub(in super::super) recovery: &'host super::super::recovery::HostSessionRecovery,
}

impl ServerLoop<'_> {
    pub(in super::super) async fn run(&self) {
        let mut started = false;
        while let Some(msg) = self.transport.recv().await {
            match &msg {
                IncomingMessage::Request { id, method, .. } if method == "initialize" => {
                    if started {
                        let _ = self
                            .transport
                            .send_response(
                                id.clone(),
                                Err(AcpError::new(-32600, "Connection already initialized")),
                            )
                            .await;
                        continue;
                    }
                }
                IncomingMessage::Request { id, .. } => {
                    if !self.connection.lock().await.is_initialized() {
                        let _ = self
                            .transport
                            .send_response(
                                id.clone(),
                                Err(AcpError::new(-32600, "ACP v2 initialize required")),
                            )
                            .await;
                        continue;
                    }
                    started = true;
                }
                IncomingMessage::Notification { .. } => {
                    if !self.connection.lock().await.is_initialized() {
                        continue;
                    }
                }
                IncomingMessage::Response { .. } => {}
            }
            match msg {
                IncomingMessage::Request { id, method, params } => match method.as_str() {
                    crate::host::stdio::v2::INPUT
                    | crate::host::stdio::v2::WITHDRAW
                    | crate::host::stdio::v2::CANCEL
                        if self.transport.owns_stdio_requests() =>
                    {
                        self.handle_stdio_input(id, &method, params).await;
                    }
                    crate::host::stdio::v2::CLOSE if self.transport.owns_stdio_requests() => {
                        self.handle_stdio_close(id, params).await;
                    }
                    crate::host::stdio::v2::SESSION_LIST
                        if self.transport.owns_stdio_requests() =>
                    {
                        let result = crate::host::stdio::v2::list::handle(self.cfg, &params).await;
                        let _ = self.transport.send_response(id, result).await;
                    }
                    "_peri/turn" => self.spawn_prompt(id, params).await,
                    "_peri/workspace/targets" | "_peri/workspace/switch" => {
                        self.spawn_workspace_request(id, method, params).await;
                    }
                    "peri/mcp/control" => self.spawn_mcp_control(id, params).await,
                    "session/input/snapshot" | "_peri/cron_activity" => {
                        self.spawn_session_io(id, method, params).await;
                    }
                    // 取消可能等待外部 owner 的 RPC。只做短锁存在性校验，执行放到
                    // 请求 task，避免接收循环被取消等待占住。
                    "session/cancel-bg-task" => {
                        self.spawn_cancel_bg_task(id, params).await;
                    }
                    // MCP Apps：七个新方法 + 旧 4 名薄别名（同一执行链，见
                    // `host/mcp_apps.rs`）。新方法一律按 `sessionId` 定位会话环境。
                    "peri/mcp/apps/list"
                    | "peri/mcp/apps/attach"
                    | "peri/mcp/apps/request"
                    | "peri/mcp/apps/cancel"
                    | "peri/mcp/apps/detach"
                    | "peri/mcp/apps/close"
                    | "peri/mcp/apps/rerun"
                    | "peri/mcp/open"
                    | "peri/mcp/app"
                    | "peri/mcp/resource"
                    | "peri/mcp/invoke" => {
                        self.spawn_mcp_apps_request(id, method, params).await;
                    }
                    // History V2 只读 RPC：在 initialize 之后、会话生命周期路由之前分流。
                    m if m == peri_acp_types::history_v2::HISTORY_METHOD => {
                        self.handle_history_request(id, params).await;
                    }
                    _ => self.dispatch_request(id, method, params).await,
                },
                IncomingMessage::Notification { method, params } => {
                    self.dispatch_notification(method, params).await;
                }
                IncomingMessage::Response { .. } => {
                    // Responses are routed internally by the transport's pending map.
                }
            }
        }
    }

    pub(super) async fn dispatch_request(&self, id: RequestId, method: String, params: Value) {
        // History V2 initial 的响应预算需要按实际请求 id 计入 JSON-RPC 包络；
        // `diagnostics` 会取走 id，因此先量。
        let response_envelope_bytes = super::super::diagnostics::response_envelope_bytes(&id);
        let diagnostics = ResponseDiagnostics::new(id, &method, &params);
        let transport = self.transport;
        let cfg = self.cfg;
        let sessions = self.sessions;
        let connection = self.connection;
        // 本连接的协商事实：一次请求取一份（短锁，不跨派发持锁），路由里按连接分流的判定
        // 只读它——`caps()` 是展示判据、注册表是进程/会话级的，都不能回答「当前连接声明了
        // 什么」（REQ §5.3）。History V2 服务与连接同生命周期，initial 的重放账本也在这里。
        let (connection_facts, connection_history_v2) = {
            let connection = connection.lock().await;
            (connection.facts(), connection.history_v2.clone())
        };
        // Child browsing is read-only even when the child has no ACP SessionState.
        // Route it before all session lifecycle and execution setup paths.
        if matches!(
            method.as_str(),
            "session/history/child" | "session/history/child/body"
        ) {
            let result = if !connection_facts.history_window_v1 {
                Err(history_window::window_error(
                    peri_acp_types::history_window::HistoryWindowError::NotNegotiated,
                ))
            } else {
                let window_connection = history_window::WindowConnection::new(
                    connection_facts.connection_id.clone(),
                    Arc::new(history_window::TransportWindowSink::new(Arc::clone(
                        self.transport,
                    ))),
                );
                tokio::select! {
                    biased;
                    _ = self.connection_cancellation.cancelled() => Err(
                        crate::transport::types::AcpError::new(-32800, "request cancelled"),
                    ),
                    result = async {
                        if method == "session/history/child/body" {
                            history_window::child::handle_body(cfg, sessions, &params,
                                &connection_facts.connection_id).await
                        } else {
                            history_window::child::handle(cfg, sessions, &connection_facts.caps,
                                &params, &window_connection).await
                        }
                    } => result,
                }
            };
            let _ = diagnostics.send(transport.as_ref(), result).await;
            return;
        }
        // History V2 initial：在生命周期装配之前解析。V2 连接缺 meta、混入旧顶层私有字段、
        // 未协商却带 initial 都在这里显式拒绝，不进入会话恢复路径。
        let replay = if method == "session/resume" {
            match super::super::replay_requested(&params) {
                Ok(value) => value,
                Err(error) => {
                    let _ = diagnostics.send(transport.as_ref(), Err(error)).await;
                    return;
                }
            }
        } else {
            false
        };
        let history_load = if replay {
            match history_v2_load::parse(&params, &connection_facts) {
                Ok(Some(request)) => Some(request),
                Ok(None) => None,
                Err(error) => {
                    let _ = diagnostics.send(transport.as_ref(), Err(error)).await;
                    return;
                }
            }
        } else {
            None
        };
        // 本次 load 是否携带 History V2 initial：决定后续 recovery 元数据是否受
        // `maxResponseBytes` 约束。
        let history_v2_load_requested = history_load.is_some();
        let history_max_response_bytes = connection_facts
            .caps
            .history_v2
            .as_ref()
            .map(|capability| capability.limits.max_response_bytes);
        // `session/history/body`：V1 正文分块，不进入生命周期路由。
        if method == "session/history/body" {
            let result = if !connection_facts.history_window_v1 {
                Err(history_window::window_error(
                    peri_acp_types::history_window::HistoryWindowError::NotNegotiated,
                ))
            } else {
                tokio::select! {
                    biased;
                    _ = self.connection_cancellation.cancelled() => Err(
                        crate::transport::types::AcpError::new(-32800, "request cancelled"),
                    ),
                    result = history_window::handle_body_chunk(
                        cfg,
                        sessions,
                        &params,
                        &connection_facts.connection_id,
                    ) => result,
                }
            };
            let _ = diagnostics.send(transport.as_ref(), result).await;
            return;
        }
        let closed_session_id = matches!(method.as_str(), "session/close" | "session/delete")
            .then(|| super::super::extract_session_id(&params, "").to_string())
            .filter(|session_id| !session_id.is_empty());
        // 历史分页：模式在进入生命周期路由**之前**解析（REQ §5.1）。带 cursor 的 load 是
        // 只读浏览——不取执行生命周期锁、不装配、不广播；非法参数与未协商能力都在这里
        // 明确拒绝，绝不降级成初始 load。
        if replay || method == "_peri/history/read" {
            let caps = connection_facts.caps.clone();
            match history_page::classify(
                &params,
                connection_facts.history_pagination,
                connection_facts.history_window_v1,
            ) {
                Ok(
                    history_page::SessionLoadMode::HistoryPage(_)
                    | history_page::SessionLoadMode::HistoryWindow { .. },
                ) if replay => {
                    let _ = diagnostics
                        .send(
                            transport.as_ref(),
                            Err(AcpError::new(-32602, "Use _peri/history/read for browsing")),
                        )
                        .await;
                    return;
                }
                Ok(history_page::SessionLoadMode::HistoryPage(request)) => {
                    let result = history_page::handle_page(cfg, sessions, &caps, &request).await;
                    let _ = diagnostics.send(transport.as_ref(), result).await;
                    return;
                }
                Ok(history_page::SessionLoadMode::HistoryWindow {
                    session_id,
                    request,
                }) => {
                    let window_connection = history_window::WindowConnection::new(
                        connection_facts.connection_id.clone(),
                        Arc::new(history_window::TransportWindowSink::new(Arc::clone(
                            self.transport,
                        ))),
                    );
                    let result = tokio::select! {
                        biased;
                        _ = self.connection_cancellation.cancelled() => Err(
                            crate::transport::types::AcpError::new(-32800, "request cancelled"),
                        ),
                        result = history_window::handle(
                            cfg, sessions, &caps, &session_id, request, &window_connection,
                        ) => result,
                    };
                    let _ = diagnostics.send(transport.as_ref(), result).await;
                    return;
                }
                Ok(history_page::SessionLoadMode::InitialLoad) if !replay => {
                    let _ = diagnostics
                        .send(
                            transport.as_ref(),
                            Err(AcpError::new(
                                -32602,
                                "Missing history page or window request",
                            )),
                        )
                        .await;
                    return;
                }
                Ok(history_page::SessionLoadMode::InitialLoad) => {}
                Err(error) => {
                    let _ = diagnostics.send(transport.as_ref(), Err(error)).await;
                    return;
                }
            }
        }
        // 只读历史已经返回；setup gate 必须早于声明校验和环境装配。
        let mut setup_reservation = match connection
            .lock()
            .await
            .reserve_session_setup_for(&method, &params)
        {
            Ok(reservation) => reservation,
            Err(error) => {
                let _ = diagnostics.send(transport.as_ref(), Err(error)).await;
                return;
            }
        };
        if matches!(
            method.as_str(),
            "session/new" | "session/fork" | "session/resume"
        ) {
            let registry = connection.lock().await.acp_mcp.clone();
            let owner = if matches!(method.as_str(), "session/resume") {
                params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
            } else {
                ""
            };
            if let Err(error) = requests::acp_mcp::validate_declarations(&registry, &params, owner)
            {
                let _ = diagnostics.send(transport.as_ref(), Err(error)).await;
                return;
            }
        }
        let lifecycle_lock = if matches!(
            method.as_str(),
            "session/resume"
                | "session/fork"
                | "session/rewind"
                | "session/close"
                | "session/delete"
        ) {
            let lifecycle_session_id = super::super::extract_session_id(&params, "").to_owned();
            let mut close_gate = false;
            if matches!(method.as_str(), "session/close" | "session/delete") {
                // 关闭要取得生命周期锁，必须先让在飞 turn 停下来：中断面与
                // `session/cancel` 相同（本轮根令牌 + Cascade 子 agent）。等锁期间
                // 只置可逆的准入闸门 `close_in_flight`（排队中的 prompt 不得抢在
                // 关闭之前拿锁）；`closing` 与 `pre_close_session` 属于已成立的关闭
                // 事实，只允许在 `close_session` 确认持久化关闭意图之后设置。
                // 锁超时/存储失败时客户端收到关闭失败，会话必须仍可续聊（#196）。
                {
                    let mut states = sessions.lock().await;
                    if let Some(state) = states.get_mut(&lifecycle_session_id) {
                        state.close_in_flight += 1;
                        close_gate = true;
                        if let Some(token) = &state.cancel_token {
                            token.cancel();
                        }
                    }
                }
                if let Some(runtime) = cfg.session_manager.get_session(&lifecycle_session_id) {
                    runtime.cancel_cascade_children();
                }
            }
            let lock = self
                .prompt_locks
                .lock()
                .await
                .entry(lifecycle_session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone();
            if matches!(method.as_str(), "session/close" | "session/delete") {
                let acquired =
                    peri_time::timeout(std::time::Duration::from_secs(5), lock.lock_owned())
                        .await
                        .ok();
                if close_gate {
                    // 等锁结束即撤下临时闸门：关闭成功时会话已被移除；失败时
                    // 新执行入口恢复准入，会话仍可续聊（#196）。
                    let mut states = sessions.lock().await;
                    if let Some(state) = states.get_mut(&lifecycle_session_id) {
                        state.close_in_flight = state.close_in_flight.saturating_sub(1);
                    }
                }
                match acquired {
                    Some(guard) => Some(guard),
                    None => {
                        let _ = diagnostics
                            .send(
                                transport.as_ref(),
                                Err(crate::transport::types::AcpError::new(
                                    -32010,
                                    "Session close incomplete: active execution has not stopped",
                                )),
                            )
                            .await;
                        return;
                    }
                }
            } else {
                match lock.try_lock_owned() {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        let _ = diagnostics
                            .send(
                                transport.as_ref(),
                                Err(crate::transport::types::AcpError::new(
                                    -32010,
                                    "Session is executing; retry after the current turn",
                                )),
                            )
                            .await;
                        return;
                    }
                }
            }
        } else {
            None
        };
        // V2 initial 的实时流：响应发送成功后才 flush 暂停期缓冲；失败则关闭未发布的流。
        let mut live_v2_initial: Option<(String, Arc<crate::host::live_delivery::LiveDelivery>)> =
            None;
        // initial 交付失败但冷恢复已发布并保留的会话：错误响应不提交 setup，
        // 仍需为它补齐任务绑定与在线 endpoint。
        let mut retained_cold_load: Option<String> = None;
        let mut result = if requests::session_io::handles(&method) {
            let prepared = {
                let sessions = sessions.lock().await;
                requests::session_io::prepare(&method, &params, cfg, &sessions)
            };
            match prepared {
                Ok(prepared) => {
                    let local = prepared
                        .as_ref()
                        .map(|environment| &environment.cfg)
                        .unwrap_or(cfg);
                    requests::session_io::handle(&method, &params, local, transport).await
                }
                Err(error) => Err(error),
            }
        } else if replay {
            // 分阶段 load：DB/资源 I/O 在全局 sessions 锁之外；内部只做短锁读写。
            let load_session_id = super::super::extract_session_id(&params, "").to_string();
            let existed_before =
                !load_session_id.is_empty() && sessions.lock().await.contains_key(&load_session_id);
            let history = match history_load {
                Some(request) => {
                    let live = { self.connection.lock().await.live.clone() };
                    live_v2_initial = Some((
                        super::super::extract_session_id(&params, "").to_string(),
                        Arc::clone(&live),
                    ));
                    Some(history_v2_load::LoadInitial {
                        request,
                        service: connection_history_v2.clone(),
                        limits: history_v2_load::limits(&connection_facts),
                        live,
                        envelope_bytes: response_envelope_bytes,
                    })
                }
                None => None,
            };
            let result = requests::session_lifecycle::handle_load_shared(
                &params,
                cfg,
                sessions,
                transport,
                connection_facts.clone(),
                history,
            )
            .await;
            if result.is_err() && !existed_before {
                retained_cold_load = Some(load_session_id);
            }
            result
        } else if method == "session/resume" {
            let result = requests::session_lifecycle::handle_resume_shared(
                &params, cfg, sessions, transport,
            )
            .await;
            // 恢复会话后不得继承其他连接的实时投递身份：标准连接一律撤销；
            // V2 连接只有注册表属于本连接时才保留（resume 不建立新流）。
            if result.is_ok() {
                let session_id = super::super::extract_session_id(&params, "").to_string();
                if connection_facts.history_v2 {
                    super::super::live_delivery::detach_unless_owned_by(
                        sessions,
                        &session_id,
                        &connection_facts.connection_id,
                    )
                    .await;
                } else {
                    super::super::live_delivery::detach_session(sessions, &session_id).await;
                }
            }
            result
        } else if method == "session/fork" {
            requests::session_lifecycle::handle_fork_shared(&params, cfg, sessions, transport).await
        } else {
            let mut sessions = sessions.lock().await;
            super::super::handle_request_for_connection(
                &method,
                &params,
                cfg,
                &mut sessions,
                transport,
                connection_facts,
            )
            .await
        };
        drop(lifecycle_lock);
        if result.is_ok() {
            if let Some(session_id) = closed_session_id.as_deref() {
                retire_prompt_lock_if_idle(self.prompt_locks, session_id).await;
            }
        }
        // 进入会话时的恢复（设计 §3/§4）：装配成功后、响应发出前完成准备。
        // 生命周期锁已在上面释放；准备阶段只读范围并接纳提醒，不启动执行。
        // 装配成功 + 恢复准备失败 = 部分成功：历史保留、响应 Ok，结果放 `_meta`。
        let mut recovery_report = None;
        if result.is_ok() && super::super::recovery::wiring::starts_session_recovery(&method) {
            if let Some(session_id) = super::super::recovery::wiring::session_setup(
                &method,
                &params,
                result.as_ref().ok(),
            ) {
                // 视图态只有历史与占用，没有执行环境：保留 load 已附带的只读阻断与
                // 恢复元数据，不进入恢复协调（否则会清掉 executionBlocked）。
                let view_only = {
                    let states = self.sessions.lock().await;
                    states
                        .get(&session_id)
                        .is_some_and(|state| state.is_view_only())
                };
                if view_only {
                    // 不启动恢复；响应与阻断已由只读视图加载写入。
                } else {
                    match super::super::recovery::wiring::enter_recovery(
                        self.recovery,
                        self.sessions,
                        &session_id,
                    )
                    .await
                    {
                        Ok(Some(entered)) => {
                            let view = peri_acp_types::recovery::RecoveryView::from_report(
                                &entered.report,
                            );
                            super::super::recovery::wiring::apply_recovery_execution_block(
                                cfg,
                                &session_id,
                                &view,
                            );
                            super::super::recovery::wiring::attach_recovery_meta(
                                &mut result,
                                &view,
                            );
                            // 冷 child 已装配但还没有运行期绑定：响应后的 launch 启动 child 前
                            // 必须补齐 TaskManager 与在线 endpoint。
                            super::super::recovery::wiring::bind_recovered_sessions(
                                cfg,
                                self.sessions,
                                self.connection,
                                self.transport,
                                &entered.report,
                            )
                            .await;
                            recovery_report = Some(entered);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let view =
                                super::super::recovery::wiring::error_view(&session_id, &error);
                            super::super::recovery::wiring::apply_recovery_execution_block(
                                cfg,
                                &session_id,
                                &view,
                            );
                            super::super::recovery::wiring::attach_recovery_meta(
                                &mut result,
                                &view,
                            );
                        }
                    }
                }
            }
        }
        // recovery 元数据在 initial 预算定长之后才附加；历史首屏必须保留，
        // 可选 recovery 事实不得把整个响应推过协商的 `maxResponseBytes`。
        if history_v2_load_requested {
            if let Some(max_bytes) = history_max_response_bytes {
                if super::super::diagnostics::drop_recovery_meta_if_over_budget(
                    &mut result,
                    max_bytes,
                    response_envelope_bytes,
                ) {
                    tracing::warn!(
                        session_id = super::super::extract_session_id(&params, ""),
                        max_bytes,
                        "session/resume response exceeded maxResponseBytes; dropped recovery metadata"
                    );
                }
            }
        }
        // `session/new` 的进入在响应之后：新 thread 的工作意图恒为库默认的 idle，
        // 不可能有候选；放在响应前只会推迟会话响应（响应必须是首个帧）。
        let new_session_id = if method == "session/new" && result.is_ok() {
            super::super::recovery::wiring::session_setup(&method, &params, result.as_ref().ok())
        } else {
            None
        };
        if result.is_ok() && super::super::user_input::starts_execution(&method) {
            if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
                super::super::user_input::schedule_mailbox(
                    session_id,
                    self.sessions,
                    self.prompt_locks,
                    self.cfg,
                    self.transport,
                    self.cont_tx,
                );
            }
        }
        if method == "initialize" && result.is_ok() {
            // 协商值同时落到**本连接**：进程级 pending_caps 会被下一个连接覆盖，
            // 会话级 registry 会把旧连接的能力带给重连的同一会话。
            //
            // 同输入下本调用与 `handle_initialize` 的协商结果一致，正常不会失败；
            // 若意外失败则 fail-closed：不提交任何 caps，已发送的成功响应保持不变。
            match requests::session_caps::effective_peri_caps(self.cfg, &params) {
                Ok(caps) => connection.lock().await.commit_initialize(caps),
                Err(error) => {
                    tracing::error!(
                        code = error.code,
                        error = %error,
                        "initialize 成功后重复协商失败，未提交连接级 peri caps"
                    );
                }
            }
        }
        if result.is_ok() {
            // 会话级拆除（`session/close` / `session/delete`）：撤销本会话全部 App
            // record 与交付令牌、取消 session 层令牌（已 dispatch 的调用由 invocation
            // owner 收尾）。轮次取消（`session/cancel`）**不**走这里。
            if let Some(session_id) = closed_session_id.as_deref() {
                // History V2 窗口与实时流都不跨连接；只清理本连接上该会话的状态，
                // 不影响其他会话窗口或既有会话语义。
                connection_history_v2.close_session(session_id);
                let live = self.connection.lock().await.live.clone();
                live.close(session_id);
                let environment = sessions
                    .lock()
                    .await
                    .get(session_id)
                    .and_then(|state| state.environment.clone());
                let relay = environment
                    .as_ref()
                    .and_then(|env| env.cfg.mcp_apps_relay.clone())
                    .or_else(|| cfg.mcp_apps_relay.clone());
                if let Some(relay) = relay {
                    relay.close_session(session_id);
                }
            }
        }
        let setup_session_id =
            super::super::recovery::wiring::session_setup(&method, &params, result.as_ref().ok());
        // initial 交付失败但冷恢复已保留会话：错误响应不提交 setup reservation，
        // 但服务端已绑定该会话，仍需补齐任务绑定与在线 endpoint（重试成功会再走
        // 一次幂等绑定）。仅认 History 领域失败，避免并发 load 抢发布时误绑。
        let retained_binding = if setup_session_id.is_none()
            && result.as_ref().err().is_some_and(history_initial_failure)
        {
            match retained_cold_load.as_deref() {
                Some(session_id) => {
                    if sessions.lock().await.contains_key(session_id) {
                        Some(session_id.to_owned())
                    } else {
                        None
                    }
                }
                None => None,
            }
        } else {
            None
        };
        // 会话级 endpoint 注册（审查中 3①）：**连接归属是会话，不是某一轮**。
        // `session/new` / `session/fork` / `session/resume` 建立会话后
        // 立刻把当前连接登记为在线 endpoint，否则「会话建立后从未 prompt」的连接在调度
        // 触发审批时不可达（弹窗退化为「未获批准」）。`session/fork` 同样派生**新**会话
        // id（`session_setup`），漏掉它等于 fork 出来的会话没有在线 endpoint。
        // `session/resume` 无论是否回放都需要注册 endpoint。
        // 注册幂等（同一连接重复注册保留首次纪元），与 `spawn_prompt` 的注册点不冲突。
        if let Some(session_id) = setup_session_id.as_deref().or(retained_binding.as_deref()) {
            // `session/resume` 和 `session/fork` 走分阶段恢复路径，不经
            // `handle_request_for_connection`；这里补齐会话任务绑定，否则恢复后
            // 的 MCP 工具调用会因 "session task manager unavailable" 全部失败。
            let environment = sessions
                .lock()
                .await
                .get(session_id)
                .and_then(|state| state.environment.clone());
            let local = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);
            requests::bind_session_tasks(session_id, local, transport);
            if matches!(
                method.as_str(),
                "session/new" | "session/fork" | "session/resume"
            ) {
                session_endpoint::register_session_endpoint(
                    self.sessions,
                    session_id,
                    self.connection,
                    self.transport,
                )
                .await;
            }
        }
        let response_succeeded = result.is_ok();
        let cleanup_incomplete_session_id =
            cleanup_incomplete_session_id(&result).map(str::to_owned);
        let response_sent = diagnostics.send(transport.as_ref(), result).await.is_ok();
        if response_sent {
            if response_succeeded {
                if let (Some(reservation), Some(session_id)) =
                    (setup_reservation.take(), setup_session_id.as_deref())
                {
                    reservation.commit(session_id);
                }
                if let Some(session_id) = closed_session_id.as_deref() {
                    connection.lock().await.release_current_session(session_id);
                }
            } else if let (Some(reservation), Some(session_id)) = (
                setup_reservation.take(),
                cleanup_incomplete_session_id.as_deref(),
            ) {
                // Cleanup owner 是唯一错误响应绑定例外：客户端必须显式 close 它，
                // 不能在未排空 A 时让同一连接继续 setup B。
                reservation.commit(session_id);
            }
        }
        // 首屏响应先入通道，随后才补发 load 期间缓冲的实时更新。排空按批进行：
        // 排空期间新事件继续入缓冲，因此不会越过已分配序号但尚未发送的批次。
        let v2_initial_ok = live_v2_initial.is_some() && response_succeeded;
        if let Some((session_id, live)) = live_v2_initial {
            if v2_initial_ok && response_sent {
                flush_live_updates(&live, &session_id, transport, true).await;
            } else {
                // initial 未发布：候选期更新已并回旧流，先补发；从未发布首屏的暂停流
                // 仍按既有语义关闭。
                flush_live_updates(&live, &session_id, transport, false).await;
                live.close_if_paused(&session_id);
            }
        }
        // 恢复的启动门：响应已发出才放行执行；发送失败则丢弃本次启动资格。
        match (response_sent, recovery_report.take()) {
            (true, Some(entered)) => self.recovery.launch(&entered.report).await,
            (false, Some(entered)) => self.recovery.discard(&entered),
            _ => {}
        }
        if response_sent {
            // 新建会话的进入只可能是空范围：结果不需要启动，失败只记日志。
            if let Some(session_id) = new_session_id.as_deref() {
                if let Err(error) = super::super::recovery::wiring::enter_recovery(
                    self.recovery,
                    self.sessions,
                    session_id,
                )
                .await
                {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %error,
                        "new session recovery entry failed"
                    );
                }
            }
            if let Some(session_id) = setup_session_id {
                let environment = sessions
                    .lock()
                    .await
                    .get(&session_id)
                    .and_then(|state| state.environment.clone());
                let local = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);
                if method == "session/new" {
                    requests::session_lifecycle::after_new_response(local, transport, &session_id)
                        .await;
                }
                // 会话 setup 声明的 acp 型 MCP server：响应之后才受理，客户端此时
                // 已拿到会话结果，后续 `mcp/message`（只带 serverId）才有确定的归属方。
                let registry = self.connection.lock().await.acp_mcp.clone();
                requests::acp_mcp::attach_session_servers(
                    registry,
                    local,
                    transport,
                    &params,
                    &session_id,
                );
            }
        }
    }
}

/// History V2 initial 的领域失败：`data.effect` 是 `HistoryErrorData` 的必填部分。
fn history_initial_failure(error: &crate::transport::types::AcpError) -> bool {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("effect"))
        .and_then(|effect| effect.get("history"))
        .is_some()
}

/// 按批排空 History V2 实时缓冲，直到一次空批确认排空。
///
/// `resume_paused=true` 用于 initial 成功后恢复首屏边界；`false` 只补发 initial 失败
/// 时并回旧流的候选更新，从未发布首屏的暂停流留给调用方关闭。
async fn flush_live_updates(
    live: &crate::host::live_delivery::LiveDelivery,
    session_id: &str,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    resume_paused: bool,
) {
    loop {
        let batch = if resume_paused {
            live.resume_and_take(session_id)
        } else {
            live.drain_flushing(session_id)
        };
        if batch.is_empty() {
            return;
        }
        for payload in batch {
            if let Err(error) = transport.send_notification("session/update", payload).await {
                tracing::warn!(
                    session_id,
                    error = %error,
                    "history v2 live flush failed; closing delivery stream"
                );
                live.close(session_id);
                return;
            }
        }
    }
}
