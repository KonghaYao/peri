//! -p/--print 非交互模式：经 ACP ephemeral session 单轮问答后自动退出。
//!
//! 3.0 归位（`docs/top-level.md` §8）：print = 同层轻量渲染客户端（无界面，
//! 输出文本），经 ACP 走 ephemeral session（不造 sessionless）。本模块不再
//! 直连 `run_session_loop`；host 装配复用 `peri_acp::host::assemble`（与 TUI
//! 同源，不复制），执行路径与 TUI 完全一致（session/new → prompt → 事件收集
//! → close）。

use std::sync::Arc;

use crate::cli_args::OutputFormat;
use agent_client_protocol_schema::v2::StopReason;
use anyhow::Result;
use peri_acp::host::assemble::HostAssemblyInput;

use peri_acp_types::interaction::UnansweredCause;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session_store::SessionStoreDeployment;
use peri_tui::acp_client::AcpDeployment;
use peri_tui::acp_client::AcpNotification;
use peri_tui::acp_client::AcpTuiClient;
use serde_json::{Value, json};

fn load_print_config_source(
    settings_path: Option<&str>,
) -> Result<Arc<peri_tui::config::ConfigSource>> {
    let source = match settings_path {
        Some(path) => {
            let p = std::path::Path::new(path);
            if p.exists() {
                peri_tui::config::ConfigSource::load_standalone(p.to_path_buf())?
            } else {
                let _: serde_json::Value = serde_json::from_str(path)
                    .map_err(|e| anyhow::anyhow!("--settings 不是有效文件路径或 JSON: {e}"))?;
                let cwd = std::env::current_dir()?;
                peri_tui::config::ConfigSource::load_standalone_inline_at(
                    &cwd,
                    peri_tui::config::config_path(),
                    path.to_owned(),
                )?
            }
        }
        None => peri_tui::config::ConfigSource::load_lenient(),
    };
    Ok(Arc::new(source))
}

/// -p 模式执行入口
#[allow(clippy::too_many_arguments)]
pub async fn run_print(
    prompt: Option<String>,
    output_format: Option<String>,
    max_turns: Option<u32>,
    bare: bool,
    model_override: Option<String>,
    effort_override: Option<String>,
    permission_mode_str: Option<String>,
    skip_permissions: bool,
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
    settings_path: Option<String>,
    cwd: Option<String>,
    session_store: SessionStoreDeployment,
) -> Result<()> {
    let fmt: OutputFormat = match output_format.as_deref() {
        Some(s) => s.parse().map_err(|e: String| anyhow::anyhow!(e))?,
        None => OutputFormat::Text,
    };

    let prompt_text = match prompt {
        Some(p) => p,
        None => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf.trim().to_string()
        }
    };

    if prompt_text.is_empty() {
        anyhow::bail!("无输入 prompt。用法: peri -p \"你的问题\" 或 echo \"问题\" | peri -p");
    }

    // 这些开关当前在 print 路径没有消费方；静默忽略会让调用方以为限制已经生效，
    // 因此显式拒绝而不是继续忽略。
    let unimplemented = unimplemented_print_flags(
        effort_override.as_deref(),
        &allowed_tools,
        &disallowed_tools,
    );
    if !unimplemented.is_empty() {
        anyhow::bail!(
            "print 模式（-p）尚未实现这些开关：{}。它们当前没有消费方，静默忽略会让调用方以为限制已生效，故显式拒绝；请去掉参数后重试。",
            unimplemented.join(", ")
        );
    }

    let _telemetry = peri_acp::telemetry::init_tracing("peri-print");
    let model_transport_route = peri_acp::provider::transport_route::from_environment()?;

    // `--max-turns` 是唯一例外：外部评测 harness 固定传入该参数，拒绝会让整条任务
    // 在启动前失败。这里接受参数但不实现限制（语义迭代预算另立），只在日志中标记
    // 未生效，避免调用方误以为轮数受控。
    if let Some(turns) = max_turns {
        tracing::warn!(
            max_turns = turns,
            "print 模式尚未实现 --max-turns：参数已接受，但不限制语义迭代次数"
        );
    }

    // 加载配置（经 ConfigSource 承载读写路径决策，与 TUI 同源；print 模式
    // 无保存，但装配面需要一致的来源语义）：
    // - --settings：指定文件整体生效（单文件来源，不合并全局/工作区）
    // - 默认：全局 + 工作区分层合并（load_lenient 保持迁移前
    //   `load().unwrap_or_default()` 的容错语义）
    let config_source = load_print_config_source(settings_path.as_deref())?;
    let peri_config = config_source.loaded_merged();

    // 构建 provider
    let provider =
        peri_tui::app::agent::LlmProvider::from_source(&config_source).ok_or_else(|| {
            anyhow::anyhow!("未配置 LLM provider。请在 settings 中配置 provider 和模型档位")
        })?;

    // --model 覆盖
    let provider = if let Some(ref model_str) = model_override {
        peri_tui::app::agent::LlmProvider::from_config_for_alias(&peri_config, model_str)
            .unwrap_or(provider)
    } else {
        provider
    };

    let cwd = cwd
        .as_deref()
        .map(|c| std::path::Path::new(c).canonicalize())
        .transpose()?
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        .to_string_lossy()
        .to_string();

    tracing::info!(
        provider = %provider.display_name(),
        model = %provider.model_name(),
        cwd = %cwd,
        output = ?fmt,
        "print mode starting"
    );

    // 权限模式（-p 默认 bypass）
    let permission_mode = if skip_permissions {
        peri_acp_types::permission::PermissionMode::Bypass
    } else if let Some(ref mode_str) = permission_mode_str {
        match mode_str.as_str() {
            "bypass" => peri_acp_types::permission::PermissionMode::Bypass,
            "default" => peri_acp_types::permission::PermissionMode::Default,
            "accept-edit" => peri_acp_types::permission::PermissionMode::AcceptEdit,
            "auto-mode" => peri_acp_types::permission::PermissionMode::AutoMode,
            _ => peri_acp_types::permission::PermissionMode::Bypass,
        }
    } else {
        peri_acp_types::permission::PermissionMode::Bypass
    };
    let shared_permission = peri_acp_types::permission::SharedPermissionMode::new(permission_mode);

    // thread 存储（经 Resources 门面）——协议面输入，ACP host 的 ephemeral
    // session 需要；middlewares 具体实现（CronScheduler / McpClientPool / 插件
    // 数据等）由 ACP Host 装配面内部构造（§0 依赖方向）。
    // 定位描述由入口归一，本函数不重新解释存储位置；默认或显式定位失败都经 `?` 传播 exit 1。
    let resources = peri_resources::Resources::open_deployment(&session_store)
        .await
        .map_err(|e| anyhow::anyhow!("无法初始化 Resources 层: {e}"))?;
    // 业务句柄进宿主配置，部署关闭权留在部署这一侧（随配置交给宿主，排空后关闭）。
    let (session_resources, session_store_shutdown) = resources.into_parts();

    // ── ACP host 装配（与 TUI 同源，见 peri_acp::host::assemble）──
    let mut host_config = peri_acp::host::assemble::assemble_server_config(HostAssemblyInput {
        provider: provider.clone(),
        peri_config: Arc::new(parking_lot::RwLock::new(peri_config)),
        config_source: config_source.clone(),
        permission_mode: shared_permission,
        session_resources: session_resources.clone(),
        workspace_id: None,
        session_store_shutdown: Some(Box::new(session_store_shutdown)),
        cwd: cwd.clone(),
        bare,
        workspace_remote: false,
        // print 不是 cold 代理宿主：远端 workspace 按既有语义启动期探测。
        lazy_workspace: false,
        // print 无 tick 语义（迁移前 print 路径无每秒 tick，行为零变化）。
        drive_cron_tick: false,
        builtin_assembly_mode: None,
        // 顶层装配不构造 builtin 上下文：session 级 workspace 输入由每 session 的
        // 会话环境装配产生（AW3-11）。
        workspace_input: None,
        // 资源面输入同为会话级（见上）：顶层装配无会话消费者，保持未接线。
        workspace_resources: None,
        // 同理：workflow 运行时槽位是会话级装配输入（编排状态随会话存在），顶层恒为 `None`。
        workflow_input: None,
        // 顶层装配无会话上下文：A24 关闭集恒为空集（会话装配才从 frozen 派生）。
        builtin_closed: Default::default(),
        // 宿主技能面关闭位与关闭集同源（会话级派生）：顶层装配恒为假。
        skills_face_closed: false,
        plugin_face_closed: false,
        // print 装配点无准备路径提供的插件聚合：按既有语义由装配面自行加载。
        prepared_plugins: None,
        session_mcp_servers: None,
        // TUI/print 不是可信宿主：预留根会话 ID 保持关闭（默认 UUIDv7）。
        reserved_root_session_id: false,
    })
    .await;
    host_config.model_transport_route = model_transport_route;
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (acp_client, notification_tx, mut notification_rx) = AcpTuiClient::new(client_transport);
    let server_transport = Arc::new(server_transport);
    let host = peri_acp::host::spawn_acp_server(server_transport, host_config);

    acp_client.spawn_pump(notification_tx);

    let mut deployment = AcpDeployment::new(acp_client.clone(), host);
    let mut output = PrintOutput::new(fmt);
    let mut stop_reason = None;
    let mut pending_tasks: u32 = 0;
    let operation = async {
        // ── ephemeral session：new → prompt（流式收集事件）→ close ──
        acp_client.initialize_print().await?;
        let session_id = acp_client.new_session(&cwd, None).await?;

        {
            // prompt future 借用 acp_client，收敛在块内以便之后 drop(client)
            let content = MessageContent::text(prompt_text);
            let prompt_fut = acp_client.prompt_with_response(&content, None);
            tokio::pin!(prompt_fut);

            // The reply ends one attempt. Only the print client owns this
            // ephemeral session, so keep servicing it across independent
            // task activations until the host publishes a settled root idle.
            // The pump and the RPC response can arrive in either order.
            let mut idle: Option<(String, bool)> = None;
            let mut deadline = None;
            let handoff_window = print_handoff_window();
            let mut followed = false;
            loop {
                if let Some(reason) = &stop_reason {
                    if *reason != StopReason::EndTurn {
                        break;
                    }
                    if let Some((wire_reason, pending)) = idle.take() {
                        if wire_reason != "end_turn" {
                            pending_tasks =
                                refresh_pending_tasks(&acp_client, &session_id, pending_tasks)
                                    .await;
                            stop_reason =
                                Some(serde_json::from_value(json!({"stopReason":wire_reason}))?);
                            break;
                        }
                        if !pending {
                            if followed || pending_tasks != 0 {
                                pending_tasks =
                                    refresh_pending_tasks(&acp_client, &session_id, pending_tasks)
                                        .await;
                            }
                            break;
                        }
                        followed = true;
                    }
                    if let Some(window) = handoff_window {
                        deadline.get_or_insert_with(|| tokio::time::Instant::now() + window);
                    }
                }
                tokio::select! {
                    biased;
                    res = &mut prompt_fut, if stop_reason.is_none() => {
                        let response = res.map_err(|e| anyhow::anyhow!("_peri/attempt 失败: {e}"))?;
                        pending_tasks = pending_tasks_from_meta(response.meta.as_ref());
                        stop_reason = Some(response.stop_reason);
                    }
                    _ = async { if let Some(at) = deadline { tokio::time::sleep_until(at).await; } }, if deadline.is_some() => {
                        pending_tasks =
                            refresh_pending_tasks(&acp_client, &session_id, pending_tasks).await;
                        // 到窗口上限即交付超时；不按瞬时 unsettled 计数区分分支，
                        // 保留 pendingTasks 供调用方识别未结算任务。
                        stop_reason = Some(serde_json::from_value(json!({
                            "stopReason":"error",
                            "error":{"code":-32000,"message":"print delivery deadline expired"}
                        }))?);
                        break;
                    }
                    notif = notification_rx.recv() => {
                        if let Some(AcpNotification::AgentDone { session_id: owner, stop_reason, pending_continuation, .. }) = &notif
                            && owner == &session_id
                        {
                            idle = Some((stop_reason.clone(), *pending_continuation));
                        }
                        if !consume_print_notification(&acp_client, &mut output, notif).await {
                            anyhow::bail!("_peri/attempt notification channel closed before terminal response");
                        }
                    }
                }
            }
            #[cfg(feature = "test-support")]
            if std::env::var_os("PERI_TEST_PRINT_DIAG").is_some() {
                // Project the session outcome, including subsequent deliveries.
                let mut value = json!(stop_reason);
                if pending_tasks != 0 {
                    value["_meta"]["peri"]["pendingTasks"] = json!(pending_tasks);
                }
                eprintln!("PERI_TEST_PRINT_RESPONSE {value}");
            }
        }

        // 关闭 ephemeral session（释放 host 侧 history/frozen/agent_pool）
        let close_result = acp_client
            .send_raw_request("session/close", json!({ "sessionId": session_id }))
            .await;
        #[cfg(feature = "test-support")]
        if std::env::var_os("PERI_TEST_PRINT_DIAG").is_some() {
            match &close_result {
                Ok(_) => eprintln!("PERI_TEST_SESSION_CLOSE ok"),
                Err(error) => eprintln!("PERI_TEST_SESSION_CLOSE error={error}"),
            }
        }
        close_result.map_err(|_| anyhow::anyhow!("ACP session cleanup failed"))?;
        Ok(())
    };
    let cleanup_result = deployment.run(operation).await;
    // transport close 会唤醒 pump；它独占 notification sender，recv(None)
    // 才证明已经消费全部尾帧，某一时刻 is_empty 不能证明通知已结束。
    drain_print_notifications(&acp_client, &mut output, &mut notification_rx).await;
    if let Some(stop_reason) = stop_reason {
        // result 只在 deployment 已结束后发出；任务终态与清理失败分别表达。
        let cleanup_error = cleanup_result.as_ref().err().map(|_| "ACP cleanup failed");
        output.output_final(stop_reason.clone(), pending_tasks, cleanup_error);
        cleanup_result?;
        require_completed(stop_reason, pending_tasks)
    } else {
        cleanup_result?;
        anyhow::bail!("_peri/attempt ended without a terminal response")
    }
}

/// print 路径已解析但无消费方的开关（有值即需要显式拒绝）。
///
/// `--effort` / `--allowed-tools` / `--disallowed-tools` 只被 CLI 解析与透传，
/// 从未生效；`--max-turns` 同名开关在 TUI 路径同样未实现，但它在 print 路径被
/// 接受（见 `run_print`），因此不在此列。
fn unimplemented_print_flags(
    effort: Option<&str>,
    allowed_tools: &[String],
    disallowed_tools: &[String],
) -> Vec<&'static str> {
    [
        (effort.is_some(), "--effort"),
        (!allowed_tools.is_empty(), "--allowed-tools"),
        (!disallowed_tools.is_empty(), "--disallowed-tools"),
    ]
    .into_iter()
    .filter_map(|(provided, flag)| provided.then_some(flag))
    .collect()
}

// This bound belongs to the one-shot CLI. A task never extends the
// lifetime of an RCRA loop, and additional deliveries do not reset it.
// `PERI_PRINT_HANDOFF_WINDOW_MS` overrides the 120s default; `0` disables
// the wait so print follows the host until it settles.
const PRINT_HANDOFF_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

/// `Some(None)` = valid `0` (window disabled); `None` = invalid value.
fn parse_handoff_window_ms(raw: &str) -> Option<Option<std::time::Duration>> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .map(|ms| (ms > 0).then(|| std::time::Duration::from_millis(ms)))
}

fn resolve_handoff_window(
    test_override: Option<&str>,
    env_override: Option<&str>,
) -> Option<std::time::Duration> {
    #[cfg(feature = "test-support")]
    if let Some(raw) = test_override {
        if let Some(window) = parse_handoff_window_ms(raw) {
            return window;
        }
        tracing::warn!(
            value = %raw,
            "print mode: invalid PERI_TEST_HANDOFF_MAX_WAIT_MS; ignoring"
        );
    }
    #[cfg(not(feature = "test-support"))]
    let _ = test_override;
    match env_override {
        Some(raw) => match parse_handoff_window_ms(raw) {
            Some(window) => window,
            None => {
                tracing::warn!(
                    value = %raw,
                    "print mode: invalid PERI_PRINT_HANDOFF_WINDOW_MS; using 120s default"
                );
                Some(PRINT_HANDOFF_WINDOW)
            }
        },
        None => Some(PRINT_HANDOFF_WINDOW),
    }
}

fn print_handoff_window() -> Option<std::time::Duration> {
    let test_override: Option<String> = {
        #[cfg(feature = "test-support")]
        {
            std::env::var("PERI_TEST_HANDOFF_MAX_WAIT_MS").ok()
        }
        #[cfg(not(feature = "test-support"))]
        {
            None
        }
    };
    let env_override = std::env::var("PERI_PRINT_HANDOFF_WINDOW_MS").ok();
    resolve_handoff_window(test_override.as_deref(), env_override.as_deref())
}

async fn print_unsettled(client: &AcpTuiClient, session: &str) -> Result<u32> {
    let snapshot = client
        .send_raw_request("session/bg-tasks", json!({"sessionId":session}))
        .await?;
    snapshot["unsettled"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| anyhow::anyhow!("invalid session/bg-tasks response"))
}

async fn refresh_pending_tasks(client: &AcpTuiClient, session: &str, fallback: u32) -> u32 {
    match print_unsettled(client, session).await {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!(
                %error,
                "print mode: session/bg-tasks query failed; keeping last pendingTasks count"
            );
            fallback
        }
    }
}

/// 从 ACP 终态 `_meta.peri.pendingTasks` 读取未结算任务数（对象嵌套，
/// 不是点号 key）；缺失或非法值按 0 处理，与 host 只在 pending>0 时写 meta 一致。
fn pending_tasks_from_meta(meta: Option<&serde_json::Map<String, Value>>) -> u32 {
    meta.and_then(|m| m.get("peri"))
        .and_then(|peri| peri.get("pendingTasks"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

fn require_completed(stop_reason: StopReason, pending_tasks: u32) -> Result<()> {
    if pending_tasks > 0 {
        anyhow::bail!("_peri/attempt incomplete: pendingTasks={pending_tasks}")
    }
    if stop_reason == StopReason::EndTurn {
        Ok(())
    } else {
        anyhow::bail!("_peri/attempt incomplete: {}", json!(stop_reason))
    }
}

async fn drain_print_notifications(
    acp_client: &AcpTuiClient,
    output: &mut PrintOutput,
    notification_rx: &mut tokio::sync::mpsc::Receiver<AcpNotification>,
) {
    while let Some(notification) = notification_rx.recv().await {
        consume_print_notification(acp_client, output, Some(notification)).await;
    }
}

/// 消费一条 ACP 通知：流式输出 / 自动批准 / 忽略。返回 `false` 表示通道关闭。
async fn consume_print_notification(
    acp_client: &AcpTuiClient,
    output: &mut PrintOutput,
    notif: Option<AcpNotification>,
) -> bool {
    let Some(notif) = notif else {
        return false;
    };
    match notif {
        AcpNotification::SessionUpdate { params, .. } => {
            if let Some(line) = output.handle_session_update(&params) {
                println!("{line}");
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
        }
        AcpNotification::RequestPermission { owner, params, .. } => {
            auto_approve(acp_client, owner, &params).await;
        }
        AcpNotification::Elicitation { owner, .. } => {
            let _ = acp_client
                .respond_interaction(
                    &owner,
                    print_elicitation_response(),
                    "Cancelled".to_string(),
                )
                .await;
        }
        _ => {}
    }
    true
}

/// 自动批准所有权限请求（等价迁移前 `PrintBroker` 语义：-p 模式无交互）。
async fn auto_approve(
    client: &AcpTuiClient,
    owner: peri_tui::acp_client::InteractionOwner,
    params: &Value,
) {
    use peri_tui::acp_client::interaction_response::{
        permission_cancelled_response, permission_tool_call,
    };
    let Some(tool_call) = permission_tool_call(params) else {
        if let Err(error) = client
            .respond_interaction(
                &owner,
                permission_cancelled_response(),
                "Unsupported permission subject".into(),
            )
            .await
        {
            tracing::warn!(%error, "print mode: permission cancellation failed");
        }
        return;
    };
    let tool_name = tool_call
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    tracing::info!(tool = %tool_name, "print mode: auto-approving permission request");
    let response = print_permission_response();
    if let Err(e) = client
        .respond_interaction(&owner, response, "Allowed once".to_string())
        .await
    {
        tracing::warn!(error = %e, "print mode: auto-approve send_response failed");
    }
}

fn print_permission_response() -> Value {
    peri_tui::acp_client::interaction_response::permission_selected_allow_once_response()
}

/// `-p` 无交互界面：声明「无人可作答」而非裸 cancel，工具据此如实转述。
fn print_elicitation_response() -> Value {
    peri_tui::acp_client::interaction_response::elicitation_unanswered_response(
        UnansweredCause::NonInteractiveClient,
    )
}

/// 事件输出器：消费 ACP 协议化事件（session/update 通知），输出格式与
/// 迁移前 `PrintCollector`（ExecutorEvent 直连）保持一致。
struct PrintOutput {
    fmt: OutputFormat,
    text_buffer: String,
    total_usage: Option<PrintUsage>,
    usage_count: u64,
}

// ACP inputTokens 已含缓存；Claude 形状的三个 input 字段互不重叠。
#[derive(Default, serde::Serialize)]
struct PrintUsage {
    input_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    output_tokens: u64,
}

impl PrintUsage {
    fn from_meta(meta: &Value) -> Option<Self> {
        // 调用收据（`tokensReported=false`）没有 token 数值：不得输出 0 用量行。
        // 防御性显式判断——即使将来宿主在收据里补了别的键，也不能退化成 0。
        if meta.get("tokensReported").and_then(Value::as_bool) == Some(false) {
            return None;
        }
        let total_input = meta.get("inputTokens")?.as_u64()?;
        let cache_read_input_tokens = meta.get("cacheReadTokens").map_or(Some(0), Value::as_u64)?;
        let cache_creation_input_tokens = meta
            .get("cacheCreationTokens")
            .map_or(Some(0), Value::as_u64)?;
        Some(Self {
            input_tokens: total_input
                .checked_sub(cache_read_input_tokens)?
                .checked_sub(cache_creation_input_tokens)?,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            output_tokens: meta.get("outputTokens")?.as_u64()?,
        })
    }

    fn add(&mut self, usage: &Self) {
        self.input_tokens += usage.input_tokens;
        self.cache_read_input_tokens += usage.cache_read_input_tokens;
        self.cache_creation_input_tokens += usage.cache_creation_input_tokens;
        self.output_tokens += usage.output_tokens;
    }
}

impl PrintOutput {
    #[must_use]
    fn new(fmt: OutputFormat) -> Self {
        Self {
            fmt,
            text_buffer: String::new(),
            total_usage: None,
            usage_count: 0,
        }
    }

    /// 处理一条 `session/update` 通知，返回需要立即输出的行（None = 无输出）。
    ///
    /// 提取逻辑与 TUI `kit/acp_notifier.rs` 一致（同一协议化事实源）：
    /// `params.update` 携带 `sessionUpdate` tag；流式 tag 为
    /// `agent_message_chunk` / `tool_call_update`。
    fn handle_session_update(&mut self, params: &Value) -> Option<String> {
        let update = params.get("update")?;
        let tag = update.get("sessionUpdate").and_then(|v| v.as_str())?;
        match tag {
            "usage_update" if self.fmt == OutputFormat::StreamJson => {
                let meta = update.get("_meta")?;
                if meta.get("periReplay").and_then(Value::as_bool) == Some(true) {
                    return None;
                }
                let usage = PrintUsage::from_meta(meta)?;
                self.total_usage
                    .get_or_insert_with(PrintUsage::default)
                    .add(&usage);
                self.usage_count += 1;
                // 每条 canonical LlmCallEnd 只投影一次；独立生成消息 ID，避免
                // 网关缺失或复用 requestId 时评测端按 ID 去重丢失不同调用。
                Some(
                    json!({
                        "type": "assistant",
                        "message": {
                            "id": format!("msg_peri_{}", self.usage_count),
                            "usage": usage,
                        },
                    })
                    .to_string(),
                )
            }
            "agent_message_chunk" => {
                let text = update
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                match self.fmt {
                    OutputFormat::StreamJson => Some(
                        serde_json::to_string(&serde_json::json!({
                            "type": "text",
                            "content": text
                        }))
                        .expect("serializing JSON Value containing only JSON data is infallible"),
                    ),
                    OutputFormat::Text | OutputFormat::Json => {
                        self.text_buffer.push_str(&text);
                        None
                    }
                }
            }
            "tool_call_update"
                if update["title"].is_string()
                    && !matches!(update["status"].as_str(), Some("completed" | "failed")) =>
            {
                if self.fmt == OutputFormat::StreamJson {
                    let tool_call_id = update
                        .get("toolCallId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = update
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let input = update.get("rawInput").cloned().unwrap_or(Value::Null);
                    Some(
                        serde_json::to_string(&serde_json::json!({
                            "type": "tool_use",
                            "id": tool_call_id,
                            "name": name,
                            "input": input,
                        }))
                        .expect("serializing JSON Value containing only JSON data is infallible"),
                    )
                } else {
                    None
                }
            }
            "tool_call_update" => {
                if self.fmt == OutputFormat::StreamJson {
                    let tool_call_id = update
                        .get("toolCallId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let status = update.get("status").and_then(|v| v.as_str());
                    // 仅 completed/failed 视为工具结果；其余状态（in_progress 等）跳过
                    let _ = status.filter(|s| matches!(*s, "completed" | "failed"))?;
                    let output = update.get("rawOutput");
                    let output = match output {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) => serde_json::to_string(v).unwrap_or_default(),
                        None => String::new(),
                    };
                    Some(
                        serde_json::to_string(&serde_json::json!({
                            "type": "tool_result",
                            "id": tool_call_id,
                            "output": output,
                        }))
                        .expect("serializing JSON Value containing only JSON data is infallible"),
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn output_final(
        &self,
        stop_reason: StopReason,
        pending_tasks: u32,
        cleanup_error: Option<&str>,
    ) {
        match self.fmt {
            OutputFormat::Text => println!("{}", self.text_buffer),
            OutputFormat::Json => println!(
                "{}",
                serde_json::to_string_pretty(&self.result(
                    stop_reason,
                    pending_tasks,
                    cleanup_error
                ))
                .expect("serializing the print result JSON Value is infallible")
            ),
            OutputFormat::StreamJson => {
                println!("{}", self.result(stop_reason, pending_tasks, cleanup_error))
            }
        }
    }

    fn result(
        &self,
        stop_reason: StopReason,
        pending_tasks: u32,
        cleanup_error: Option<&str>,
    ) -> Value {
        // `EndTurn` 只表示本轮 loop 退出；未结算后台任务与清理失败都意味着
        // 调用方拿不到完整结果，不能投影为成功。
        let completed =
            stop_reason == StopReason::EndTurn && pending_tasks == 0 && cleanup_error.is_none();
        let mut result = json!({
            "type": "result",
            "stop_reason": json!(stop_reason)["stopReason"],
            "status": if completed { "completed" } else { "incomplete" },
            "is_error": !completed,
            "pending_tasks": pending_tasks,
        });
        match self.fmt {
            OutputFormat::StreamJson => {
                // 没有 provider usage / pricing 时保留未知，不伪装成零消耗。
                result["usage"] = json!(self.total_usage);
                result["total_cost_usd"] = Value::Null;
            }
            OutputFormat::Text | OutputFormat::Json => {
                result["content"] = json!(self.text_buffer);
            }
        }
        if let Some(error) = cleanup_error {
            result["cleanup_error"] = json!(error);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v2::{CreateElicitationResponse, ElicitationAction};
    use agent_client_protocol_schema::v2::{RequestPermissionOutcome, RequestPermissionResponse};

    use super::*;

    /// [回归测试] handoff 窗口支持环境变量覆盖与 0 禁用；非法值回落默认 120s。
    #[test]
    fn test_print_handoff_window_resolution_supports_override_and_disable() {
        let default = std::time::Duration::from_secs(120);
        assert_eq!(
            parse_handoff_window_ms("250"),
            Some(Some(std::time::Duration::from_millis(250)))
        );
        assert_eq!(parse_handoff_window_ms("0"), Some(None));
        assert_eq!(parse_handoff_window_ms("bad"), None);
        assert_eq!(parse_handoff_window_ms("-5"), None);

        assert_eq!(resolve_handoff_window(None, None), Some(default));
        assert_eq!(
            resolve_handoff_window(None, Some("250")),
            Some(std::time::Duration::from_millis(250))
        );
        assert_eq!(resolve_handoff_window(None, Some("0")), None);
        assert_eq!(resolve_handoff_window(None, Some("bad")), Some(default));
        #[cfg(feature = "test-support")]
        {
            assert_eq!(
                resolve_handoff_window(Some("40"), Some("250")),
                Some(std::time::Duration::from_millis(40))
            );
            assert_eq!(resolve_handoff_window(Some("0"), Some("250")), None);
            assert_eq!(
                resolve_handoff_window(Some("bad"), Some("250")),
                Some(std::time::Duration::from_millis(250))
            );
        }
    }

    /// [回归测试] print 路径不得静默忽略未实现的开关：有值即列名，缺省为空；
    /// `--max-turns` 不在其中——评测 harness 固定传入，必须被接受（未实现限制，
    /// 由 `run_print` 记录日志），拒绝会让整条调用在启动前失败。
    #[test]
    fn test_unimplemented_print_flags_lists_only_provided_ones() {
        assert!(unimplemented_print_flags(None, &[], &[]).is_empty());
        let allowed = ["Bash".to_string()];
        let disallowed = ["Edit".to_string()];
        assert_eq!(
            unimplemented_print_flags(Some("high"), &allowed, &disallowed),
            vec!["--effort", "--allowed-tools", "--disallowed-tools"]
        );
    }

    #[test]
    fn v2_tool_updates_emit_one_use_and_one_terminal_result() {
        let mut output = PrintOutput::new(OutputFormat::StreamJson);
        let mut emit = |update: Value| {
            output
                .handle_session_update(&json!({"sessionId":"s", "update":update}))
                .map(|line| serde_json::from_str::<Value>(&line).expect("stream JSON"))
        };
        let mut update = json!({
            "sessionUpdate":"tool_call_update", "toolCallId":"t1",
            "status":"in_progress", "name":"Read", "title":"Read", "rawInput":{"path":"demo"}
        });
        assert_eq!(
            emit(update.clone()),
            Some(json!({
                "type":"tool_use", "id":"t1", "name":"Read", "input":{"path":"demo"}
            }))
        );
        let progress =
            json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress"});
        assert!(emit(progress).is_none());
        update["status"] = json!("completed");
        update["rawOutput"] = json!("done");
        assert_eq!(
            emit(update),
            Some(json!({"type":"tool_result","id":"t1","output":"done"}))
        );
    }

    /// [回归测试] 临时空队列之后才到达的尾帧仍须进入最终输出。
    #[tokio::test]
    async fn test_print_drain_waits_for_sender_close_and_keeps_tail_events() {
        for fmt in [OutputFormat::Json, OutputFormat::StreamJson] {
            let (transport, _server) = peri_acp::transport::mpsc::mpsc_transport_pair();
            let (client, sender, mut receiver) = AcpTuiClient::new(transport);
            let mut output = PrintOutput::new(fmt);
            {
                let drain = drain_print_notifications(&client, &mut output, &mut receiver);
                tokio::pin!(drain);
                tokio::select! {
                    biased;
                    () = &mut drain => panic!("sender 尚存时不能把暂时空队列当作结束"),
                    () = std::future::ready(()) => {}
                }
                for update in [
                    json!({"sessionUpdate": "agent_message_chunk", "content": {"text": "tail"}}),
                    json!({"sessionUpdate": "usage_update", "_meta": {"inputTokens": 42, "outputTokens": 7}}),
                ] {
                    sender
                        .send(AcpNotification::SessionUpdate {
                            session_id: "s1".into(),
                            params: json!({"sessionId": "s1", "update": update}),
                        })
                        .await
                        .expect("print drain waits for sender close and keeps tail events: fixture task and request must complete successfully");
                }
                drop(sender);
                drain.await;
            }
            let result = output.result(StopReason::EndTurn, 0, None);
            if fmt == OutputFormat::Json {
                assert_eq!(result["content"], "tail");
            } else {
                assert_eq!(result["usage"]["input_tokens"], 42);
                assert_eq!(result["usage"]["output_tokens"], 7);
            }
            client.close();
        }
    }

    /// [回归测试] ACP 成功响应中的非成功终态不可投影为成功 result。
    #[test]
    fn test_print_result_preserves_incomplete_stop_reasons() {
        for stop_reason in [
            StopReason::Cancelled,
            StopReason::MaxTokens,
            StopReason::MaxTurnRequests,
            StopReason::Refusal,
        ] {
            for fmt in [OutputFormat::Json, OutputFormat::StreamJson] {
                let output = PrintOutput::new(fmt);
                let result = output.result(stop_reason.clone(), 0, None);
                assert_eq!(result["stop_reason"], json!(stop_reason)["stopReason"]);
                assert_eq!(result["status"], "incomplete");
                assert_eq!(result["is_error"], true);
                assert!(require_completed(stop_reason.clone(), 0).is_err());
            }
        }
    }

    #[test]
    fn test_print_result_treats_pending_tasks_as_incomplete() {
        for fmt in [OutputFormat::Json, OutputFormat::StreamJson] {
            let output = PrintOutput::new(fmt);
            let result = output.result(StopReason::EndTurn, 1, None);
            assert_eq!(result["stop_reason"], "end_turn");
            assert_eq!(result["status"], "incomplete");
            assert_eq!(result["is_error"], true);
            assert_eq!(result["pending_tasks"], 1);
            assert!(require_completed(StopReason::EndTurn, 1).is_err());
        }
    }

    #[test]
    fn test_pending_tasks_from_meta_reads_nested_object() {
        let meta: serde_json::Map<String, Value> =
            serde_json::from_value(json!({"peri": {"pendingTasks": 3}})).expect("pending tasks from meta reads nested object: fixture JSON must match the expected schema");
        assert_eq!(pending_tasks_from_meta(Some(&meta)), 3);
        let flat: serde_json::Map<String, Value> =
            serde_json::from_value(json!({"peri.pendingTasks": 3})).expect("pending tasks from meta reads nested object: fixture JSON must match the expected schema");
        assert_eq!(pending_tasks_from_meta(Some(&flat)), 0);
        assert_eq!(pending_tasks_from_meta(None), 0);
    }

    #[test]
    fn test_print_result_distinguishes_completed_task_from_cleanup_failure() {
        let output = PrintOutput::new(OutputFormat::Json);
        let result = output.result(StopReason::EndTurn, 0, Some("ACP cleanup failed"));
        assert_eq!(result["stop_reason"], "end_turn");
        assert_eq!(result["status"], "incomplete");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["cleanup_error"], "ACP cleanup failed");
        assert!(require_completed(StopReason::EndTurn, 0).is_ok());
    }

    #[test]
    fn test_print_permission_response_is_selected_allow_once() {
        let response: RequestPermissionResponse =
            serde_json::from_value(print_permission_response()).expect("print permission response is selected allow once: fixture JSON must match the expected schema");
        let RequestPermissionOutcome::Selected(selected) = response.outcome else {
            panic!("print permission 应自动选择 allow_once")
        };
        assert_eq!(selected.option_id.0.as_ref(), "allow_once");
    }

    /// [回归测试] `-p` 取消 elicitation 时必须声明「无人可作答」，否则 broker
    /// 只能按裸 cancel 结算成用户拒绝，模型会把「本客户端无法交互」误读成用户拒绝。
    #[test]
    fn test_print_elicitation_response_declares_non_interactive_client() {
        let response: CreateElicitationResponse =
            serde_json::from_value(print_elicitation_response()).expect("print elicitation response declares non interactive client: fixture JSON must match the expected schema");
        assert!(matches!(response.action, ElicitationAction::Cancel));
        assert_eq!(
            UnansweredCause::from_meta(response.meta.as_ref()),
            Some(UnansweredCause::NonInteractiveClient)
        );
    }
}

#[cfg(test)]
#[path = "cli_print_usage_test.rs"]
mod usage_tests;
