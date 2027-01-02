//! TUI 启动共享层——App + ACP server/client 构建与拆解。
//!
//! 把 App 初始化、ACP server/client 配对、插件数据加载等步骤提取为
//! `build_app_and_acp` / `teardown_app` 公共函数，供 `kit::entry::run_kit_fullscreen` 调用。

pub mod environment;
pub use environment::init_tui_environment;

use std::sync::Arc;

use anyhow::Result;
use peri_acp::host::AcpHostHandle;
use peri_acp::host::assemble::HostAssemblyInput;
use peri_acp::provider::transport_route::ModelTransportRoute;
use peri_acp::transport::mpsc::MpscClientTransport;
use peri_acp::transport::types::AcpError;
use tokio::sync::mpsc;

use crate::acp_client::{AcpNotification, AcpTuiClient};
use crate::app::App;
use crate::app::agent::LlmProvider;

use peri_acp_types::permission::PermissionMode;

/// The TUI owns the returned host through teardown and is its only ACP reader.
pub type TuiHostResult = Result<(MpscClientTransport, AcpHostHandle), AcpError>;

pub(crate) async fn spawn_local_host(
    input: HostAssemblyInput,
    route: Option<ModelTransportRoute>,
) -> TuiHostResult {
    let mut config = peri_acp::host::assemble::assemble_server_config(input).await;
    config.model_transport_route = route;
    let (client, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let host = peri_acp::host::spawn_acp_server(Arc::new(server), config);
    Ok((client, host))
}

/// TUI 启动选项——CLI 解析后由调用方填好传入。
///
/// 字段语义与 `main.rs::TuiOptions` 一致，但放在 lib 层供 kit 路径复用。
#[derive(Default, Clone)]
pub struct TuiLaunchOptions {
    pub permission_mode: Option<String>,
    pub skip_permissions: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub continue_session: bool,
    pub resume_session: Option<String>,
    pub session_id: Option<String>,
    pub session_name: Option<String>,
    pub settings: Option<String>,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    /// 会话存储定位描述（由入口归一一次；恢复会话不重新解析存储位置）。
    pub session_store: peri_acp_types::session_store::SessionStoreDeployment,
    /// 只运行首次配置向导：即使已有 provider 也不装配 ACP。
    pub setup_only: bool,
}

/// 构建 App + ACP server/client，并把 acp_client 注入 App。
///
/// 调用方负责后续：spawn kit 专用 notifier → `kit::acp_bridge` → atoms；spawn SUBMIT 消费者。
pub async fn build_app_and_acp(
    opts: &TuiLaunchOptions,
    _panic_notify_rx: Option<mpsc::UnboundedReceiver<String>>,
) -> Result<(App, Option<(AcpTuiClient, mpsc::Receiver<AcpNotification>)>)> {
    build_app_with_host(opts, spawn_local_host).await
}

pub(crate) async fn build_app_with_host(
    opts: &TuiLaunchOptions,
    spawn_host: impl AsyncFnOnce(HostAssemblyInput, Option<ModelTransportRoute>) -> TuiHostResult,
) -> Result<(App, Option<(AcpTuiClient, mpsc::Receiver<AcpNotification>)>)> {
    let model_transport_route = peri_acp::provider::transport_route::from_environment()?;
    let mut app = App::try_new(opts.session_store.clone()).await?;

    // (I17-D) panic_notify_rx 已退役——ServiceRegistry.panic_notify_rx 字段删除，
    // 该参数仅保留签名以维持调用方兼容；实际 panic 通知走 tracing log。

    // 根据环境变量/CLI 参数设置初始权限模式
    {
        let initial_mode = if opts.skip_permissions {
            PermissionMode::Bypass
        } else if let Some(ref mode_str) = opts.permission_mode {
            match mode_str.to_lowercase().as_str() {
                "bypass" => PermissionMode::Bypass,
                "default" => PermissionMode::Default,
                "accept-edit" => PermissionMode::AcceptEdit,
                "auto-mode" => PermissionMode::AutoMode,
                other => {
                    eprintln!("未知权限模式 '{}'，使用 Bypass", other);
                    PermissionMode::Bypass
                }
            }
        } else {
            PermissionMode::Bypass
        };
        app.services.permission_mode.store(initial_mode);
    }

    // --model 覆盖
    if let Some(ref model_str) = opts.model {
        let config = app.services.peri_config.read();
        if let Some(new_provider) = LlmProvider::from_config_for_alias(&config, model_str) {
            tracing::info!(model = %new_provider.model_name(), "CLI --model 覆盖生效");
        }
    }

    // 会话恢复：-c 恢复当前目录最近会话，-r <id> 恢复指定会话。
    //
    // (I17-A) launch 层仅 log 提示，实际的 thread 恢复由 kit/entry 在
    // acp_client + THREAD_LOAD_TX 就绪后异步触发 load_session（避免
    // 在 launch 同步阶段重复 list_threads 查询）。
    if let Some(ref session_id) = opts.resume_session {
        tracing::info!(session_id = %session_id, "-r: kit entry 将恢复指定会话");
    } else if opts.continue_session {
        tracing::info!("-c: kit entry 将恢复当前目录最近会话（若存在）");
    }

    // 检测是否需要 Setup 向导。
    //
    // (I17-B) 实际的 wizard 触发由 kit/entry.rs 在 atoms 初始化后通过
    // WIZARD_ACTIVE atom 设置，这里仅做日志提示。
    {
        let cfg = app.services.peri_config.read();
        if crate::app::setup_wizard::needs_setup(&cfg.config) {
            tracing::info!(
                "needs_setup=true: 首次启动未配置 Provider，kit entry 将触发 SetupWizard"
            );
        }
    }

    // 加载已启用插件数据
    {
        let claude_dir = peri_middlewares::plugin::plugin_home();
        app.services.plugin_data = Some(peri_middlewares::plugin::load_enabled_plugins_aggregated(
            &claude_dir,
            Some(std::path::Path::new(&app.services.cwd)),
        ));
        // (S13c-4b) plugin_commands + plugin_skills 注入已随 command/ 删除——
        // 插件技能/命令注册由 ACP server 侧 SkillsMiddleware 和会话命令目录负责。

        // E2: 启动时清理孤儿插件文件
        let claude_dir_clone = claude_dir.clone();
        tokio::spawn(async move {
            if let Err(e) =
                peri_middlewares::plugin::cleanup_orphaned_plugins(&claude_dir_clone).await
            {
                tracing::warn!(target: "peri", error = %e, "启动时清理孤儿插件文件失败");
            } else {
                tracing::info!(target: "peri", "启动时清理孤儿插件文件完成");
            }
        });
    }

    let needs_setup = {
        let cfg = app.services.peri_config.read();
        crate::app::setup_wizard::needs_setup(&cfg.config)
    };
    // setup-only 与未配置 provider 都不得在此装配 ACP：向导完成后由 kit
    // entry 决定是否 attach（setup-only 完成即退出，不进入交互主界面）。
    let acp_client = if needs_setup || opts.setup_only {
        None
    } else {
        Some(attach_acp_with_transport_route(&mut app, model_transport_route, spawn_host).await?)
    };

    Ok((app, acp_client))
}

/// Attach the single ACP deployment for an already-created App.
///
/// Keeping this seam separate from [`build_app_and_acp`] is important for the
/// first-run setup path: the wizard may need to finish before a provider exists,
/// while the host/client/notification transport must still be assembled exactly
/// once afterwards. Callers must only invoke this when `app.acp_deployment` is
/// empty; an already attached deployment is rejected to avoid losing the
/// notification receiver owned by the original attachment.
pub async fn attach_acp(app: &mut App) -> Result<(AcpTuiClient, mpsc::Receiver<AcpNotification>)> {
    attach_acp_with_host(app, spawn_local_host).await
}

pub(crate) async fn attach_acp_with_host(
    app: &mut App,
    spawn_host: impl AsyncFnOnce(HostAssemblyInput, Option<ModelTransportRoute>) -> TuiHostResult,
) -> Result<(AcpTuiClient, mpsc::Receiver<AcpNotification>)> {
    let model_transport_route = peri_acp::provider::transport_route::from_environment()?;
    attach_acp_with_transport_route(app, model_transport_route, spawn_host).await
}

async fn attach_acp_with_transport_route(
    app: &mut App,
    model_transport_route: Option<ModelTransportRoute>,
    spawn_host: impl AsyncFnOnce(HostAssemblyInput, Option<ModelTransportRoute>) -> TuiHostResult,
) -> Result<(AcpTuiClient, mpsc::Receiver<AcpNotification>)> {
    if app.acp_client.is_some() || app.acp_deployment.is_some() {
        anyhow::bail!("ACP deployment is already attached to this App");
    }

    // ── ACP Host + Client ────────────────────────────────────────────────
    // 内嵌 server 已迁出为 ACP 层 host（`peri_acp::host`）：控制面装配经
    // `assemble_server_config` 统一完成，TUI 进程不再持有控制面，只经
    // AcpTuiClient（mpsc client）与 host 通信。
    let acp_client = {
        let provider = {
            let cfg_guard = app.services.peri_config.read();
            if *cfg_guard == app.config_source.loaded_merged() {
                LlmProvider::from_source(&app.config_source)
            } else {
                LlmProvider::from_config(&cfg_guard)
            }
        };

        if let Some(provider) = provider {
            let (client_transport, host) = spawn_host(
                HostAssemblyInput {
                    provider,
                    peri_config: app.services.peri_config.clone(),
                    config_source: app.config_source.clone(),
                    permission_mode: app.services.permission_mode.clone(),
                    // M-TUI 收口：middlewares 具体实现（CronScheduler / McpClientPool /
                    // ToolSearchIndex / SkillsProvider / PluginManager /
                    // 插件聚合数据）由 ACP Host 装配面内部构造
                    // （peri_acp::host::assemble）；TUI 只提供协议面输入（§0 依赖方向）。
                    session_resources: app.services.session_resources.clone(),
                    workspace_id: None,
                    // 部署关闭权随宿主移交：任务排空之后由宿主关闭会话存储。
                    session_store_shutdown: app.session_store_shutdown.take(),
                    cwd: app.services.cwd.clone(),
                    bare: false,
                    workspace_remote: false,
                    // TUI 不是 cold 代理宿主：远端 workspace 按既有语义启动期探测。
                    lazy_workspace: false,
                    // TUI=true：复刻迁移前 TUI 每秒 tick 行为（cron 面板直持
                    // cron_state，tick 由 host 侧 scheduler 驱动执行）。
                    drive_cron_tick: true,
                    builtin_assembly_mode: None,
                    // 顶层装配不构造 builtin 上下文：session 级 workspace 输入由每
                    // session 的会话环境装配产生（AW3-11）。
                    workspace_input: None,
                    // 资源面输入与 session 级输入同源（见上）：顶层装配无会话消费者，
                    // 保持未接线（`resources/list` 只有 git ref）。
                    workspace_resources: None,
                    // 同理：workflow 运行时槽位是会话级装配输入（编排状态随会话存在），
                    // 顶层装配无会话对象，恒为 `None`。
                    workflow_input: None,
                    // 顶层装配无会话上下文：A24 关闭集恒为空集（会话装配才从 frozen 派生）。
                    builtin_closed: Default::default(),
                    // 宿主技能面关闭位与关闭集同源（会话级派生）：顶层装配恒为假。
                    skills_face_closed: false,
                    plugin_face_closed: false,
                    // TUI 装配点无准备路径提供的插件聚合：按既有语义由装配面自行加载。
                    prepared_plugins: None,
                    session_mcp_servers: None,
                    // TUI/print 不是可信宿主：预留根会话 ID 保持关闭（默认 UUIDv7）。
                    reserved_root_session_id: false,
                },
                model_transport_route,
            )
            .await?;
            let (acp_client, notification_tx, notification_rx) =
                AcpTuiClient::new_interactive(client_transport);
            acp_client.spawn_pump(notification_tx);

            app.acp_deployment = Some(crate::acp_client::AcpDeployment::new(
                acp_client.clone(),
                host,
            ));
            app.acp_client = Some(acp_client.clone());

            (acp_client, notification_rx)
        } else {
            anyhow::bail!("No usable provider configured after setup")
        }
    };

    Ok(acp_client)
}

/// App 关闭：显式关闭 ACP deployment。
///
/// 对称 `build_app_and_acp`——所有路径在退出前都应该调用。
///
/// 显式关闭 ACP transport 并等待原 host：任务/会话排空后才关闭部署拥有的 Langfuse。
/// Incomplete 时部署 owner 仅在 App 仍被调用方持有时可重试，本函数不安排重试。
/// 全屏退出路径随后会 Drop App；未完成的关闭不能因此视为已 join。
pub async fn teardown_app(app: &mut App) {
    if let Some(deployment) = app.acp_deployment.as_mut() {
        let report = deployment.shutdown().await;
        if report.is_complete() {
            app.acp_deployment.take();
        } else {
            tracing::warn!(
                ?report,
                "ACP deployment shutdown incomplete or failed; no automatic retry is scheduled"
            );
        }
    }
    app.acp_client.take();
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod tests;
